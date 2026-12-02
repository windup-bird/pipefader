# 项目

Pipefader 是跨平台的 DJ/演出混音软件：一个 Rust 后端，两个前端——终端里的 TUI 和 Flutter GUI。Linux、Windows、Android 上跑的是同一份配置、同一个曲库、同一套 MIDI 映射；Web 只用来快速看界面，不是目标平台。

追求的方向：跨平台一致，同一行为不在每个前端各写一份；低占用，启动快、常驻内存小，前端不引第三方 UI 库、不打包字体和图标；低延迟，音频回调里不分配内存、不做文件 IO，波形峰值走缓存不在 tick 里重复传；高性能，推子、EQ、FX、time-stretch、多输出都在 Rust 引擎里算，曲库分析走后台单 worker；简洁易用，界面元素少、默认值能直接出声，不要求用户先配一堆东西。

要赢的点是 Mixxx 太重、Rekordbox 和 Serato 绑硬件和订阅、djay 在 Windows 和 Android 上要么慢要么阉割。Pipefader 的目标是 Windows 上比 djay 省，Android 上功能不缩水，能直接读 rekordbox/Serato/VirtualDJ 的库和 U 盘，MIDI 自己映射并三端通用，代码开源、可以部署到一体机上。

明确不做的：Web 只能预览，不承诺能出声；不做订阅和云端账号；Android 以侧载为主，为此主动用了全文件访问权限，不追 Play 商店的合规。

现状：TUI 和 Flutter 都能起引擎，曲库扫描/分析、波形、多输出、MIDI map、菜单设置这些主链路已经通了；Android 能出 arm64 release APK，但真机上还有"没声"和完整 MIDI（B 方案）没做完。
