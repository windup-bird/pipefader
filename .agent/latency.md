# 延迟

## 现状

延迟是三段相加。生产者线程按 0.9 个 block 的节奏循环，渲染的门是 `outputs().needs_block(BLOCK_SIZE)`（`pipeline.rs:354`，`output.rs` 的 `below_watermark`）：既要放得下一整个 block，也要环里还不到水位。没配 `target_frames` 时第二问恒真，也就是历史上那个“填满为止”，稳态下每个环停在 `capacity - 256 .. capacity`，听到的是环容量本身（`live.rs:18`，4096 帧 = 93ms @44.1k / 85ms @48k），不是 `prefill_frames` 那 46ms。

配了 `[live.audio] target_frames` 就换成“到水位就停”：容量还是 `ring_frames`（只要装得下一次设备回调），听得见的只是水位加设备 buffer。水位不能低于“一次回调 + 两个 block”，设备真实回调尺寸是运行时学的（`Output::tune_target`，从首回调的整块大小和稳态最大回调取大者），比配置值高就自动抬水位并打一行日志。之后还有一条兜底：真补了静音就再抬一个 block（一次一个，不直接跳满），所以填小了的表现是日志里一句话加延迟慢慢爬，而不是稳态爆音。

生产者线程现在要实时优先级（`rt.rs`）：Windows 走 MMCSS 的 Pro Audio（`AvSetMmThreadCharacteristicsW` + `AVRT_PRIORITY_CRITICAL`），拿不到就退回 time-critical，和 cpal 给回调线程的档位一致；Linux/Android 走 `SCHED_FIFO 80`，没权限就只打一行日志（`chrt -f 80 pipefader` 也能达到同样效果）。注意它治的是“线程被系统晾住”，治不了“水位比设备端点 buffer 还浅”。

环后面还有设备 buffer：`device_buffer_frames` 默认 `None`（`output.rs`），cpal 0.15 的 ALSA 在默认档写死 25ms period / 100ms buffer（`set_hw_params_from_format`），于是 Linux 上再加 100ms。`widen_output_rings`（`mixer/mod.rs:230`）只在稳态回调装不下时才把环撑到 `wanted + 4*block`：首回调索要的整块 `avail`（默认档 4410 帧）不再计入环容量（`CallbackStats::record` 跳过第一次），否则环一开就永久停在设备整块 buffer 上；那一块现在只用来算水位。

合计 Linux 默认约 190–220ms，Windows/Android 也有 85ms 的环地板，keylock 再叠 46ms 的 STFT 读前量（`live.rs:33`）。播放头和波形仍然比声音提前一个环：实测值有了，但还没人按它回退。

零补静的代价在 Windows/WASAPI shared 上量过一次（48k、`device_buffer_frames = 512`、跑满 60–90 秒）：水位 4096（等于填满）中位 84ms、补静音 0；水位 2080 中位 51ms、90 秒 0 次；水位 1024 中位 21ms、一分钟 1 次 64–448 个样本（1–9ms 静音）。也就是说“一次都不补”的天花板在这台机器上是 ~51ms，因为 shared mode 的端点 buffer 本身就有 ~2000 帧（42ms），回调随时可能一次要这么多。想要 20ms 又不补静音，就得让混音直接算进回调（Stage 3），失败形态从“环被抽干”变成真正的 xrun；再要更低则是 WASAPI exclusive（Stage 4）。

实测已经有了，走的是设备自己的时间戳：cpal 的 `OutputCallbackInfo::timestamp()` 给 `callback` 和 `playback` 两个 instant，三个后端都填（ALSA 用 `playback = callback + delay()`，是硬的；WASAPI 按端点 buffer 的剩余空间换算，cpal 源码里自己标了 TODO 说这是估算；oboe 用 `getTimestamp`）。回调里算出的 playback 延迟记进 `CallbackStats`（`output.rs`），加上生产者侧能读到的环水位就是“现在交进去的样本多久之后出声”。`OutputStatus` 因此有 `ring_frames`（实际容量，含被撑大的）、`fill_frames`、`latency_frames`，`Meters` 有全输出的 `latency_frames`（取最差的一条）。`output list` 打 `lat 12.3ms ring 1024 fill 384`，TUI 顶栏有实测就显示 `lat`，没有才退回带 `ring` 标签的配置值。还没量到的是“混音到交进环”那一段（一个 block 量级）和 keylock 的读前量，Windows 上那个数也别当几位有效数字用。启播前那段补静音不算 underrun（`CallbackStats::padded` 等生产者写进第一块之后才开始数）。

## 结构上的问题

延迟仍然是结构属性：DSP 跑在生产者的实时线程、由环喂设备，等价于“离线渲染 + 声卡”。水位加上实时优先级把“环容量”换成了“水位 + 设备端点 buffer”，剩下的天花板就是这个端点 buffer——环要不补静音就得比它深。要越过这条线只能让混音算进回调，也就是 Stage 3。

多输出没有共同时钟：`needs_block` 要求所有输出都要下一个 block，最慢的设备决定生产节奏，快的那侧迟早被抽空；一个 4 通道声卡的 main/cue 被拆成两条 stream、两个环、两次启动，既不共用时钟也没有对齐手段。Mixxx 用一个 clock-ref 设备加 FIFO 漂移补偿解决的正是这件事。

生产者线程是普通优先级（`pipeline.rs:207`），没有 SCHED_FIFO / MMCSS / AAudio 高优先级，只能拿大环吸收调度抖动，这是环必须大的直接原因。另外 `BLOCK_SIZE = 256`（`lib.rs:50`）是“控制到出声”的量化粒度，44.1k 下 5.8ms，比 Serato 的整个 buffer 还大，想进 5ms 以内必须缩块；引擎也没有采集路径，DVS 这种输入输出同钟的东西现在无处安放。

## 外部参照

Serato 的计量单位是 USB 帧。官方 Audio 设置里那节叫 USB Buffer Size (Latency)，建议从 5ms 起，文档说软件把音频切成小 chunk，chunk 越小搓盘跟手越好；掉音排查文档说软件通过 USB 发 isochronous 流，“fed at precise intervals from our USB buffer”，时钟在设备和厂商驱动那边，外部混音模式下混音和 cue 由硬件做。所以是一条设备流、一个 5ms 的 buffer，软件不叠队列。见 <https://support.serato.com/hc/en-us/articles/223447488-Audio>。

djay 把 buffer 交给 OS：macOS/iOS 里不能改 buffer 和采样率，Windows 是唯一暴露的地方，建议从 256 samples 起、512/1024 兜底，并推荐 WASAPI Exclusive；单耳机口用 Split Output，主输出和 cue 分左右声道，仍然是一条流。见 <https://help.algoriddim.com/topic/troubleshooting/reduce-audio-midi-latency>。

Mixxx 是 callback 渲染的参照：clock-ref 设备的 PortAudio 回调直接跑 `EngineMixer::process`（`src/soundio/soundmanager.cpp:606`，commit 3eb7d1e），buffer 是 64..4096 帧的可调档位、默认 1024（23ms），副设备只有 3 chunk 的 FIFO 加逐帧漂移补偿，PipeWire 下强制 quantum，实测延迟经 `output_latency_ms` 发给波形补偿。xwax 更极端：ALSA hw、240 samples（5.4ms）、拒绝 plug 重采样。NI 的调优文档也是同一套话术，buffer 128 起步、1024 兜底。人耳的适应门槛按 DJTechTools 的说法在 15ms 上下。

## 迁移顺序

Stage 0 只改配置：`[live.audio] target_frames = 1024`、`device_buffer_frames = 512`，用 `output list` 的 `lat`/`fill`/underruns 验证。`target_frames` 是这次新加的键，`ring_frames` 留在默认 4096 当容量就够了。仓库里的 `profile/config.toml` 就是首启模板，改它等于改所有新装的默认值，先只在自己机器的 config 里试。

已经这么量过一次（Windows/WASAPI、48k、`device_buffer_frames = 512`）：不配 `target_frames` 时 `fill` 一路上涨到 3296–3648、`lat` 78.7–86.0ms；配 1024 之后 `fill` 在 288–864 之间摆、`lat` 16.0–28.0ms，同一个二进制、同一个设备。Windows shared mode 的有效 period 就是 ~1056 帧（22ms），`Fixed(512)` 会被夹上去，所以这台机器上水位低于 1312 帧会偶尔补 64–384 个样本；Linux 那边回调尺寸稳定，`raise_target_for_callback` 会自动抬到“回调 + 一个 block”。看 underruns 是不是在长，长了就是水位比设备一次回调还浅。

Stage 1 动后端结构：一个物理设备开一条 stream、按 `channels` 在回调里分流，消灭第二环和启动偏移；Linux 默认别走 `default`（dmix/plug 拿不到固定 buffer），优先 `hw:` 或 PipeWire 强制 quantum；播放头和波形按实测延迟回退（上报已经做了）。device buffer 只能在 `BufferSize::Fixed(v)` 这一档上调：cpal 的 ALSA 后端把 period 固定成 v/4，WASAPI 是 buffer duration，oboe 是 capacity，想单独指定 period 只能自己开平台流，那是 Stage 4 的事。落点是 `mixer/output.rs` 的建流部分、`mixer/config.rs` 的输出分组和 `mixer/mod.rs` 的 `Outputs`。

Stage 2 做完了：`target_frames` 水位、`needs_block` 的门、水位自学习、生产者线程实时优先级（`rt.rs`）。剩下的天花板不是这一段能解决的——端点的 buffer 比水位深，环就得补静音。落点 `pipeline.rs`、`output.rs`、`live.rs`、`rt.rs`。

Stage 3 才上 Mixxx 模型：clock-ref 设备在回调里跑 `Mixer::process`，生产者线程降级成准备线程（`Deck::new`、解码、分析留在外面，deck 通过无锁槽交接，旧 Arc 回传给准备线程释放），副设备用 2–3 chunk FIFO 加漂移补偿，延迟落到设备 period（2.9–5ms）。

已经走了两步。第一步：`Mixer` 不再持有设备，`Sink`（在 `mixer/output.rs`）单独拥有 `Outputs`、`OutputTuning`、`sample_rate` 和开流/撑环/水位那套逻辑；路由（`Routes`）也从设备那一半里分出来：`Sink::open`/`refresh` 报告设备允许的路由，`Mixer::with_routes` 接收它。第二步：目的地只有一个在响时，混音器直接搬进那个设备的回调（`engine.rs` 的 `Engine` + `Sink::adopt_inline`），`Output` 的环被丢掉，回调按声卡要多少帧就渲染多少帧；命令和查询走 bounded channel 进回调（`Op`/`Query`），回调用 `route_engine` 在块边界应用，答案从回调送回来。这时 callback 线程自己提实时优先级（`InlineRenderer` 第一次被调用时 promote，因为线程是 cpal 的）。

单目的地这台 Windows 机器上：`output list` 显示 `lat 10.0ms ring 0 fill 0`，20 秒真实播放 0 次补静音，播放头按实时推进；同一台机器走环 + 水位时是 84ms（填满）/51ms（水位 2080）/21ms（水位 1024，一分钟补一次）。10ms 就是设备自己报的 playback 延迟——环没了，也就没有“存货用光”这件事。

两个及以上目的地在响时仍然走环：一个 stream 才能当钟，副设备的 FIFO（2–3 chunk + 漂移补偿）还没做，因为副输出现在还需要“把生产者端从 `Output` 里拆出来交给回调”这一刀。inline 模式下 `output refresh`/`mixer reload` 会直接拒绝并要求重启，因为重建 destination 会连回调里那个引擎一起丢掉——正经做法是回调把 `Engine` 交还出来、重建 sink、再 adopt 一次，这是下一刀。

下一步是把 mixer 真正搬进回调的那些边角补完：`Engine` 交还（refresh/reload 不用重启）、副设备 FIFO、`Engine::fill` 里 `BLOCK_SIZE` 之外的块长（现在是按 256 帧渲染再切给任意长度，够用但多一层拷贝）。

多设备的做法已经换成“一个时钟设备 + 从设备 FIFO”：`Sink::take_feeds(clock)` 把其他每个在响的目的地的**生产者端**（`Feed`）交给时钟设备的回调，回调每渲染一块就往里发布一份；从设备的回调照常从自己的环里取，`drift_nudge` 按水位一帧一帧地补/丢（死区 = 一个 block，目标 = 两个 block），所以从设备只多十几个 ms、而且和主设备不漂。环那条路（`needs_block`/水位/`widen`）已经删掉，只有“没有任何设备在响”时才留一个按墙钟渲染的 `headless_loop`（decks、sync、效果照跑，只是没有输出）。`[live.audio]` 相应只剩 `sample_rate`、`device_buffer_frames` 和从设备 FIFO 的 `ring_frames`。

还没做：同一张 4 通道声卡上的 main+cue 现在还是两条流（一个当时钟、另一个当 follower，多付一个 FIFO），把它们合成一条多通道流是下一步；inline 模式下 `output refresh`/`mixer reload` 仍然要重启；WASAPI exclusive / AAudio 低延迟见下面 Stage 4。
Stage 4 是驱动层和采集，三件都不在当前环境里可验证，所以先写清卡点：

WASAPI exclusive 是这里面唯一能在本机（Windows + Realtek）做和量的：cpal 0.15 只走 shared mode，要 exclusive 就得自己开 `IAudioClient`（`AUDCLNT_SHAREMODE_EXCLUSIVE` + `EVENTCALLBACK` + 设备支持的 WAVEFORMATEXTENSIBLE），再用一个事件线程按 `GetCurrentPadding`/`Render` 喂数据。验收方式：`output list` 的 `lat` 要落到 `device_buffer_frames / 采样率`（256 帧 ≈ 5.3ms），播放头实时推进，两个 deck + keylock 不掉拍。shared mode 现在报的 10ms 是 cpal 估算的端点延迟，exclusive 之后自己要按“已排队帧数 / 采样率”算，这个数才有意义。

Linux 的 S4 不是代码而是选择：`resolve_device` 现在听 cpal 的，默认设备基本都是 `default`（dmix/plug），拿不到固定 buffer，`device_buffer_frames` 会被忽略。要么在 `[mixer.output] device` 里显式写 `hw:`/`plughw:`（PipeWire 环境写 `pipewire` 并让 quantum = 目标值），要么改 `resolve_device` 的默认优先级——后者得在真机上验证，否则换卡就开不出声。PipeWire 原生后端 cpal 没有，得自己实现，先不做。

AAudio 低延迟路径卡在 cpal 的 oboe 后端没设 `PerformanceMode::LowLatency`：要改就得 vendor 一份 cpal（和 `vendor/signalsmith-stretch` 一样），而 Android 的 Rust 构建目前卡在 vendored OpenSSL 需要 MSYS2 perl（见 `dev-windows.md`），所以这条路在环境修好之前无法验收。

采集（DVS 的前提）也是一样：`cpal` 能开输入流，但“输入和输出同钟”要先把输入挂到同一个 clock-ref 上，而时间码解码、相位对齐、按键位偏移校正都是单独的活，没有控制器在手就是写死代码。等真机接上再动。

每一步都用 underruns 计数和环水位验收，别拿听感当唯一标准。
