# Linux 环境

宿主机是 Arch（aarch64 和 x86_64 都跑过），默认 shell 是 fish、包管理和脚本用 pnpm。每个 shell 先 `source scripts/env.fish`（bash 用 `. scripts/env.sh`），变量的含义见 `.agent/env.md`。

Flutter 3.50.1 stable 在 `/opt/flutter`，wrapper 把它挂到 `~/.cache/flutter_sdk`——`/opt/flutter` 本身不要写，那个 overlay 可写时 `flutter test` 直接跑就行；又遇到 `engine.stamp` 只读，就把 SDK 复制到工作区（`.cache` 在 gitignore 里）：

```sh
cp -a --reflink=auto /opt/flutter .cache/flutter_sdk
CI=true .cache/flutter_sdk/bin/flutter test test/widget_test.dart test/interaction_test.dart
```

这份副本约 2.3G，一次会话里留着，别每轮重新复制。`PUB_CACHE` 和 XDG 目录脚本里已经指到工作区，避免写 `~/.pub-cache` / `~/.dart-tool` 被只读挂载挡掉；`/opt/flutter` 的属主例外也已经在脚本里设成 `GIT_CONFIG_*` 环境变量，不用每条命令带前缀，也不要改全局 git config。

Android 侧：NDK 28.2.13676358 在 `/opt/android-ndk`（`/opt/android-sdk/ndk/28.2.13676358` 指向它），SDK 在 `/opt/android-sdk`（platform 36，build-tools 36/37），`aarch64-linux-android` target 和 `cargo-ndk` 都装了。

## 桌面与 APK

TUI 和桌面引擎：

```sh
cargo build --release -p tui
cargo run -p tui
```

arm64 release APK：

```sh
cargo ndk -t arm64-v8a -P 29 \
  -o flutter/android/app/src/main/jniLibs \
  build --release -p bridge

cp /opt/android-ndk/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so \
  flutter/android/app/src/main/jniLibs/arm64-v8a/

cd flutter && CI=true flutter build apk --release --target-platform android-arm64
```

`-P 29` 不能省（cargo-ndk 默认 21，`libamidi` 要 29）。`jniLibs` 不进版本库，每次改 Rust 都要重编；只改 Dart 时打包仍会带上目录里现有的 `.so`，注意别拿旧的。release 现在用 debug key 签名，侧载能装。链接层面的坑（`libc++_shared.so`、`atexit`、`-z defs`）见 `.agent/android.md`。

改了 `crates/bridge/src/api.rs` 或 DTO 才重跑 codegen：

```sh
flutter_rust_bridge_codegen generate --config-file flutter_rust_bridge.yaml
```

Rust 和 Dart 的 `flutter_rust_bridge` 都锁 2.13.0，`frb_generated.rs` 和 `flutter/lib/bridge/generated/` 都提交、不手改。

## 测试

```sh
cargo check -p app -p tui -p bridge
cd flutter && flutter analyze
```

`dart analyze` 在这台机器上解析不到 Flutter 包，一律用 `flutter analyze`。受影响用例按模块过滤，例如 `cargo test -p app config::output`、`cargo test -p tui tui::settings`；局部 widget 测试用 `flutter test test/interaction_test.dart --plain-name "menu"`（`output` / `settings` / `Chinese` 同理）。收尾跑完整的两条：`cargo test -p app -p tui -p library` 和 `flutter test test/widget_test.dart test/interaction_test.dart`。

Rust 套约 1 秒，Flutter widget 套 33 个用例约 4 秒，真正耗时的是反复准备 SDK 和生成截图。`golden_test.dart` 缺 `test/goldens/*.png` 时本来就失败，不作为门槛。菜单、文案、单个布局这种改动只看对应 `testWidgets`，不要跑截图/golden；`AppShell` 有持续 ticker，菜单动画用固定 `pump`（`interaction_test.dart` 的 `settleMenu`）。

## 坑

不要在仓库全局跑 `cargo fmt --all`，仓库里有不少和当前 rustfmt 不一致的旧格式。TUI 的 guide/settings 测试会写系统临时目录，别留用户路径的 fixture。跑 Flutter 测试时 SDK 会重解依赖，`pubspec.lock` 里的 `test_api` 可能从 0.7.15 降到 0.7.14，别混进功能 diff。termux chroot 那条路单独写在 `.agent/dev-termux.md`，不要套到本机。
