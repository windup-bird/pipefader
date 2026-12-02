# MIDI

`crates/controller` 是纯逻辑，不依赖前端：`ports` 枚举并打开端口（`list_ports` / `open`，桌面上就是 midir），`msg::Decoder` 把字节流解成事件，`map` 解析 map 文件并做 MIDI 到命令的映射，`router` 维护每个 unit/deck 的模式状态，`translate` 处理旋钮的增量合并和归一化，`guide` 是 map 编辑器的数据模型，`preset` 是内建预设。

`app::midi` 把上面这些东西接到会话上：`MidiSession` 持有端口和 router 的命令通道，`read_map_pair` 同时读 map 和 `DeckRoutes`，`attach` / `attach_file` 建立连接，`resolve_with` / `resolve_via_engine` 解析端口和 map。连接哪些端口由 `connection_specs()` 决定：配置里的 `[[controller]]` 是常规来源，运行时在菜单里选的端口优先（即使用户把 `[controller]` 全注释掉）。`report_unresolved` 把找不到的端口报成 notice，不静默吞掉。

## map 文件

内建 map 来自 `controllers/numark_partymix_3.toml`，编译进二进制，菜单名是 “Numark Party Mix 3”。首启 seed 会把它写成配置文件同目录的 `mapping.toml`。候选列表是内建 map 加上 profile 同目录里能解析成 controller map 的 `.toml`；用户选的 map 由前端读字节（Android 走 SAF，Linux 走 GTK），后端校验后复制进 profile 目录并写回 `[controller].map` 指针。内建哨兵写进 profile 时原样保留，不能当相对路径拼。

## 平台

桌面走 midir（Linux ALSA、Windows WinMM），端口名是唯一的跨平台标识。Android 现在还是 A 方案：ndk-context 由 MainActivity 的 `nativeInit` 初始化，`controller::list_ports()` 能跑，midir 自己不请求 USB 权限，所以 MainActivity 在启动和 USB attach 时对带 MIDI streaming 接口的 `UsbDevice` 调 `UsbManager.requestPermission`，授权后 `openDevice` 才有机会成功。真机日志能看到 `midi: N port(s) [...]`。

B 方案是最终目标：Android 全交给 Kotlin 的 `MidiManager`，桌面继续 midir。要做的是把列端口、开端口、收字节、关端口抽成 backend（只在 `crates/bridge` / `crates/controller` 里选实现），字节经 JNI 喂给 `msg::Decoder`；`app::midi` 现在直连 midir 的 `Input`，不能只加一个 `ingest(bytes)`。走 B 之后如果 midir 从 Android 依赖里摘掉，`controller::ports` 要按平台条件编译，别让 `libamidi` 继续被链进来。Kotlin ↔ Rust 的 JavaVM/Application 初始化已经就是 `nativeInit`，两套方案都用得上，别删。

还缺的：热插拔回调、蓝牙 MIDI、可读的错误信息（都在 B 里一起做）。
