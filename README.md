# DCC SkyDive Voice

Speak a complete goal or type it in DCC SkyDive. The client resolves the app, checks its window and asks when the target is ambiguous. Say **停止** or **stop** to stop further actions. The optional [Computer Use mode](docs/computer-use.md) uses the active window image, keyboard and mouse. It requires no application plugin.

**Windows x64 · Apple Silicon · Intel Mac · Linux x64 previews** · [Releases](https://github.com/dcc-mcp/dcc-skydive/releases) · [Build and verification](docs/release.md) · [Reference research](docs/skydive-research.md) · [Skydive 架构和实测时延](docs/skydive-latency.zh-CN.md)

## Setup

See the [cross-project analysis](docs/computer-use-comparison.zh-CN.md) and [reproducible voice measurements](benchmarks/windows-voice/README.md) for how to distinguish an input acknowledgement from an independently verified result.

1. Download the MSI or extract the entire ZIP. Verify SHA-256 using `SHA256SUMS`. This preview is unsigned. The MSI installs in the current user's profile, with a Start menu entry. The portable client is `dcc-skydive.exe`. Keep the model, DLLs and tools together.
   The minimal package contains the voice client, CueMesh, DCC MCP, DCC-CUA and the local speech model. The PowerPoint adapter and `dcc-skydive-cli.exe` are optional integration and diagnostic tools. Maintainers can add them with `-IncludePowerPoint` and `-IncludeCli` when invoking the package scripts.
2. Windows requires WebView2 and .NET Framework 4.8. Standalone startup leaves the microphone off. The three controls below 小模 open a new chat, start the selected voice mode and show recent messages. A new Codex profile starts a live call when you press voice. That call can share the selected window with the planner and perform ordinary actions directly. Existing preferences are preserved. To stay offline, choose **本机识别** before speaking or launch with `DCC_SKYDIVE_LOCAL_ONLY=1`.
3. Local X-ASR works offline. When the client needs a planner it shows the unexecuted request. **仅发送本次文字** sends that text once to the selected runtime. Discarding, stopping, switching conversations or changing targets invalidates the request. It also expires after 90 seconds. Set `DCC_SKYDIVE_LOCAL_ONLY=1` to disable remote planning and live calls entirely.
4. To change the voice source or decision model, open **语音与执行** from the chat. A new standalone call prefers GPT‑6.1 Terra at low reasoning effort when it is listed locally and no model has been selected. The call setting does not send typed requests or local dictation. Enabling **电脑操作** also grants the selected runtime access to those requests and target window images. Use disposable documents and keep the target visible.
5. **Ctrl+Alt+Esc** stops further steps and **Ctrl+Alt+Space** opens the chat when those shortcuts are available. Settings supports per-action shortcuts, including push-to-talk and a hardware preset using F13–F24. A stop preserves the conversation. Check any in-flight edit before retrying.

Set `DCC_SKYDIVE_DISABLE_MICROPHONE=1` for a process that should never access audio input. The Desktop handoff opens text input in this mode. Explicit test files can still be played.

With Computer Use off, the client supports the following shortcuts and adapters. Direct execution defaults to on for supported field edits, explicit checkbox states and validated document operations. Other mutations show a review first. Switch to **逐条确认** to review every change.

| Say or type | Behavior |
| --- | --- |
| 打开计算器 · Open PowerPoint | Find an installed app and verify its launched window, or activate an existing one |
| 显示控件 · Find Title | Read accessible controls or highlight a unique name |
| 填写 Title 为蓝天 · Toggle Grid · Click Apply | Preview an ordinary control action, then use a fresh element reference and read back |
| 显示网格 · 点击四十五 · 拖动一到九 | Show a 9 × 9 grid and address it by number |
| 悬停在四十一 · Hover 41 · 中键点击四十一 | Point without pressing a button or use the middle button on Windows |
| 向下滚动 · 输入你好 · 按下 Ctrl 加 Shift 加 S | Send scoped mouse or keyboard input to the verified foreground window |
| 按住 Shift 点击五 · 依次按 Ctrl+A 然后 Ctrl+C | Modified clicks and guarded key sequences |
| 按住 Shift 中键拖动一到九 · 按住 Ctrl 向上滚动 | Modified pointer gestures on Windows |
| 放大四十一 · Zoom forty one | Subdivide the highlighted grid and address a finer target |
| Set Title to blue sky then toggle Grid | Plan changes to distinct named controls in one window. Stop if a previous step cannot be verified |
| 帮我在语音测试画布里把标题填成蓝天，然后打开网格 | Preview a local form edit. Fields already at the requested state are skipped |
| 不要了 · OK，我不需要了，改成把标题填成白云 | Cancel pending steps. A replacement requires fresh evidence and approval |
| 把 PPT 这页标题改成微软雅黑 | Change the title placeholder on the current slide. Also supports selected text or current-slide text boxes. Leaves edits unsaved |
| 在 Blender 里创建一个马克杯 | Add an editable mesh through the registered Blender DCC MCP adapter and verify the geometry |

Use the [Blender adapter](https://github.com/dcc-mcp/dcc-mcp-blender) with the `blender-data-geometry` skill available. PowerPoint must be running with a writable document and reachable document automation service. No macros or executable commands from the model are accepted.

## Models and conversations

The bundled CueMesh service builds from [the realtime capability fix](https://github.com/dcc-mcp/cuemesh/pull/177) and starts on demand on a private loopback port. It still reports 0.14.1. Runtime, model, reasoning effort and speed choices come from the service. A runtime without a published model list exposes its default. The execution model and audio provider are separate.

**本机识别** uses local X-ASR. **Codex 通话** uses the signed-in Codex voice provider through CueMesh, with Desktop WebRTC as the default media engine. Its final transcript goes to the selected agent. **Helium 原声** sends a completed WAV utterance via the local Antigravity ACP runtime. This option requires a signed-in `agy` CLI and registers a dedicated planner with the local CueMesh service on first use. It cannot provide a continuous two-way call. The client never sends a second copy of a live utterance to the WAV route.

To use a compatible local service, set `CUEMESH_API_URL` and `CUEMESH_TOKEN`. Optional `DCC_SKYDIVE_AGENT`, `DCC_SKYDIVE_SESSION`, `DCC_SKYDIVE_MODEL`, `DCC_SKYDIVE_EFFORT` and `DCC_SKYDIVE_TIER` select initial settings. Use `dcc-skydive-cli.exe` for text diagnostics.

Desktop integration uses the MSI path and a native pipe. A compatible Desktop voice button explicitly enables listening with the active runtime, catalog and conversation. The integration requires the local-only embedded CueMesh endpoint. A LAN-enabled service is refused.

Desktop compatibility is capability-based. Codex Desktop is supported through its private CueMesh endpoint when it is running, or through the bundled `codex.exe app-server` discovered from the official Windows package when standalone mode needs to start a planner. Other Desktop products are supported when their local QMesh catalog exposes a compatible ACP or App Server runtime. Installing a Desktop alone does not prove that it exposes this contract. The current Antigravity Desktop package exposes helper and RTC binaries but no verified ACP server command, so the Helium route still requires the signed-in `agy` CLI.

**Codex 实时通话** requests the Codex subscription provider explicitly. It never falls back to a separately billed API key. When Codex Desktop is installed, standalone mode can use its bundled `codex.exe app-server` automatically. A running compatible Desktop instance is preferred through its private CueMesh loopback endpoint. A real call sends microphone audio only after the peer connects and the session is checked. CueMesh handles final transcripts. The client does not resubmit duplicate transcripts from the data channel. Mute suppresses input. Stop cancels pending work and requests a backend interruption. Hanging up closes the media connection. A successful negotiation alone does not establish bidirectional audio. Check the original conversation for remote approvals and uncertain outcomes.

The model picker marks the current DCC SkyDive recommendation when the provider catalog exposes the candidate. The current policy recommends `gpt-6.1-terra` with low reasoning for realtime voice and visual work. The provider catalog does not currently expose a stable vision-capability field, so the badge is a product recommendation rather than a claim that the model name proves vision support. If a provider exposes a genuine no-thinking effort, the picker labels it **不思考 · 最快**. DCC SkyDive keeps the lowest verified supported effort as the default and never sends an unsupported effort just to reduce latency.

## Keyboard capability API

Run `dcc-skydive-cli keyboard` for the pinned Windows catalog or `dcc-skydive-cli keyboard --chord "Ctrl+Alt+Shift+Win+F24"` for a single parse. Neither command sends input or requires CueMesh credentials. DCC-CUA publishes the same vocabulary as `runtime.keyboard` in `dcc-cua manifest`. See [the native input contract](https://github.com/dcc-mcp/dcc-cua/blob/00e77920c9673b92c2eab593cbc46f0ae82f8e13/docs/windows-keyboard.md).

Windows builds include [the overlay routing fix](https://github.com/dcc-mcp/dcc-cua/pull/654). A disabled pass-through layer can coexist with verified input. An interactive overlay, an ambiguous recipient or a changed target still blocks delivery. The client never disables an overlay or replays a refused edit automatically.

The Windows matrix tests 134 base keys across 192 modifier selections. OS-reserved chords, volume and media keys can be recognized without being authorized for exact-window execution. Firmware-only Fn combinations depend on the device. Held keypresses support movement keys with optional Shift. Use text input for layout-independent characters.

## Limits

The preview has a bounded action set. Passwords, privileged surfaces, system-wide shortcuts and ambiguous windows can be refused. Speech recognition may mishear names. Use text for precise punctuation. Computer Use sends images only after permission. A failed physical input is never automatically replayed. A visual assessment can miss details even when the input receipt is valid.

To limit observation and operations to an existing instance, launch with `--target PID WINDOW_ID` or choose **只操作当前目标** in settings after locating a document. A host-bound instance cannot switch to another app through a voice request.

For named fields on Windows, **本机识别** can prepare an authorized window while you speak. Pin the target, enable direct execution and keep **电脑操作** off for this path. The client waits for the final command, checks that the same window and field are still available, then reads back the change. An active Codex call also requires a completed, matching planner decision. See the [speech-to-edit benchmark](benchmarks/windows-voice/speech-to-edit/README.md) for the timing method and scope.

### Native control across platforms

| Platform | How the client observes a permitted window | Available input in pixel mode |
| --- | --- | --- |
| Windows x64 | Retained window stream and a new observation immediately before input | Keyboard, text, hover, clicks, drags and scrolls. Selected gestures allow modifiers. |
| macOS arm64 and x64 | A fresh, exact-window snapshot per observation. Keep the target in front and grant Accessibility and Screen Recording. | Hover, primary click, primary drag and a limited key sequence including Command and F1–F12. |
| Linux x64 | Retained stream on a local non-composited X11 session. Keep the target in front. | Hover, primary click, primary drag and key sequences with Ctrl, Alt, Shift and F1–F24 where the base layout supports them. |

The Mac preview is ad hoc signed and awaits notarization. On Linux, extract the complete tarball and run `./dcc-skydive` in its directory. A GTK window opening on Wayland or XWayland does not enable computer control. Mac and Linux builds pass through native CI. Interactive acceptance on those desktops is pending. The two-application transfer experiment, the multi-control speech shortcut, the Desktop launch button and PowerPoint document editing currently require Windows. See [the test boundaries](docs/release.md).

For networks requiring a configured relay, the RTC peer reads `DCC_SKYDIVE_TURN_URL`, `DCC_SKYDIVE_TURN_USER` and `DCC_SKYDIVE_TURN_CREDENTIAL` at connection time. A service answer alone does not prove an audio path. Use local speech recognition and CueMesh text planning when realtime connectivity is unavailable.

MIT licensed. See the included notices and [asset provenance](hud/assets/sources.json).
