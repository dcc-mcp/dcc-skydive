# 电脑操作的四个环节

2026 年 12 月 23 日核对了 [OpenSky `20b21ac1`](https://github.com/saadkamal/opensky/commit/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a) 与 [Freefall `9c4912dd`](https://github.com/walidboulanouar/freefall/commit/9c4912dd4ae3ff9a6736c58af90fafb826fee931) 的源码。下表说明这些版本提供的路径。未在同一台机器、同一场景跑过两款产品，不能据此给速度排名。

Computer Use 指智能体观察界面、决定操作、执行并检查结果的过程。无障碍树是其中一种观察方式。它能列出应用公开的按钮、文本框、状态和位置。窗口里的一块三维画布可能只公开一个控件，画布中的每个模型未必有独立节点。

| 环节 | OpenSky | Freefall |
| --- | --- | --- |
| 感知 | 从 [Electron 视频取帧与局部细节](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/screen-sample.js#L28-L50)。[处理命令时启动控件读取](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/guard.js#L533-L566)，在未同意分享标签时推理可先开始。 | [Windows 使用 Windows.Graphics.Capture](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/src/win/capture.rs#L1-L14)，保留采集会话。私有模式只合成目标实例的窗口。实时代理[按变化发送画面](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/live/agent.py#L270-L297)。 |
| 找目标 | [先在可见控件里寻找唯一匹配，失败时可请求模型看图](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/docs/commands.md#L202-L214)。Windows 辅助进程用 [UI Automation 缓存和命中测试](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/windows-helper.cs#L104-L188)。 | 语音说“搜索框、第二个结果”等名称时，[先查无障碍元素表，再由视觉模型在最新帧定位](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/live/resolve.py#L1-L11)。表内有角色和边界，执行前[重新定位元素](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/elements.py#L1-L14)。 |
| 执行 | 可用 [InvokePattern](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/windows-helper.cs#L264-L295) 触发合适的按钮。另有 [Windows 真实键鼠和 macOS CGEvent](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/native.js#L55-L154)、[Linux AT-SPI](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/linux.js#L1-L24) 以及单独的 [浏览器 DOM 操作](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/browser/control.js#L355-L394)。 | [Windows 后台模式优先控件模式，也支持限定目标的窗口消息。前台模式使用 SendInput](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/README.md#L49-L61)。[后台组合键有限制](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/src/background.rs#L1-L11)。[macOS 后台优先 AX，可按进程投递事件，前台模式使用 CGEvent](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/app/Sources/FreefallClient/Executor.swift#L46-L83)。 |
| 核实与停止 | [检测重绘、目标漂移和不确定的点击结果](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/guard.js#L16-L48)。控件编号也有时效和单次使用限制。 | [捕捉用户接管与释放未抬起的键鼠](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/README.md#L56-L64)。[实时操作、定位、检查和较长任务有不同分支](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/live/agent.py#L1-L15)。 |

## 如何解释小模的实测

* Maya 工具架按钮可能有无障碍节点，但触发后应用可以没有任何场景变化。我们看到过语义调用返回成功而大纲没有新增物体。验证必须再看大纲和视口，不能把收到操作回执当作建模成功。
* 关闭面板的 NVIDIA 浮层仍有全屏窗口。我们实测这个窗口禁用、分层、置顶、允许鼠标穿透，整窗属性查询成功且 flags 和 alpha 同为零。只有同时核实接收窗口和焦点时，才允许这种输入路由。对截图的遮挡保护仍然有效。见 [DCC-CUA #654](https://github.com/dcc-mcp/dcc-cua/pull/654) 和 [Windows 分层窗口命中测试规则](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#layered-windows)。
* 另一项失败在进程启动阶段。测试工具先启动小模、小模再请求启动应用时，内层驱动拒绝未核实的标准用户启动环境。独立运行同一客户端后成功启动 Maya。无障碍树无法解决这一类失败。
* [第 50 次记录](../benchmarks/windows-voice/case-50.csv)中，最后有声帧到定稿为 2.305 秒，定稿到决策为 12.943 秒，启动请求到找到编辑窗口为 57.266 秒，另有 36.775 秒用于绑定和录制。首帧到第一次看图决策为 11.598 秒，点击到回执为 0.144 秒。独立回读只确认一个球。界面过小，后续两次建议在画面变化后作废，智能体要求检查窗口。整个过程不能记作成功。

## 适合复用的原则

1. 智能体解释完整目标。普通字段、复选框和菜单优先用同一授权实例的唯一控件。关联不可靠、重名或无障碍树缺失时，用最新窗口画面重新判断。敏感字段、脚本区、付款、权限和跨实例操作保留限制。
2. 三维视口、自由拖动和修饰键用有目标校验的真实输入。遇到真实覆盖层时停止，不能因为一次失败就改用后台消息重放。目标、会话、用户的新要求或焦点变化都会令旧输入作废。
3. 在应用已获授权时，并行准备下一帧和控件读取。可以在本机预听期间做可撤销、无副作用的准备。收到最终指令前不根据临时转写修改文档。
4. 给每个操作定义可独立观察的结果。文字读实际值，开关读最终状态，建模查对象名、数量和位置，导入再检查目标软件中的对象。保存、启动、语音通话也要分别验证。

[OpenAI 的 Skydive 说明](https://openai.com/index/meet-skydive/)披露了连续桌面视频与流式音频处理。公开说明没有给出内部无障碍树的使用比例。普通 [OpenAI Computer Use 接口](https://developers.openai.com/api/docs/guides/tools-computer-use/)和 [Gemini Computer Use](https://aistudio.google.com/docs/computer-use) 也提供截图驱动的工作方式。仅凭同一种模型名称或系统无障碍权限，无法推出使用了同一种实时链路。

参见[历史时延与可复核范围](skydive-latency.zh-CN.md)和[复核方法](../benchmarks/windows-voice/README.md)。
