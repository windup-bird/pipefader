# 曲库

`crates/library` 管"重建即可恢复"的那一半：SQLite 里的 sources / lists / tracks / tags / cue / grid / analysis，加上扫描、分析和波形峰值。原始文件永远是权威，库删了重扫就行。

## 路径

库文件固定是 `<cache>/library.sqlite3`，缓存根由 `library::cache_root()` 决定：`$PIPEFADER_CACHE` → 前端安装的目录（`library::install_cache_root`，由 `app::paths::install` 调用）→ 平台缓存目录（Windows `%LOCALAPPDATA%\Pipefader`、Linux `$XDG_CACHE_HOME/pipefader`、macOS `~/Library/Caches/Pipefader`）→ `./.cache`。`LibraryDb::open_default()` 走同一个函数，所以 TUI、Flutter 桌面和 Android 打开的是同一种布局，别在别处再拼一次路径。

`stems` 的缓存（`crates/stems` 里的 `cache_root`）还是自己的相对 `.cache`，跟曲库没统一，动它之前先确认 app 那条链路。

## 来源

`Source` 有 `kind`（folder / rekordbox / serato / virtualdj …）和 `origin`（本地 / USB）。文件夹来源由用户指定，存在 `[preference.library].folders`；Rekordbox、Serato、VirtualDJ 的本地库路径由 `app::state::local_roots()` 给，按平台拼：Windows 用 `%APPDATA%\rekordbox`、`%APPDATA%\Pioneer`、`Documents\VirtualDJ`，macOS 用 `~/Library/Application Support/Pioneer/rekordbox`、`Documents/VirtualDJ`，Linux 用 `~/.config/rekordbox`、`~/.VirtualDJ` 这些；取不到就按存在性过滤，不用 `cfg`。

USB 的挂载和拔出进同一个扫描入口：桌面由 `usb::watch`（`/sys/block` + `udisksctl`）喂 `ScanService::volume_mounted` / `volume_unmounted`，Android 由 Kotlin 的 `StorageVolumeCallback`（API 30+）或 media 广播（API 29）拿到卷根，经 `pipefader/session` 转给 Dart 再走 FRB。

## 扫描与分析

`ScanService` 是单 worker、顺序跑：walk 目录、读标签（`tags`）、写 tracks，进度和结果通过事件回前端，完成后发 `LibraryChanged`。分析（beat/key）在 `analyser/`，缓存键是 `ANALYSIS_ALGORITHM` + `ANALYSIS_VERSION`，改了分析算法要把版本顶上去，否则老网格不会重算。网格编译在 `grid_compiler` 和 `beat_spec`，响度在 `loudness`。

菜单的 Analyse 分析当前 list（`analyse_list`），后端排队跑，不阻塞 UI；桌面和 Android 共用同一路径。

## 导入

`library/import/` 下是各家的读取器：`folder`、`rekordbox`（含 SQLCipher 加密的 `exportLibrary.db`，靠 `PRAGMA key` 解密，所以 Android 上必须用 vendored OpenSSL）、`serato`、`vdj`。导入的 cue 表和网格存进库，之后跟扫描出来的结果一起用。

## 波形

`waveform.rs` 算峰值列并存缓存；滚动波形走 bridge 的 `waveform_strip` 查询（带 overscan），不塞进 60Hz 的 tick 里。CUE 渲染用的峰值在 `app::waveform` 里投影成前端要的形状。
