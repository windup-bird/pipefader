# Windows 环境

工具链都装在 `C:\Dev\applications` 下，机器相关的变量已经持久化在用户级环境里（清单见 `env.md`），新开的终端直接能构建，不需要 source 任何脚本。

装了什么：

- Flutter 3.50.1 stable / Dart 3.14.0，zip 解压在 `applications\flutter`；`PUB_CACHE` 指到 `applications\pub-cache`。镜像必须设 `FLUTTER_STORAGE_BASE_URL=https://storage.flutter-io.cn`，`storage.googleapis.com` 在本机只有 0.19 MB/s，国内镜像是 7–8 MB/s。
- JDK 21（Eclipse Temurin）在 `applications\jdk-21`，Android SDK 在 `applications\android-sdk`（platform 36、build-tools 36.0.0、platform-tools、NDK 28.2.13676358），都是 `sdkmanager` 装的，license 已接受。
- 编译宿主：VS 2022 BuildTools + Windows SDK 26100（`flutter doctor` 认）；LLVM 20 在 `applications\clang+llvm-20.1.8-x86_64-pc-windows-msvc`，bindgen 用它带的 `libclang.dll`。
- OpenSSL 4.1 在 `applications\openssl-x64`。`applications\openssl-lib\libcrypto.lib` 是 `libcrypto_static.lib` 改名来的，`OPENSSL_LIB_DIR` 指它，这样 `bridge.dll` 把 crypto 静态链进去，exe 旁边不用放 `libcrypto-4-x64.dll`。
- Rust 侧：`rustup target add aarch64-linux-android`、`cargo install cargo-ndk`（4.1.2）。
- Android 的 vendored OpenSSL 还要 MSYS2（`applications\msys2`）里的 perl 和 make，见下面 Android 一节。

## 桌面构建

```pwsh
cargo build --release -p bridge        # → target\release\bridge.dll
cd flutter
flutter build windows --release
```

产物在 `flutter\build\windows\x64\runner\Release\pipefader_gui.exe`，`flutter/windows/CMakeLists.txt` 里有一条 install 规则把仓库根目录的 `target/release/bridge.dll` 拷到 exe 同级（缺 DLL 只 warning，不失败）。要带窗口跑就双击 exe；`flutter run -d windows` 也行，但 FRB 加载器先找 `../crates/bridge/target/release/bridge.dll`（这个仓库的 target 在根目录，没有），最终还是按 `bridge.dll` 从 exe 目录加载，所以 debug 构建也得先把 DLL 放过去。

Windows 的初始配置由首启 `profile::ensure_default()` 写：`%APPDATA%\Pipefader\config.toml`（48k、单 master，同目录 `mapping.toml`），库和日志在 `%LOCALAPPDATA%\Pipefader\`。要重来就删这两个目录。

## Android

只做 arm64-v8a。Rust 那步：

```pwsh
cargo ndk --platform 29 -t arm64-v8a -o flutter\android\app\src\main\jniLibs build --release -p bridge
Copy-Item "$env:ANDROID_NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\sysroot\usr\lib\aarch64-linux-android\libc++_shared.so" flutter\android\app\src\main\jniLibs\arm64-v8a\
cd flutter
flutter build apk --release --target-platform android-arm64
```

`.so` 和 `libc++_shared.so` 落在 `flutter\android\app\src\main\jniLibs\arm64-v8a\`（`flutter/android/.gitignore` 忽略），Gradle 打 APK 时只负责收进去。第一次得先 `cargo install cargo-ndk`、`rustup target add aarch64-linux-android`。

`--platform 29` 不能省：midir 的 Android 后端链 NDK 的 `libamidi`，这个 stub 只在 sysroot 的 29 及以上目录里，默认的 21 会报 `unable to find library -lamidi`。这个版本由 `minSdk = 29` 定，别再往低调。

vendored OpenSSL 是这台机器最容易卡住的一步，三个前提都在用户级环境里配好了，坏掉时按这个顺序查：

- `perl` 必须是 MSYS2 的那个（`$^O` 为 cygwin）。原生 Windows perl 会被 `openssl-src` 的 `Configure` 直接拒掉："This perl implementation doesn't produce Unix like paths"。所以 `PATH` 里有 MSYS2 `usr\bin`，`applications\strawberry-perl` 已经从 PATH 里摘掉了，别再装回去。
- `make` 也来自 MSYS2（`pacman -S make` 装过）。openssl 的 Makefile 是 Unix 风格，用 NDK 里那个 make 不行。
- `MSYSTEM=MSYS`：缺了它 `cargo-ndk` 不会把编译器路径转成正斜杠，openssl 的 Makefile 里就出现 `C:\...\clang.exe`，被 sh 当转义符吃掉，报 `C:Devapplicationsandroid-sdk...: command not found`。

Gradle 的依赖走阿里云镜像（`flutter/android/settings.gradle.kts`）：`repo.maven.apache.org` 在这台机器上被限到 70 KB/s 左右，一次构建能卡上半小时；`dl.google.com` 和阿里云都是 6–9 MB/s。Gradle 本体走 `gradle-wrapper.properties` 里的腾讯镜像。

## 测试

```pwsh
cargo check -p app -p tui -p bridge
cd flutter; flutter analyze
cargo test -p app -p library
cd flutter; flutter test test\widget_test.dart test\interaction_test.dart
```

`cargo test -p tui` 在本机有两条本来就挂的：`tui::waveform_view::detect::tests::explicit_choices_are_honoured`（Windows conpty 下 kitty 检测降级到 Braille）和 `tui::view::tests::the_settings_screen_draws_over_the_mix`（设置页 hint 断言）。这两条在 HEAD 上就失败，别当成业务改动的门槛。

## 坑

`flutter --version` 会 `git fetch --tags` 到 GitHub，网络不通时报 128，`CI=true` 能绕开。`cargo build -p tui` 遇到过 app/library 的陈旧产物报 `cannot find function install_cache_root`，`cargo clean -p library -p app` 之后就正常。`services.gradle.org` 在本机 15 秒超时，`flutter/android/gradle/wrapper/gradle-wrapper.properties` 已经指向腾讯镜像的 `gradle-9.5.0-all.zip`。Gradle 构建中途被杀（包括命令行超时）会留下一个持锁的 daemon，下一次直接报 `Timeout waiting to lock build logic queue` 并给出 owner PID，把那个 PID 杀掉、删掉 `flutter/android/.gradle/noVersion/buildLogic.lock` 再跑。`flutter create --platforms=windows` 会顺手把 `.metadata` 的 revision/channel 改成当前 SDK 的，并给 `analysis_options.yaml` 加 `windows/**`。`pubspec.lock` 里的 `test_api` 会随 SDK 在 0.7.14 / 0.7.15 之间跳，别混进功能 diff。
