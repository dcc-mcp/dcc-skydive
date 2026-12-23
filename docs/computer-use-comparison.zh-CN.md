# 电脑操作的四个环节

2026 年 12 月 23 日核对了 [OpenSky `20b21ac1`](https://github.com/saadkamal/opensky/commit/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a) 与 [Freefall `9c4912dd`](https://github.com/walidboulanouar/freefall/commit/9c4912dd4ae3ff9a6736c58af90fafb826fee931) 的源码。下表说明这些版本提供的路径。未在同一台机器、同一场景跑过两款产品，不能据此给速度排名。

Computer Use 指智能体观察界面、决定操作、执行并检查结果的过程。无障碍树是其中一种观察方式。它能列出应用公开的按钮、文本框、状态和位置。窗口里的一块三维画布可能只公开一个控件，画布中的每个模型未必有独立节点。

| 环节 | OpenSky | Freefall |
| --- | --- | --- |
| 感知 | 从 [Electron 视频取帧与局部细节](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/screen-sample.js#L28-L50)。[处理命令时启动控件读取](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/guard.js#L533-L566)，在未同意分享标签时推理可先开始。 | [Windows 使用 Windows.Graphics.Capture](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/src/win/capture.rs#L1-L14)，保留采集会话。私有模式只合成目标实例的窗口。实时代理[按变化发送画面](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/live/agent.py#L270-L297)。 |
| 找目标 | [先在可见控件里寻找唯一匹配，失败时可请求模型看图](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/docs/commands.md#L202-L214)。Windows 辅助进程用 [UI Automation 缓存和命中测试](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/windows-helper.cs#L104-L188)。 | 语音说“搜索框、第二个结果”等名称时，[先查无障碍元素表，再由视觉模型在最新帧定位](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/live/resolve.py#L1-L11)。表内有角色和边界，执行前[重新定位元素](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/elements.py#L1-L14)。 |
| 执行 | 可用 [InvokePattern](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/windows-helper.cs#L264-L295) 触发合适的按钮。另有 [Windows 真实键鼠和 macOS CGEvent](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/native.js#L55-L154)、[Linux AT-SPI](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/linux.js#L1-L24) 以及单独的 [浏览器 DOM 操作](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/browser/control.js#L355-L394)。 | [Windows 后台模式优先控件模式，也支持限定目标的窗口消息。前台模式使用 SendInput](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/README.md#L49-L61)。[后台组合键有限制](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/src/background.rs#L1-L11)。[macOS 后台优先 AX，可按进程投递事件，前台模式使用 CGEvent](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/app/Sources/FreefallClient/Executor.swift#L46-L83)。 |
| 核实与停止 | [检测重绘、目标漂移和不确定的点击结果](https://github.com/saadkamal/opensky/blob/20b21ac1b82d2a05b92a70ff3d1d26b76f81ac3a/app/controls/guard.js#L16-L48)。控件编号也有时效和单次使用限制。 | [捕捉用户接管与释放未抬起的键鼠](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/clients/windows/README.md#L56-L64)。[实时操作、定位、检查和较长任务有不同分支](https://github.com/walidboulanouar/freefall/blob/9c4912dd4ae3ff9a6736c58af90fafb826fee931/src/freefall/live/agent.py#L1-L15)。 |

## Try CUA、DCC-CUA 和小模分别负责什么

当前 [DCC-CUA 的 Rust 依赖清单](https://github.com/dcc-mcp/dcc-cua/blob/00e77920c9673b92c2eab593cbc46f0ae82f8e13/Cargo.toml#L43-L48) 固定了 [loonghao/cua 的 45deda28](https://github.com/loonghao/cua/commit/45deda28cb2e50a38156efda84c0531158a36bde)。这是 trycua/cua 的分支。上游最新功能、这个固定版本的能力和小模允许使用的操作必须分别检查。驱动可以查控件、捕获窗口和发送输入。谁来听语音、什么时候让模型决定、何时可以继续执行，由客户端和 CueMesh 共同决定。

| 平台 | 上游路径 | 当前消费端与证据 |
| --- | --- | --- |
| Windows | [UI Automation 命中和调用结果](https://github.com/trycua/cua/blob/4cf5e5d46ad7956aba10407a97cf8f5b27dd437f/libs/cua-driver/rust/crates/platform-windows/src/tools/click.rs#L70-L99)、窗口消息和前台输入 | 已在隔离 WPF 表单跑通合成中文通话、一次决策、两个控件和独立回读。三维视口仍需窗口画面和真实输入。 |
| macOS | [AX、Quartz/HID、ScreenCaptureKit](https://cua.ai/docs/cua-driver/concepts/platform-support) | 分开构建 Intel 和 Apple Silicon。需用户授予辅助功能与屏幕录制权限。Windows 的双控件短路径和跨应用实验没有在 Mac 实机验收。 |
| Linux X11 | [AT-SPI、X11 原生输入](https://cua.ai/docs/cua-driver/concepts/platform-support) | 新增 GTK 客户端构建。固定的 [DCC-CUA 能力清单](https://github.com/dcc-mcp/dcc-cua/blob/00e77920c9673b92c2eab593cbc46f0ae82f8e13/crates/dcc-cua-cli/src/manifest.rs#L427-L445) 限定本机非合成 X11，可移动、主键点击、拖动和键序列。不承诺远端或被遮挡窗口。 |
| Linux Wayland | [合成器、Portal 和焦点权限](https://github.com/trycua/cua/blob/4cf5e5d46ad7956aba10407a97cf8f5b27dd437f/libs/cua-driver/rust/crates/platform-linux/src/input/delivery.rs#L8-L26) | 即使 GTK 界面能启动，也不能把它算作精准控制通过。当前固定版的精确像素输入不支持 Wayland 或 XWayland。 |

上游[驱动架构说明](https://cua.ai/docs/cua-driver/concepts/how-cua-driver-works)还描述了单次观察下的有序输入。它有不同的 SDK、MCP 和宿主入口。不能只根据上游工具名假设当前 DCC 的任务权限允许调用。小模仍然对每一步重新检查窗口和回读。

## 其他方案带来的工程选择

| 参考实现 | 可复用的思路 | 在小模中的边界 |
| --- | --- | --- |
| [微软 UFO²](https://arxiv.org/abs/2504.14603) 和[混合控件识别](https://github.com/microsoft/UFO/blob/eae3c0a8d168c47cb10df0652e293e092eda1078/documents/docs/ufo2/core_features/control_detection/overview.md#L3-L25) | 普通控件与视觉结果去重，模型一次规划多个低风险步骤。 | 一条语音中的有序表单更改可共用一次决定，完整目标、原值、最终状态和各步授权仍需分别核实。 |
| [UI-TARS](https://arxiv.org/abs/2501.12326) 和[桌面操作器](https://github.com/bytedance/UI-TARS-desktop/blob/3ac2cb8d946d78d5ff92ad17b318eaafa18c178c/multimodal/gui-agent/operator-nutjs/src/NutJSOperator.ts#L10-L60) | 用图像理解没有语义节点的应用区域，分离决策和键鼠实现。 | 三维视口和自绘工具条优先用精确窗口帧。学习接口设计，执行仍通过项目驱动。 |
| [Anthropic Computer Use 示例](https://github.com/anthropics/anthropic-quickstarts/blob/9089c6a3c9cee90dcc882aacad5a7b79589d890d/computer-use-demo/computer_use_demo/tools/computer.py#L99-L167) | 在隔离桌面换算坐标、发送键鼠并取新图。 | 屏幕缩放和等待渲染会影响可用性。参考示例的固定延迟不代表模型的推理速度。 |
| [LiveKit Agents](https://docs.livekit.io/agents/multimodality/audio/) | 确认用户说完前可提前准备，内容改变则作废。 | 小模只并行做本地预听、已授权窗口预读和连接准备。没有把未定稿语音交给第二个模型，也不能提前写文档。 |
| [OpenAI 实时 VAD](https://developers.openai.com/api/docs/guides/realtime-vad) 和 [Gemini Live 工具调用](https://ai.google.dev/gemini-api/docs/live-tools) | 区分语音起止、实时音频、工具调用和取消。 | 公开 API 能力不能等同于当前 Codex 订阅的 CueMesh 会话。Codex 通话转交其他运行器使用最终文字。Helium 原声使用整句录音，尚未证明可接收同一电话的持续音频和视频。 |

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

## 已做过的对照

* 第 55 次走逐步看图路线，15.422 秒发出第一个编辑。第二步点击被真实遮挡挡住，网格未改变。第 57 次同一句合成中文由智能体一次返回两个目标状态。小模核对语句中的名称、值和顺序，并在推理期间本地预读。6.624 秒发出首个输入，8.951 秒完成全部回读。第 58 次重拨同一会话复述，检查后零写入。完整时间见[分段样本](../benchmarks/windows-voice/README.md)。这是不同构建的单次数据，不能把差额全部归给某项优化。
* 第 59 次在核实应答的服务、会话、模型与目标后先建立静默连接。网络连接先于智能体就绪 2.314 秒。实际样本在两个条件满足之后发送。独立读取任务提前准备，操作回执之后才读取新值，用时 216 毫秒。网络先连通的时间不代表端到端提速。
* Maya 的无障碍接口在测试中返回过拒绝，但界面状态仍然变化。当前数值组试验只借助无障碍树读取字段身份、边界、原值、焦点和最终值。智能体给出相邻字段组和新数值，前台键鼠每次使用新观察，提交一项后核对整组，发现其他值变化就停止。不向 Maya 发送 MEL、Python 或场景插件命令。
* [第 68 次实验](../benchmarks/windows-voice/case-68.csv)中，十个对象的三轴都已回读。前七组耗时中位数从 15.927 秒降至 9.338 秒。独立菜单遮挡父窗口后，继续点击被拒绝。接手人员通过 DCC-CUA 在独立菜单打开“导出当前选择”，在新建 Blender 测试实例导入同一个 FBX，并从界面逐项核对十个名称和 30 个坐标。坐标从厘米换算为米，轴顺序由 (x,y,z) 变为 (x,−z,y)。自动化统计仍为部分完成。
* 同一实验中，Blender 路径栏收到键鼠回执后仍显示原值。接手人员在文件浏览器中逐层选择目录完成导入。不能用“已经发出路径”代替“已选择指定文件”。
* 复核了 [Mac 的精确窗口限制](https://github.com/dcc-mcp/dcc-cua/blob/v1.35.0/crates/dcc-cua-core/src/runtime/session/unix_pixels.rs#L122-L139)和 [X11 取帧](https://github.com/dcc-mcp/dcc-cua/blob/00e77920c9673b92c2eab593cbc46f0ae82f8e13/crates/dcc-cua-core/src/runtime/session/unix_pixels.rs#L7-L43)。Mac 改为同一窗口逐次观察。X11 保留受限预取。两端只给模型列出随包驱动可以执行的前台操作。

[OpenAI 的 Skydive 说明](https://openai.com/index/meet-skydive/)披露了连续桌面视频与流式音频处理。公开说明没有给出内部无障碍树的使用比例。普通 [OpenAI Computer Use 接口](https://developers.openai.com/api/docs/guides/tools-computer-use/)和 [Gemini Computer Use](https://aistudio.google.com/docs/computer-use) 也提供截图驱动的工作方式。仅凭同一种模型名称或系统无障碍权限，无法推出使用了同一种实时链路。

参见[历史时延与可复核范围](skydive-latency.zh-CN.md)和[复核方法](../benchmarks/windows-voice/README.md)。
