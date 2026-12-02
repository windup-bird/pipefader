# 环境变量

每个 shell 只做一件事，别再手打一长串 env：

- Windows：`. .\scripts\env.ps1`
- Linux / fish：`source scripts/env.fish`
- Linux / bash、termux：`. scripts/env.sh`

脚本里的机器路径集中在顶部（Windows 是 `$git`/`$ndk`/`$openssl`/`$llvm`，Linux 是 `PF_HOME`/`PF_NDK`），换机器改那几行就行。脚本只设变量和 PATH，不跑构建，也不改仓库文件。

## 变量

`PIPEFADER_REPO` 指向仓库根，其余路径都从它派生。`PUB_CACHE` 和 XDG 目录放在仓库 `.cache/` 下（gitignore 里），避免写 `~/.pub-cache` 或只读挂载。

Flutter 的两个镜像必须设，否则拉 SDK 和包会慢到不可用：`FLUTTER_STORAGE_BASE_URL=https://storage.flutter-io.cn`（GCS 实测 0.19 MB/s，镜像是 7–8 MB/s）、`PUB_HOSTED_URL=https://pub.flutter-io.cn`。`FLUTTER_SUPPRESS_ANALYTICS=true` 只是别让它写统计文件。

Android 的 `ANDROID_HOME` / `ANDROID_SDK_ROOT` / `ANDROID_NDK_HOME` 三个都要，`cargo-ndk` 认 NDK 那个，`sdkmanager` 和 Gradle 认 SDK 那个；`GRADLE_USER_HOME` 也指到 `.cache/` 里，避免往用户目录写。`JAVA_HOME` 是 JDK 17。

Windows 专属：`OPENSSL_DIR` / `OPENSSL_LIB_DIR` / `OPENSSL_INCLUDE_DIR` 给 `rusqlite` 的 bundled SQLCipher 用（`OPENSSL_LIB_DIR` 指的是把 `libcrypto_static.lib` 改名成 `libcrypto.lib` 的那份拷贝，静态链进去），`LIBCLANG_PATH` 给 bindgen 找 `libclang.dll`，`BINDGEN_EXTRA_CLANG_ARGS_aarch64-linux-android`（和带下划线的变体）只在编 Android target 时生效，给的是 NDK 的 sysroot 和 clang 19 的 resource-dir。通用的 `BINDGEN_EXTRA_CLANG_ARGS` 不要设，否则 Windows 主机构建会拿 Android 的 sysroot 去解析头文件，报 `stddef.h` 找不到。

Linux 专属：`GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_0` / `GIT_CONFIG_VALUE_0` 是给 `/opt/flutter` 的属主例外用的，脚本里一次设好，就不用每条命令都带 `GIT_CONFIG_*` 前缀。

## 临时覆盖

`CI=true` 在 Windows 的脚本里是常设的，因为 `flutter --version`、`flutter build` 的版本检查会去 GitHub 跑 `git fetch`，这台机器的网络到 GitHub 不稳，加它跳过；Linux 的脚本不设，只在需要的时候手动加（例如 termux 上 `CI=true flutter build apk`）。`PIPEFADER_CACHE` 和 `PIPEFADER_CONFIG` 是运行期的覆盖（跑 TUI 试临时库、termux 里指自己的目录），不是开发环境变量，别塞进脚本。
