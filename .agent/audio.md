# 音频

`crates/audio` 是实时引擎，不做文件 IO、不碰配置文本。`deck/` 是播放状态和 transport，`flow/` 是 time-stretch 的流式装载（分段计算、流式装载，分离时间跑赢播放时间就算实时），`fx/` 是效果器，`mixer/` 是推子、EQ、通道、多输出和限幅，`pipeline.rs` 把 mixer 挂到音频后端上，`ringbuf.rs` / `sync.rs` 是跨线程传递。

`mixer/` 里分两半：`Mixer` 只有 DSP（通道、两条 bus、路由下标），`Sink`（`mixer/output.rs`）只有设备（cpal stream、环、水位、开流/重开那一套）。环那条路上，一个 block 是 `mixer.process(&ctx)` 之后 `sink.deliver(&mixer)`，`Sink::open`/`refresh` 顺便报告设备允许的路由（`Routes`）。

只有一个目的地在响时，引擎换另一条路：混音器搬进那个设备的回调（`engine.rs` 的 `Engine`，由 `Sink::adopt_inline` 装进去），回调要多少帧就渲染多少帧，没有环。命令/查询从 `Op` 队列进回调，`route_engine` 在块边界应用；`output refresh` 和 `mixer reload` 在这个模式下要重启（引擎在回调里，拿不回来）。两条路的分界就是“有几个 destination 真的在响”。

时间契约是硬的：`BLOCK_SIZE = 256`，引擎按这个节奏被喂数据，`OUTPUT_RING_CAPACITY = 4096`、`PREFILL_FRAMES = 2048`。回调里不分配内存、不做文件 IO，命令走通道到引擎线程。

## 采样率

引擎只有一个采样率（`[live.audio].sample_rate`，模板默认 44100），所有输出都开在这个率上。`OutputConfig.sample_rates` 是白名单，留空等于"只接受引擎的率"；设备开不了这个率就让这个输出进 `Disabled` 并在日志里说明原因（`preferred_config` 找不到匹配的配置，`unsupported_message` 给出设备实际支持的率/通道/格式），**不做偷偷重采样**——那样会整体变速。

这条规则决定了各平台的默认值：Windows 的 WASAPI 共享模式只给系统的混音格式（普通笔记本就是 48k，44.1k 会让所有输出都被禁用），Android 的 AAudio 通常也是 48k，所以两边的首启模板都是 48k 单 master（`profile::seed_device`）。Linux 有 ALSA 的 `plug`/`sysdefault` 会替你做重采样，所以桌面保持 44.1k 带 cue 的模板。

## 输出

`[[mixer.output]]` 每项有 `name`、`role`（master / cue）、`device`（大小写不敏感的名字子串，或者设备索引，省略就是系统默认设备）、`channels`（设备上的左右声道对）、`sample_rates`。名字子串是唯一三端一致的标识；Android 上 Party Mix 下面那个 `OPD2407` 就是手机扬声器。

`channel_pair` 的兜底是 `(0,1)`，所以在只有两声道的设备上给 cue 配 `[2,3]` 是开不起来的；宁可禁用并留日志，也不要让两路输出写同一对通道。同时开多个设备时各自有自己的 ring，mixer 只跑一次。

后端一律走 cpal：Linux 是 ALSA，Windows 是 WASAPI，Android 是 oboe（依赖 `ndk-context`，由 MainActivity 的 `nativeInit` 填好；填不上时 producer 线程会在回报前 panic，表现就是 `the audio thread exited before reporting`）。

延迟的现状、和 Serato / djay / Mixxx 的结构对比、分阶段的迁移顺序见 `latency.md`。

## 拓扑变更

桌面改 `[[mixer.output]]` 之后由后端即时 reload。Android 不在 producer 线程上开关 stream（oboe 会卡音频回调），所以只写配置，backend 在 `MenuStateDto.restart_required` 里标出来，关菜单时弹确认走 PendingIntent 重启；采样率、keylock block、stems provider 这类需要新进程的项走同一条确认。
