# 环境变量

Windows 上机器相关的配置一次性持久化在用户级环境变量里，那是唯一的配置来源。仓库里不存机器路径也没有 env 脚本：换机器照下面的清单配一次用户级变量，之后任何终端都能直接构建。

Rust 默认工具链是 `stable-x86_64-pc-windows-msvc`，gnu 已卸载。rustup 装在 MSYS 里不影响 cargo 选工具链——工具链由 rustup 管理，MSYS 只是安装来源。纯 Rust 的 `cargo check` / `test` / `build` 不需要任何准备工作。

## 持久化清单（Windows 用户级）

编译器和原生库：

- `INCLUDE` / `LIB`：MSVC 和 Windows SDK 的头文件、库路径。`rusqlite` 的 bundled SQLCipher 会调 `cl.exe` 编 `sqlite3.c`，没有它们连 `stdarg.h` 都找不到。
- `LIBCLANG_PATH`：bindgen 找 `libclang.dll`，指向系统 LLVM 的 `bin`，不是 NDK 里的那个 libclang。
- `OPENSSL_DIR` / `OPENSSL_INCLUDE_DIR` / `OPENSSL_LIB_DIR`：SQLCipher 用。`OPENSSL_LIB_DIR` 指向把 `libcrypto_static.lib` 改名成 `libcrypto.lib` 的那份拷贝，静态链进 `bridge.dll`，app 目录不用带 `libcrypto-*.dll`。

Android 和 Flutter：

- `JAVA_HOME`：JDK 21。`build.gradle.kts` 的 `sourceCompatibility` / `targetCompatibility` 和 Kotlin 的 `jvmTarget` 都是 17，JDK 21 向下兼容，不必退回 17。
- `ANDROID_HOME` / `ANDROID_SDK_ROOT`：SDK 根。`sdkmanager` 和 Gradle 认这两个，`cargo-ndk` 认下面那对。
- `ANDROID_NDK_HOME` / `ANDROID_NDK_ROOT`：必须是 `28.2.13676358`。Flutter 3.50 的 `flutter.ndkVersion` 常量锁死了这个版本，Gradle 会去找它；`crates/bridge/build.rs` 的 `android_atexit.c` 加 `-Wl,-z,defs` 是专门绕 NDK 28 libc 的 atexit stub。机器上装了 29 也不能拿来编 Android。
- `BINDGEN_EXTRA_CLANG_ARGS_aarch64-linux-android`（和带下划线的变体）：只对 Android target 生效，给 NDK 的 sysroot 和 `lib/clang/19` 的 resource-dir（跟着 NDK 28 自带的 LLVM 版本走，别在别处写死）。通用的 `BINDGEN_EXTRA_CLANG_ARGS` 不要设，否则 Windows 主机构建会拿 Android sysroot 解析头文件，报 `stddef.h` 找不到。
- `FLUTTER_STORAGE_BASE_URL=https://storage.flutter-io.cn`、`PUB_HOSTED_URL=https://pub.flutter-io.cn`：Flutter 镜像，不设拉 SDK 和包会慢到不可用。
- `CI=true`：让 Flutter 跳过版本检查里的 `git fetch`（到 GitHub 的网络不稳）。Windows 用这项替代 Linux 的 `GIT_CONFIG_*`。
- `PUB_CACHE` / `GRADLE_USER_HOME`：缓存位置。
- `PATH`：Flutter / JDK / LLVM / MSYS2 `usr\bin` 的 `bin`，加上 NDK 28 的 `prebuilt\windows-x86_64\bin`。MSYS2 那份是给 vendored OpenSSL 用的 perl 和 make，见下。
- `MSYSTEM=MSYS`：只给 `cargo ndk` 看——它据此把塞给 `cc` 的编译器路径换成斜杠，否则 Android 的 OpenSSL 构建会因为反斜杠被 sh 吃掉而失败。

## 脚本

没有脚本。Windows 的用户级环境变量就是唯一来源，仓库里不存机器路径，所以换机器照上面清单配一次用户级变量即可，之后任何终端、任何 IDE 都直接能构建。

Android 的 vendored OpenSSL 是唯一需要额外工具链的地方：`openssl-src` 的 `Configure` 只认 `$^O=cygwin` 的 perl，原生 Windows perl 会被它直接拒掉（"This perl implementation doesn't produce Unix like paths"），编译还要一个能跑 Unix 命令的 `make`。所以 `PATH` 里放 MSYS2 的 `usr\bin`（perl 5.44、make、sh 都在那儿），并且不要再装 Strawberry——两个 perl 抢同一个名字只会让人猜错。`cargo ndk` 还要 `MSYSTEM=MSYS`：只有看到它，cargo-ndk 才会把自己塞给 `cc` 的编译器路径换成正斜杠，否则 openssl 的 Makefile 里出现 `C:\...\clang.exe`，被 msys 的 sh 当转义符吃掉，报 `C:Devapplications...: command not found`。

Linux / termux 上 `/opt/flutter` 属于别的用户，Flutter 工具自己跑 git 会撞 "dubious ownership"，`GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_0` / `GIT_CONFIG_VALUE_0` 加 `safe.directory` 例外写进 shell profile，别每条命令都带前缀。

## 运行期覆盖

`PIPEFADER_CACHE` / `PIPEFADER_CONFIG` 是跑起来之后的临时覆盖（TUI 里试临时库、termux 指自己的目录），不是开发环境变量，别写进用户级配置。
