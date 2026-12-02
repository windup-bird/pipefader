# Android

只做 arm64-v8a 的 release APK，`minSdk = 29`——`libamidi`（midir 的 Android 后端）本身就要 29，更低版本装得上但 `System.loadLibrary("bridge")` 会直接失败。

## 私有目录与首启

Android 进程没有 `HOME`、也没有 XDG，`filesDir`（`/data/user/0/<包名>/files`）就是应用自己的目录。MainActivity 通过 `pipefader/session` 把 `filesDir/pipefader`、`/storage/emulated/0`、日志目录交给 Dart，`frb.start` 装进 `app::paths`：配置 `filesDir/pipefader/config.toml`，缓存根 `filesDir/pipefader`，库 `filesDir/pipefader/library.sqlite3`，日志 `filesDir/pipefader/logs`。

首启 seed：启动 DTO 里 `seed` 为 true 且 config 不存在时，`profile::ensure` 把 48k、单 master 的那份模板写下去（`seed_device`），同目录落一份 `mapping.toml`。想重来只能清应用数据或卸载重装；ColorOS 上 `adb shell pm clear` 会被拒（shell 没有 `CLEAR_APP_USER_DATA`）。

## 链接

`crates/library` 在 Android 上换成 `bundled-sqlcipher-vendored-openssl`：NDK 的 sysroot 没有 OpenSSL 头，`bundled-sqlcipher` 会在 `sqlite3.c` 报 `openssl/crypto.h` 找不到；而 U 盘里 rekordbox 6 的 `exportLibrary.db` 是 SQLCipher 加密的，`PRAGMA key` 那条路必须留着。vendored 只是把 OpenSSL 静态编进来，桌面仍然用 lean 的 `bundled-sqlcipher`。

链接上的真问题：NDK 28 的 libc stub 在 API 21–35 都不导出 `atexit`（它由 `crtbegin_so.o` 提供给可执行文件），Rust 的 cdylib 不链 crtbegin，vendored OpenSSL 的 `libcrypto-lib-init.o` 又引用它，于是共享库允许未定义符号能编过，装机后 `dlopen` 失败：`cannot locate symbol "atexit"`。`crates/bridge/build.rs` 在 Android 下编 `src/android_atexit.c`（转发到 `__cxa_atexit`）并加 `-Wl,-z,defs`，让其余缺失符号直接变成链接错误。

`libbridge.so` 的 NEEDED 里有 `libc++_shared.so`，Flutter 的 APK 不会自带，要手动拷进 `jniLibs/arm64-v8a/`（两份都 gitignore）。

## 权限与曲库

曲库只做文件夹路径和 USB，不走 MediaStore。manifest 声明了 `MANAGE_EXTERNAL_STORAGE`，Android 10 用 `READ/WRITE_EXTERNAL_STORAGE`（maxSdk 29）加 `requestLegacyExternalStorage`；MainActivity 通过 `pipefader/session` 暴露 `hasStoragePermission` / `requestStoragePermission`，Android 11+ 跳 `ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION`，Android 10 弹旧版运行时权限。没授权时 `AppModel` 不加载库，`AppShell` 顶部常驻 “Storage permission needed · Grant”，引擎照常启动，回到前台重查。

授权后 `/storage/emulated/0` 和 USB 卷对 `WalkDir` 就是普通目录，导入/标签/解码/波形都不用改。代价是 Google Play 会限制，侧载没关系。

文件夹用 `ACTION_OPEN_DOCUMENT_TREE` 选，Kotlin 把 `primary:...` / 卷 ID 转成 `/storage/...` 再交给后端；第三方 provider 转不了路径时提示换本地或可移动卷。

## 音频

音频见 `.agent/audio.md`：cpal 的 oboe 后端需要 `ndk-context`，MainActivity 先 `System.loadLibrary("bridge")` 再 `nativeInit(applicationContext)`（JNI 名里的 `_` 要写成 `_1`，写成字面下划线会 `No implementation found`）。打不开音频时 bridge 会清空 `[[mixer.output]]` 再启动一次，让菜单、浏览器和 MIDI 可用，只是没声，原因留在日志。

手机只有立体声时不是"cue 那路 disable"这么温和：内建模板按 4 声道找配置，找不到整个 cue 输出进 `Disabled`；如果设备只报 48k，44.1k 的 master 也会 `Disabled`，结果完全没声——所以首启 seed 直接给 48k 单 master。插上 Party Mix 后 Android 的 media 默认路由会变成它的 USB audio；要听手机扬声器，Output 页把 master 绑到 `OPD2407`（或上机身的设备名）并重启。

输出拓扑和采样率这类改动只写配置，`MenuStateDto.restart_required` 标出来，关菜单时弹确认走 PendingIntent 重启，桌面则即时 reload。

## USB 与 MIDI

USB 卷事件由 Kotlin 的 `StorageVolumeCallback`（API 30+）或 media 广播（API 29）拿到卷根，经 `pipefader/session` 到 Dart 再走 FRB；API 30+ 还会在引擎起来且有存储授权后调 `listVolumes` 补一遍，避免 callback 首批事件早于 Dart handler。

MIDI 的现状（midir + ndk-context + USB 权限）和目标（Kotlin `MidiManager` 接管，B 方案）写在 `.agent/midi.md`。

## 日志

`bridge.log` 在 `filesDir/pipefader/logs`，同时镜像到 logcat 的 `Pipefader` 标签；release APK 不可调试，`run-as` 读不到私有文件，所以要么看菜单里的 Logs 页，要么 `adb logcat -d -s Pipefader flutter AndroidRuntime`。

## 上机检查清单

先清应用数据再装（旧 config 不会被覆盖）。要报告的东西：手机型号/Android 版本、启动后是否还显示 offline、Logs 页最后几十行、插上 USB MIDI 后有没有系统授权框、MIDI/Map 里的端口数、插 U 盘后浏览器里有没有出现 USB 源、输出是否真的有声音。
