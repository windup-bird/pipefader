# 架构

TUI 和 Flutter 共用同一个 Rust 后端。分界很简单：会同时被两个前端用到的行为放 `crates/app`，引擎和纯数据放更底层，前端只负责输入和绘制。新增功能先想清楚属于哪一层，再决定落点。

## crates

`protocol` 是命令、配置、输出状态、波形提示这些跨 crate 的数据类型。`audio` 是实时引擎：推子、EQ、FX、time-stretch、mixer 和多输出，自己不做文件 IO。`library` 管曲库、扫描、分析和波形缓存，同时是缓存目录的唯一解析点。`controller` 管 MIDI 端口、map、router 和 guide 的数据模型。`media` 解音频和封面，`stems` 是可选分离。

`app` 是前端共用层：一份 config.toml 的读取/写回、命令解析与分派、会话状态、MIDI 连接、浏览器模型、波形投影，以及 `config::{profile, output, map, settings, preference}`、`devices` 和 `paths`。`tui` 是终端前端，只做终端输入、布局和绘制。`bridge` 是唯一的 FFI 边界，只做 FRB DTO、动作转发和会话线程。`flutter` 是 GUI，不直接读配置、不拼业务状态。

`library` 在 `app` 下面，所以路径解析放它那儿：`library::cache_root()` 按 `$PIPEFADER_CACHE` → 前端安装的目录 → 平台缓存目录（Windows `%LOCALAPPDATA%\Pipefader`、Linux `$XDG_CACHE_HOME/pipefader`、macOS `~/Library/Caches/Pipefader`）→ `./.cache` 取值，库文件固定是 `<cache>/library.sqlite3`。`app::paths` 只是转发：`install()` 把前端给的缓存根交给 `library::install_cache_root()`，`cache_dir()` / `library_db()` / `log_dir()` 都从那里取。

## 平台差异

平台差异一律落在 `app` 或更底层，用 `cfg` 或前端注入的方式处理，不在前端页面里按平台分支写业务逻辑，也不在 Dart 里重写一遍 Rust 已经知道的规则。已有的三处：路径和缓存根（`library::cache_root`、`app::paths`）、首启配置（`profile::ensure` / `ensure_default`，Windows 和 Android 用 48k 单 master 的那份模板，Linux/macOS 用 44.1k 带 cue 的原模板）、音频设备（`audio` 里 cpal 换后端，采样率不匹配时禁用输出而不是偷偷重采样）。新增平台差异先想清楚默认值，再决定是 `cfg` 还是让前端注入。

## 数据流

TUI 直接拿 `app` 的会话和引擎命令通道。Flutter 走 `EngineClient → crates/bridge → 会话线程/引擎`；动作不经过会话线程，所以慢查询不会卡 UI。会话线程存在的理由是 `AppState` 持有 `MidiSession`，而 midir 的连接不是 `Send`。

状态走一条 `Stream<SessionEvent>`：`Tick` 约 60Hz，带 deck transport、通道电平、波形提示列；`Loaded`、`WaveformReady`、`CoverReady`、`LibraryChanged`、`Log` 是低频事件。FX 参数附在 tick 里降频发送。滚动波形峰值走单独的 `waveform_strip` 查询，带 overscan。

## 配置

配置来源是一个字符串：真实文件路径，或内建哨兵 `BUILTIN_PROFILE = "<built-in>/config.toml"` / `BUILTIN_MAP = "<built-in>/mapping.toml"`。内建内容编译进二进制，不落盘，所有读取都经过 `profile::read_profile_text` / `read_map_text`；内建 profile 和 map 只读。

首启时 `profile::ensure_default()` 把平台默认路径（Windows `%APPDATA%\Pipefader\config.toml`、Linux/macOS 走 XDG）和同目录 `mapping.toml` 写出来，TUI 和 bridge 都调它；写不出来就打 warning 继续跑内建模板，不阻塞启动。Android 由 Kotlin 经 `pipefader/session` 把 `filesDir/pipefader` 交给 `frb.start`，装进 `app::paths` 后走同一个 `profile::ensure`。

写配置统一用 `toml_edit`，保留注释和键顺序。`profile` 管 controller 指针和整体 profile，`output` 管 `[[mixer.output]]` 的增删/绑定，`map` 枚举 controller map 并能把用户选中的 map 校验后装进 profile 目录，`preference` 读写曲库文件夹，`settings` 管可编辑项。`settings::pages` 直接描述 Mixer / Audio / Analysis / Display 的分组和选项，GUI 只渲染；新增字段改 Rust 和 i18n，不改 Flutter DTO。GUI 通过 bridge 的 `menu_state`、`output_*`、`midi_*`、`set_midi_*`、`import_midi_map`、`disable_controller`、`library_*`、`analyse_list`、`set_setting` 调它们；TUI 直接调同一批 app 函数。

map 候选是内建 map 加 profile 同目录下能解析成 controller map 的 `.toml`，当前 map 即使不在目录里也会出现在列表。内建 map 的内容来自 `controllers/numark_partymix_3.toml`，菜单名是 “Numark Party Mix 3”；写 map 前先验证，内建哨兵写入 profile 时原样保留，不能当相对路径拼。`app::browser::playlist_tree` 是曲库树的后端来源：返回 `parent_id` 和 `has_children`，bridge 只做 DTO 映射。

## 日志

bridge 把 boot 阶段、panic 和 Flutter 侧上报的错误写到 `app::paths::log_dir()`（默认 `<cache>/logs`）下的 `bridge.log`，每行带毫秒时间戳并立即 flush；没有 log 路径时只把 error 打到 stderr。打开日志后还会把进程的 stderr `dup2` 到同一个文件，cpal/audio 的 `eprintln` 和 panic backtrace 一起落盘。Flutter 的 `FlutterError.onError` 和 `PlatformDispatcher.onError` 通过 `log_client_error` 落到同一个文件；Android 上同一行还会镜像到 logcat 的 `Pipefader` 标签。

## TUI

`crates/tui` 分 `main.rs`（参数和启动）、`repl.rs`（命令行）、`preference.rs`、`procmon.rs`（进程资源显示）和 `tui/`（主界面、菜单、设置页、波形视图、弹层）。菜单和选择器共用 `popup.rs` / `picker.rs`，不要在页面里另画一套。stderr 只在启动早期用来打 warning，正常输出都进界面。

## FFI

FRB 2.13.0 固定在 `crates/bridge/src/api.rs` 与 `flutter/lib/bridge/generated/`。改了 `api.rs` 或 DTO 才重跑 codegen，生成物两端都提交、不手改，命令见 `.agent/dev-linux.md`。
