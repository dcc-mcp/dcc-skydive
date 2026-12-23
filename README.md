# DCC Buddy Voice

A Windows voice and text surface for DCC Buddy. Speak a goal, check the detected app and proposed change, then say **确认** or **confirm**. Say **停止** or **stop** to end local control. The client resolves targets from the request, foreground window and available DCC registrations. It asks for clarification when the target is ambiguous.

**Windows x64 · Apple Silicon preview** · [Releases](https://github.com/dcc-mcp/dcc-skydive/releases) · [Build and verification](docs/release.md) · [Reference research](docs/skydive-research.md)

## Setup

1. Download the MSI or extract the entire ZIP. Verify SHA-256 using `SHA256SUMS`. This preview is unsigned. The MSI installs in the current user's profile, with a Start menu entry. The portable client is `dcc-buddy-voice.exe`. Keep the model, DLLs and tools together.
2. Use Windows x64 with WebView2, .NET Framework 4.8 and an available input device. Standalone startup leaves capture off. Use the microphone button for local recognition. Settings lets you choose a device. Text works without a microphone.
3. Speak a short request or type it. Common commands work offline with X-ASR. Enable **智能规划** to allow CueMesh to send complex text goals to the selected runtime. Choose a configured runtime from the model menu.
4. Check the target and preview before approving changes. **Esc** stops from the panel, **Ctrl+Alt+Esc** stops globally and **Ctrl+Alt+Space** restores the surface when the shortcuts are available. Stopping cannot undo an already committed edit.

| Say or type | Behavior |
| --- | --- |
| 打开计算器 · Open PowerPoint | Find an installed app and verify its launched window, or activate an existing one |
| 显示控件 · Find Title | Read accessible controls or highlight a unique name |
| 填写 Title 为蓝天 · Toggle Grid · Click Apply | Preview an ordinary control action, then use a fresh element reference and read back |
| 显示网格 · 点击四十五 · 拖动一到九 | Show a 9 × 9 grid and address it by number |
| 向下滚动 · 输入你好 · 按下 Ctrl 加 Shift 加 S | Send scoped mouse or keyboard input to the verified foreground window |
| 按住 Shift 点击五 · 依次按 Ctrl+A 然后 Ctrl+C | Modified clicks and guarded key sequences |
| 按住 Shift 中键拖动一到九 · 按住 Ctrl 向上滚动 | Modified pointer gestures on Windows |
| 放大四十一 · Zoom forty one | Subdivide the highlighted grid and address a finer target |
| Set Title to blue sky then toggle Grid | Plan changes to distinct named controls in one window. Stop if a previous step cannot be verified |
| 把 PPT 这页标题改成微软雅黑 | Change the title placeholder on the current slide. Also supports selected text or current-slide text boxes. Leaves edits unsaved |
| 在 Blender 里创建一个马克杯 | Add an editable mesh through the registered Blender DCC MCP adapter and verify the geometry |

Use the [Blender adapter](https://github.com/dcc-mcp/dcc-mcp-blender) with the `blender-data-geometry` skill available. PowerPoint must be running with a writable document and reachable document automation service. No macros or executable commands from the model are accepted.

## Models and conversations

The bundled CueMesh 0.14.1 service starts on demand on a private loopback port. It needs a signed-in runtime for planning and a configured realtime provider for WebRTC. Runtime, model, reasoning effort and speed choices come from the service. A runtime without a published model list exposes its default. The execution model and audio provider are separate.

To use a compatible local service, set `CUEMESH_API_URL` and `CUEMESH_TOKEN`. Optional `DCC_BUDDY_AGENT`, `DCC_BUDDY_SESSION`, `DCC_BUDDY_MODEL`, `DCC_BUDDY_EFFORT` and `DCC_BUDDY_TIER` select initial settings. Use `dcc-buddy-cli.exe` for text diagnostics.

Desktop integration uses the MSI path and a native pipe. A compatible Desktop voice button explicitly enables listening with the active runtime, catalog and conversation. The integration requires the local-only embedded CueMesh endpoint. A LAN-enabled service is refused.

**实时通话** negotiates WebRTC audio through CueMesh. Microphone audio goes to the configured realtime provider during a call. Mute pauses transmission. Hang up ends audio while preserving committed work. Stop also requests backend cancellation. Check the original conversation for approvals or uncertain outcomes. Headphones help avoid acoustic feedback.

## Keyboard capability API

Run `dcc-buddy-cli keyboard` for the pinned Windows catalog or `dcc-buddy-cli keyboard --chord "Ctrl+Alt+Shift+Win+F24"` for a single parse. Neither command sends input or requires CueMesh credentials. DCC-CUA publishes the same vocabulary as `runtime.keyboard` in `dcc-cua manifest`. See [the native input contract](https://github.com/dcc-mcp/dcc-cua/blob/71de33fb39ddbdbc5ace3de3f8d5c69b798e3788/docs/windows-keyboard.md).

The Windows matrix tests 134 base keys across 192 modifier selections. OS-reserved chords, volume and media keys can be recognized without being authorized for exact-window execution. Firmware-only Fn combinations depend on the device. Held keypresses support movement keys with optional Shift. Use text input for layout-independent characters.

## Limits

The preview has a bounded action set. It cannot guarantee every desktop action or arbitrary workflow. Passwords, privileged surfaces, system-wide shortcuts, unregistered DCC instances and ambiguous windows can be refused. Speech recognition may mishear names. Use text for precise punctuation. No automatic screenshot uploads or silent replay after failure.

The Apple Silicon preview uses bundle IDs to open installed applications. Try “Spotlight Calculator” to request the app directly. Command chords are sent as guarded key sequences. The Mac build is ad hoc signed, not notarized or tested interactively. PowerPoint document editing, Windows modifier gestures, the Desktop launch button and global shortcuts are Windows-specific.

For networks requiring a configured relay, the RTC peer reads `DCC_BUDDY_TURN_URL`, `DCC_BUDDY_TURN_USER` and `DCC_BUDDY_TURN_CREDENTIAL` at connection time. A service answer alone does not prove an audio path. Use local speech recognition and CueMesh text planning when realtime connectivity is unavailable.

MIT licensed. See the included notices and [asset provenance](hud/assets/sources.json).
