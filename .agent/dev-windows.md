# Windows 环境

工具链都装在 `C:\Users\windupbird\Git` 下，没进系统 PATH。每个 shell 一行：

```pwsh
. .\scripts\env.ps1
```

变量的含义和取值见 `.agent/env.md`；脚本顶部的 `$git` / `$ndk` / `$openssl` / `$llvm` 是机器相关的，换机器改那几行。

装了什么：

- Flutter 3.50.1 stable / Dart 3.14.0，zip 解压在 `~/Git/flutter`；`PUB_CACHE` 指到仓库 `.cache/pub`。镜像必须设 `FLUTTER_STORAGE_BASE_URL=https://storage.flutter-io.cn`，`storage.googleapis.com` 在本机只有 0.19 MB/s，国内镜像是 7–8 MB/s。
- JDK 17（微软 OpenJDK）在 `~/Git/jdk`，Android SDK 在 `~/Git/android-sdk`（platform 36、build-tools 36.0.0、platform-tools、NDK 28.2.13676358），都是 `sdkmanager` 装的，license 已接受。
- 编译宿主：VS 2022 BuildTools + Windows SDK 26100（`flutter doctor` 认）；LLVM 23 在 `C:\Program Files\LLVM`，bindgen 用它带的 `libclang.dll`。
- OpenSSL 4.1 在 `C:\Program Files\OpenSSL-Win64`。`~/Git/openssl-lib/libcrypto.lib` 是 `libcrypto_static.lib` 改名来的，`OPENSSL_LIB_DIR` 指它，这样 `bridge.dll` 把 crypto 静态链进去，exe 旁边不用放 `libcrypto-4-x64.dll`。
- Rust 侧：`rustup target add aarch64-linux-android`、`cargo install cargo-ndk`（4.1.2）。
- 还有两个只给 Android 准备的：Strawberry Perl 便携版 `~/Git/strawberry`（vendored OpenSSL 的 `Configure` 要 perl 和 gmake），MSYS2 `~/Git/msys64`（准备装 msys perl，见下面"没做完的"）。

## 桌面构建

```pwsh
. .\scripts\env.ps1
cargo build --release -p bridge        # → target\release\bridge.dll
cd flutter
flutter build windows --release
```

产物在 `flutter\build\windows\x64\runner\Release\pipefader_gui.exe`，`flutter/windows/CMakeLists.txt` 里有一条 install 规则把仓库根目录的 `target/release/bridge.dll` 拷到 exe 同级（缺 DLL 只 warning，不失败）。要带窗口跑就双击 exe；`flutter run -d windows` 也行，但 FRB 加载器先找 `../crates/bridge/target/release/bridge.dll`（这个仓库的 target 在根目录，没有），最终还是按 `bridge.dll` 从 exe 目录加载，所以 debug 构建也得先把 DLL 放过去。

Windows 的初始配置由首启 `profile::ensure_default()` 写：`%APPDATA%\Pipefader\config.toml`（48k、单 master，同目录 `mapping.toml`），库和日志在 `%LOCALAPPDATA%\Pipefader\`。要重来就删这两个目录。

## Android

环境齐了：JDK、SDK、NDK、`aarch64-linux-android` target、cargo-ndk 都在。但 `cargo ndk ... build -p bridge` 卡在 vendored OpenSSL：`openssl-src` 的 `Configure` 拒绝 Windows 原生 perl（"This perl implementation doesn't produce Unix like paths"），Git 自带的 msys perl 缺 `ExtUtils::MakeMaker`，Strawberry 是原生 perl 也不行，结论是要用 MSYS2 的 perl。MSYS2 解压在 `~/Git/msys64`，`pacman` 镜像已经切到 USTC，`pacman -Syuu` 那一步被中断了，所以 Android 的 Rust 那步还没跑通。继续的话从这里接：`pacman -Syuu` 两遍、`pacman -S fish perl make unzip`，再把 `~/Git/msys64/usr/bin` 放进 PATH 之前。

## 测试

```pwsh
cargo check -p app -p tui -p bridge
cd flutter; flutter analyze
cargo test -p app -p library
cd flutter; flutter test test\widget_test.dart test\interaction_test.dart
```

`cargo test -p tui` 在本机有两条本来就挂的：`tui::waveform_view::detect::tests::explicit_choices_are_honoured`（Windows conpty 下 kitty 检测降级到 Braille）和 `tui::view::tests::the_settings_screen_draws_over_the_mix`（设置页 hint 断言）。这两条在 HEAD 上就失败，别当成业务改动的门槛。

## 坑

`flutter --version` 会 `git fetch --tags` 到 GitHub，网络不通时报 128，`CI=true` 能绕开。`cargo build -p tui` 遇到过 app/library 的陈旧产物报 `cannot find function install_cache_root`，`cargo clean -p library -p app` 之后就正常。`services.gradle.org` 在本机 15 秒超时，`flutter/android/gradle/wrapper/gradle-wrapper.properties` 已经指向腾讯镜像的 `gradle-9.5.0-all.zip`。`flutter create --platforms=windows` 会顺手把 `.metadata` 的 revision/channel 改成当前 SDK 的，并给 `analysis_options.yaml` 加 `windows/**`。`pubspec.lock` 里的 `test_api` 会随 SDK 在 0.7.14 / 0.7.15 之间跳，别混进功能 diff。
