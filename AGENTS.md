# 项目指令

## 工作方式
动手写代码或改文件之前，先把方案说出来：改哪些文件、大致怎么做、有什么取舍。方案我确认后再执行。遇到难点、命令执行异常久、拿不准的细节、或者有多种合理做法时，停下来问我，不要自己挑一个方向就往下走。宁可多问一句，也不要事后返工。不确定的事情不要猜。

## 架构与边界
`crates/app` 是 TUI 和 Flutter 共用的业务层，配置、会话、命令分派、设备/输出/map、MIDI 连接、曲库路径和波形投影都放这里。`crates/tui` 只做终端输入和绘制，`crates/bridge` 只做 FRB DTO 和动作转发，`flutter/` 只做界面和交互。新增跨前端行为先落 app，再让两边调用；不要在 tui 或 bridge 里复制配置解析、设备枚举、输出或 map 写入这类逻辑。

后端行为统一在 `crate/app`，并且按跨平台写：同一个行为在 Windows、Linux、Android（以及以后的 macOS）上应该是同一份实现。平台差异——路径、缓存目录、采样率、设备枚举、权限、首启默认值——落在 app 或更底层的 crate，用 `cfg` 或前端注入处理，不在前端页面里按平台分支。更不要用 Dart 在界面层重写一遍 Rust 已经知道的规则，Flutter 只负责渲染、输入和调用 app API。

配置统一走 `app::config`：`profile` 管一份 config.toml 和 controller 指针，`output` 管 `[[mixer.output]]`，`map` 管 map 候选，`settings` 管可编辑项。内建 profile/map 只读，写文件用 `toml_edit` 保留注释；内建哨兵不要当普通相对路径拼坏。缓存目录和库文件只有 `library::cache_root()` 一个解析点，别在别处再拼一遍。

## 代码与 UI
简洁高效，复用优先。Flutter 侧的视觉、文案、布局和菜单规范见 `.agent/ui.md`，结构和依赖约束见 `.agent/flutter.md`；做按钮、推子、菜单前先看 `controls/`、`units/`、`layout/menu/` 里有没有现成的，不引第三方 pub 依赖。

## 命令边界
需要 sudo 的命令一律给我来运行，不要尝试绕开。不要改文件权限、不要用用户目录里的变通做法规避权限问题。装不了系统包就直说，把需要装的东西列出来。

`git` 不执行 `push`，不私自 `commit`、`switch`、`merge`、`rebase`。不改 remote URL，不改 git config，不加 `Co-authored-by` 或其他署名。需要提交时把命令给我，由我来跑。commit message 用中文，简短直白。

工作区外的文件可读不要编辑，除非询问后我同意。

## 测试
先 `cargo check` / `flutter analyze`，再跑受影响用例；完整的 `cargo test -p app -p tui -p library` 和 Flutter 两个 widget 测试放到收尾。菜单、文案这类局部改动优先用 `--plain-name` 过滤，不主动生成 golden 或截图。各平台的命令、SDK 环境和已知会失败的用例见 `.agent/dev-windows.md`、`.agent/dev-linux.md`、`.agent/dev-termux.md`。

## 构建
桌面（Windows / Linux）、Android APK、termux chroot 的构建命令分别在 `.agent/dev-windows.md`、`.agent/dev-linux.md`、`.agent/dev-termux.md`。Android 平台本身的限制、权限和已知坑见 `.agent/android.md`。改了 `crates/bridge/src/api.rs` 才重跑 FRB codegen。

## 文档
`.agent/` 是给 agent 看的现状文档：`project.md` 讲目标，`architecture.md` 讲分层、数据流、平台差异落点、配置和日志，`flutter.md` / `ui.md` / `audio.md` / `midi.md` / `library.md` / `android.md` / `latency.md` 讲各自那一块，环境文档是 `dev-windows.md` / `dev-linux.md` / `dev-termux.md`，变量清单在 `env.md`。环境变量只从 `scripts/env.ps1`、`scripts/env.fish`、`scripts/env.sh` 里来，命令示例不要再手写一长串 env。`bugs.md` 和 `user-plan/` 是我写的，不要动。这些文档供 agent 自查，简明扼要，节省 token；旧的方案稿和过期计划直接删，不在这里堆历史。

不要主动更新 README、docs、wiki，除非我明确要求。需要写时用自然段说清楚，简明扼要，别铺开分点列表和表格，加粗能不用就不用。读起来像人写的笔记，不要像模板生成的说明书。
