# Flutter

## 结构

`flutter/lib` 分 `core`（theme、glyph、layout mode、logo、i18n、device_paths）、`controls`（受控原子：PanelButton、GlyphButton、推子、菜单行）、`units`（业务面板：deck、mixer、browser、transport）、`layout`（页面编排和菜单）、`model`、`state`、`bridge`。视觉和布局规范看 `.agent/ui.md`。

`AppModel` 持有 deck 运行态、曲库和 `MenuState`；菜单的 profile/output/MIDI/settings 快照在 `MenuState`，引擎没起来时用一份本地默认值（一个 master、一个 `mapping.toml`）。真实引擎由 `EngineClient` 接管：`EngineClient.start()` 走 `PipefaderBridge.init()` 和 `frb.start()`，然后订阅 `SessionEvent`。

## 依赖与桥

不引第三方 pub 依赖，Material 用 SDK 拆出的 `material_ui`，图标全部在 `core/glyph.dart` 自绘，字体用系统字体。`lib/bridge/generated/` 是 FRB 生成物，不手改；加载器配置里 `stem = "bridge"`，桌面先找 `../crates/bridge/target/release/bridge.dll`（这个仓库的 target 在根目录，找不到），然后按原始文件名 `bridge.dll` 走系统加载顺序，也就是 exe 同目录。

## 平台目录

`web/` 只为预览，不启动引擎，界面是空状态，`fixtures.dart` 已经删掉。`android/` 的 MainActivity 先 `System.loadLibrary("bridge")` 再 `nativeInit(applicationContext)`，把 JavaVM/Context 交给 ndk-context；`pipefader/session` 这个 MethodChannel 负责私有路径、存储权限和 USB 卷事件，细节见 `.agent/android.md`。`linux/` 用 GTK 读 map 文件字节。`windows/` 是 `flutter create --platforms=windows` 生成的 runner，`windows/CMakeLists.txt` 里加了一条 install 规则把仓库根目录的 `target/release/bridge.dll` 拷到 exe 旁边，`bridge.dll` 缺失时 CMake 只 warning、不失败。

## 产物

Windows：`flutter/build/windows/x64/runner/Release/pipefader_gui.exe`，同目录要有 `bridge.dll`。Android：`flutter/build/app/outputs/flutter-apk/app-release.apk`，`jniLibs/arm64-v8a/` 里的 `.so` 是手工编 Rust 放进去的，`flutter build` 只负责打包，不会重编 Rust。

## 测试

`flutter analyze` 和两个 widget 测试的命令在各平台的 `.agent/dev-*.md` 里。菜单和文案改动用 `--plain-name` 过滤，不主动生成 golden 或截图；`golden_test.dart` 缺参考图时本来就会失败，不作为门槛。
