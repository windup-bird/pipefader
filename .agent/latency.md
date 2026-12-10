# 延迟

## 现状

延迟是三段相加。生产者线程按 0.9 个 block 的节奏循环，只在“所有输出环都能放下一整个 block”时渲染（`pipeline.rs:349`，`output.rs:1031` 的 `has_room`），这是个填满为止的控制器，稳态下每个环都停在 `capacity - 256 .. capacity`，所以听到的是环容量本身（`live.rs:18`，4096 帧 = 93ms @44.1k / 85ms @48k），不是 `prefill_frames` 那 46ms；prefill 只是启播时垫的静音，半秒内就被填平。

环后面还有设备 buffer：`device_buffer_frames` 默认 `None`（`output.rs:47`），cpal 0.15 的 ALSA 在默认档写死 25ms period / 100ms buffer，于是 Linux 上再加 100ms。`widen_output_rings`（`mixer/mod.rs:230`）还会在 ALSA 首回调索要整块 `avail`（默认档 4410 帧）时把环永久撑到 `wanted + 4*block`（5434 帧）且不再缩回，TUI 顶栏的 `ring 93ms` 读的是配置值，不一定是实际值（`tui/view.rs:284`）。

合计 Linux 默认约 190–220ms，Windows/Android 也有 85ms 的环地板，keylock 再叠 46ms 的 STFT 读前量（`live.rs:33`）。没有任何一处把实测延迟发回前端，播放头和波形永远比声音提前一个环。

## 结构上的问题

延迟在 pipefader 这里是结构属性：DSP 跑在生产者线程、由一个永远灌满的环喂设备，等价于“离线渲染 + 声卡”，延迟被环容量钉死，调参只能改钉子的高度。

多输出没有共同时钟：`has_room` 要求所有输出都有空间，最慢的设备决定生产节奏，快的那侧迟早被抽空；一个 4 通道声卡的 main/cue 被拆成两条 stream、两个环、两次启动，既不共用时钟也没有对齐手段。Mixxx 用一个 clock-ref 设备加 FIFO 漂移补偿解决的正是这件事。

生产者线程是普通优先级（`pipeline.rs:201`），没有 SCHED_FIFO / MMCSS / AAudio 高优先级，只能拿大环吸收调度抖动，这是环必须大的直接原因。另外 `BLOCK_SIZE = 256`（`lib.rs:50`）是“控制到出声”的量化粒度，44.1k 下 5.8ms，比 Serato 的整个 buffer 还大，想进 5ms 以内必须缩块；引擎也没有采集路径，DVS 这种输入输出同钟的东西现在无处安放。

## 外部参照

Serato 的计量单位是 USB 帧。官方 Audio 设置里那节叫 USB Buffer Size (Latency)，建议从 5ms 起，文档说软件把音频切成小 chunk，chunk 越小搓盘跟手越好；掉音排查文档说软件通过 USB 发 isochronous 流，“fed at precise intervals from our USB buffer”，时钟在设备和厂商驱动那边，外部混音模式下混音和 cue 由硬件做。所以是一条设备流、一个 5ms 的 buffer，软件不叠队列。见 <https://support.serato.com/hc/en-us/articles/223447488-Audio>。

djay 把 buffer 交给 OS：macOS/iOS 里不能改 buffer 和采样率，Windows 是唯一暴露的地方，建议从 256 samples 起、512/1024 兜底，并推荐 WASAPI Exclusive；单耳机口用 Split Output，主输出和 cue 分左右声道，仍然是一条流。见 <https://help.algoriddim.com/topic/troubleshooting/reduce-audio-midi-latency>。

Mixxx 是 callback 渲染的参照：clock-ref 设备的 PortAudio 回调直接跑 `EngineMixer::process`（`src/soundio/soundmanager.cpp:606`，commit 3eb7d1e），buffer 是 64..4096 帧的可调档位、默认 1024（23ms），副设备只有 3 chunk 的 FIFO 加逐帧漂移补偿，PipeWire 下强制 quantum，实测延迟经 `output_latency_ms` 发给波形补偿。xwax 更极端：ALSA hw、240 samples（5.4ms）、拒绝 plug 重采样。NI 的调优文档也是同一套话术，buffer 128 起步、1024 兜底。人耳的适应门槛按 DJTechTools 的说法在 15ms 上下。

## 迁移顺序

Stage 0 只改配置，不动代码：`[live.audio] ring_frames = 1024`、`device_buffer_frames = 512`，用 `output list` 的 underruns（`response.rs:128`）验证是否开始补静音，48k 下约 32ms。

Stage 1 动后端结构：一个物理设备开一条 stream、按 `channels` 在回调里分流，消灭第二环和启动偏移；`OutputTuning` 把 period 和 buffer 分开（现在 cpal 的 `BufferSize::Fixed(v)` 固定成 period = v/4，回调还一次拿到整个 avail）；Linux 默认别走 `default`（dmix/plug 拿不到固定 buffer），优先 `hw:` 或 PipeWire 强制 quantum；把实测延迟和环水位发回前端，播放头和波形按它回退。落点是 `mixer/output.rs` 的建流部分、`mixer/config.rs` 的输出分组和 `mixer/mod.rs` 的 `Outputs`。

Stage 2 是保留生产者线程的折中：`has_room` 换成“低于目标水位才生产”，`ring_frames` 退回抖动余量语义，生产者线程提实时优先级，延迟落到 2–4 个 block。落点 `pipeline.rs`、`output.rs`、`live.rs`。

Stage 3 才上 Mixxx 模型：clock-ref 设备在回调里跑 `Mixer::process`，生产者线程降级成准备线程（`Deck::new`、解码、分析留在外面，deck 通过无锁槽交接，旧 Arc 回传给准备线程释放），副设备用 2–3 chunk FIFO 加漂移补偿，延迟落到设备 period（2.9–5ms）。

Stage 4 是驱动层和采集：WASAPI exclusive、PipeWire 后端、AAudio 低延迟路径，以及和输出同钟的输入路径，这是 DVS 的前提。

Stage 0 之后每一步都用 underruns 计数和环水位验收，别拿听感当唯一标准。
