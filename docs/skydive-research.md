# Skydive on Windows — static product research

The composer and compact task view both declare **Expand voice input** and **Stop** controls. The real-time communication (RTC) library exports separate names for connection and audio readiness. These findings suggest keeping Stop within reach and showing audio readiness separately from connection progress.

## What the package declares

This review covers the two Skydive binaries and all ten shipped XAML files in Codex for Windows 26.1215.8310.0. It used static files only. No target execution, UI observation, account data, recordings or traffic were involved.

REA 6.7.0 `inspect-artifact` returned `unsupported_target` for each XAML file and issued no Evidence IDs. The table comes from a separate XML reader that checked element types, nesting, accessibility labels and visibility. The markup cannot establish when a collapsed control appears.

| Surface | Shipped declarations |
| --- | --- |
| First use · `Welcome.xaml`, `ReceiptPractice.xaml` | Three shortcut choices, taskbar and microphone instructions, typed and spoken practice prompts, a sample expense form, Stop instructions and screen-access waiting and check indicators. |
| Composer · `Skydive.xaml`, `ComposerMaterial.xaml` | Multiline input, saved draft, reasoning and speed options, hover, pressed and disabled styles. The microphone label mentions screen sharing. Startup and waveform indicators sit inside the microphone button. The composer declares an Esc hint, Stop and a separate stop-and-hide action. |
| Task · `TaskPill.xaml`, `TaskActivity.xaml`, `TaskWorkingTitle.xaml`, `TaskNotes.xaml` | The compact view groups a title with voice expansion and Stop, both initially collapsed in markup. Separate templates declare repeating activity cues and a pinnable file viewer with directory and file selectors. |
| Exceptions · `NoticePill.xaml`, `Feedback.xaml` | A blocked notice has room for a reason, action and dismissal. Feedback includes a session selector, rating, note, busy indicator, success, unconfirmed status and retry. |

## Independent binary checks

LLVM's `llvm-readobj` matched all 20 names imported by `Skydive.exe` from `SkydiveRTC.dll` against the DLL's 25 exports. The names refer to offer and answer, connection and audio readiness, video admission, keyframe requests, buffered bytes and statistics. A separate search for preselected, NUL-delimited words in the executable found listening, reconnecting, interrupted, mute and WebRTC. The order of states and the media sent during a call remain unknown.

## REA Evidence IDs

REA CLI 6.7.0 returned four records. Their input hashes matched the installed files. Resource inspection covered both PE32+ x64 resource trees and left payloads opaque. Managed inspection found no .NET CLI directory in either image.

| File | Operation and result | Evidence ID |
| --- | --- | --- |
| `Skydive.exe` | `inspect-pe-resources` · one manifest resource | `ev_5f946bfeb17445b8f29efee7eb9c679f918cd765b631189d2f04b7d8d95f24f5` |
| `SkydiveRTC.dll` | `inspect-pe-resources` · zero resources | `ev_33218f3fe6c184597a401c12bccfa1b7adae743b99f03fce7df3c2de04535503` |
| `Skydive.exe` | `inspect-managed-artifact` · managed metadata unavailable | `ev_6a4663296e5b79345f5725deb18479ea54e3cd3f55d69dc5313f6e9003a087b7` |
| `SkydiveRTC.dll` | `inspect-managed-artifact` · managed metadata unavailable | `ev_aaf38dbbd62dd5072e3087b3b20f6ec98f7ae2e3292a417244c3f0b3fbbfb8bf` |

## Windows 26.1218.6710.0 · outgoing audio

The newer installed build has a caller that checks audio readiness before entering a send loop. REA 6.7.0 and Ghidra 12.1.4 inspected the files offline. LLVM independently matched the import table to the call sites. The PE records identify the inputs. All call sites below belong to the executable.

| File | SHA-256 | REA resource evidence |
| --- | --- | --- |
| `Skydive.exe` | `889a934f2d68cb5109c9bd70bc2dc812cd0b8c76342bd1e9e2c909fa94f7366a` | `ev_4651e28ba19c33e16573b988bceee12cb4b977a6db48e5a28092111c5e0c7edd` |
| `SkydiveRTC.dll` | `738822b91f07e176a06acb9150253a5e654c41c09263eb83b1e6ec9788fe8721` | `ev_d864286ade162c0fb98d8e9daefe3f3a874d03ac3a6e276091cab0c385e89dde` |

| Question | Static observation | REA evidence |
| --- | --- | --- |
| Are the checks distinct? | `0x140840560` calls `skydive_rtc_ready`. A different routine at `0x140842580` returns zero when the peer is unavailable and otherwise calls `skydive_rtc_audio_ready`. | `ev_e63b931217701e6a748c0ba06f7be5a6228ab3e3326ab759592a4786c7cbfc2a` · `ev_6cf9bef7a8ff6d34944bf344cead09713de0f0539735e941885cce261d27ba1a` |
| Does audio readiness affect sending? | In `0x140176670`, a clear low bit from the readiness call at `0x1401766a1` skips the loop. The loop checks the result of the send routine called at `0x1401769bf` and exits on failure. | `ev_af772f7053d5fe5a52c8f6d104499a0e6a149c2e5059f84e8317eaa8863e5179` · `ev_f7a84c947ab2c0ddc5dacffdae0e26f6b64b8f027bfaa1db98444ae30c2ddb17` |
| What happens to incomplete blocks? | The send routine at `0x140842980` splits the accumulated count using a remainder modulo 960. It checks non-finite floats during conversion, calls `skydive_rtc_audio_v2` for complete groups and retains a remainder on success. | `ev_07390a0323c21ea0905c8889bddd4354199d1af06e8240e7746355459815a243` |

The default analysis timed out. The successful pass disabled Decompiler Switch Analysis, Stack and Function ID. These observations cover one direct call path. The runtime sample rate, packet cadence, mute policy, buffering inside the DLL and behavior of indirect callers remain unknown.

DCC SkyDive already uses 960 samples per 20 ms at 48 kHz. Our [capture code](../hud/src/audio_io/capture.rs) skips resampling for matching mono input. Our [voice controls](../hud/src/voice/control.rs) preserve mute across playback commands and invalidate stale blocks on resume. Those policies are local design choices. The [offline measurements](../benchmarks/windows-voice/README.md#麦克风分帧开销) cover sample processing and queue transfer.

## Windows 26.1218.6710.0 · video scheduling

This pass reused the executable hash and Ghidra profile above. It followed paths from the `SkydiveRTC.dll` imports into `Skydive.exe`. REA neither launched the program nor attached to a live process.

| Question | Observed control flow | REA evidence |
| --- | --- | --- |
| When can the client request video admission? | A callback at `0x1408440f0` forwards to `0x140848b90`. That routine requires an available peer and a return value of 1 from `skydive_rtc_ready` before calling `skydive_rtc_admit_video`. The other path calls a different routine. | `ev_1252577bced33c687b98e8fb3561b1af3236dec56249c4ab42128488ae1515db` · `ev_87040581234dd63f4522b93a1088ab82035c4175324b276887fb329547ead10f` |
| Does the keyframe signal reach decision logic? | `0x14016b8a0` calls a wrapper for `skydive_rtc_take_keyframe_request` and combines the low bit with two local conditions. Which downstream encoder options change remains unresolved. | `ev_0f2e778b76cb237b10d811c29cdcf2bb4bf4995e433db770c29179879a24931d` · `ev_c9edaa6419fc4a72611acf9b8cd3b2cc2056faa44c5e355d257872e33be1316d` |
| How is unfinished work released? | The teardown routine at `0x14083fe70` takes an exclusive lock, clears a stored pointer, records completion and conditionally calls `skydive_rtc_finish_video` after releasing the lock. This is consistent with one-time cleanup on that path. | `ev_de69749f66da865f3c17b9a9c45f0413691f52fe0078578f8b97b1595e0407a2` |
| Is there evidence of scheduled asynchronous work? | `0x140840280` stores the video admission callback before allocating a Swift task. Separately, `0x1401751f0` passes the keyframe handler to a Swift task switch. Neither site establishes the execution order of the two tasks. | `ev_e1978ecb911c8635a2c4f630d7d19e7047c414a2cda63c8f65f486e181ba552c` · `ev_8cc6c934f605471080f38c3dc363a13fbc611a9a9d096710de384b97f43f2870` |
| Where are elapsed times calculated? | Three routines reference reservation watches, cleanup, Swift continuous-clock duration calculations and advancing a clock instant. One watch registers the callback at `0x1408467a0`. These static references do not identify a timeout value or a particular server queue. | `ev_20ce1b6893586b18fd337e82c4b941228a22f85c1d27123bd8fcd06d240fb51a` · `ev_a02fd45eb7e725de39b915043da45b6120610f253dee18e92a96976bc4aa63e2` · `ev_b2239e0b31d98dd92a0ffcebfd89f22da4362b5091e909eb268a88f03dafe815` |

The checks support separating readiness, preparation and work submission. They cannot establish a frame rate, queue policy, model response time or speech-to-action latency. No runtime comparison with Skydive was performed. DCC SkyDive uses these observations as design guidance for a local, revocable window preparation step. It keeps the live planner receipt and fresh control checks before dispatch.

## Further parity pass from the existing REA evidence

The next pass follows the original decision and operation paths beyond the RTC import list. It uses the same `Skydive.exe` digest from the earlier investigation. The original executable does not expose a client-side branch that selects a special model implementation in these paths. That supports using the official model and service contract directly. Provider-side model behavior remains outside static executable evidence.

| Original path | Observed behavior | DCC SkyDive mapping |
| --- | --- | --- |
| `0x1401751f0` → `0x14016b8a0` | An async entry stores the full call context, allocates Swift tasks, and switches into the decision state machine. | Keep the call identity, target, cancellation receiver and decision context in one turn. Do not rebuild them per streamed delta. |
| `0x14016b8a0` | It checks the weak owner and readiness callbacks, takes a short exclusive state lock, snapshots the state, then schedules the next async operation. | Use a single fresh state snapshot before a physical dispatch, while allowing speech and planner events to arrive on separate tasks. |
| `0x140840280` | It validates two positive dimensions, creates an operation object and wraps the work in Swift's task cancellation handler with callback `0x1408440f0`. | Every visual operation needs an explicit cancellation scope, a bounded operation object and a callback that cannot outlive the turn. |
| `0x140848600` | `skydive_rtc_opening_v1` produces an opening/readiness state. The routine packs peer, audio and opening flags into local state under a lock. | Keep peer, audio, video and computer-operation readiness as separate timing stages. Do not treat a connected peer as proof that a visual frame is ready. |
| `0x140848b90` | Video admission checks `skydive_rtc_ready()` and calls `skydive_rtc_admit_video()` only after the peer is ready. Failure enters a cleanup path. | Admit target-window frames only after the exact target and planner gates pass. Audio can be measured independently from visual admission. |

The new local marker `computer_model_reply` is emitted immediately after the visual planner returns. This separates model response time from local parse, fresh observation, DCC-CUA admission, dispatch and independent readback. It is intentionally absent from the trust boundary. A model reply remains a proposal until the local verifier accepts it.

The main actionable parity rule is therefore a four-stage state machine.

1. Connect and identify the voice session.
2. Prepare the decision role and exact target independently.
3. Admit a fresh visual frame only when peer, target and operation gates are ready.
4. Submit one bounded action, then read back independently.

This order preserves the original readiness separation while allowing local preparation to overlap with speech and remote planning. It also gives the performance harness a place to measure each millisecond budget without attributing provider or network time to the local executor.

### Action-envelope parity boundary

REA evidence does not show a client-side semantic action planner. It shows a
native client that admits a ready RTC/visual path, owns cancellation and passes
the resulting work to another execution boundary. DCC SkyDive now makes that
boundary explicit with a local metadata-only action envelope.

~~~
remote proposal
  -> local literal/schema verifier
  -> envelope(id, target PID/HWND, observation ID, action kind, input kind)
  -> dcc-cua execute_action
  -> receipt(success/status)
  -> independent readback
  -> terminal(verified)
~~~

The envelope excludes field values, screenshots and credentials. It gives
REA/App Server replay evidence a stable correlation key without turning UI
telemetry into another authority path. A CUA task cleanup failure also kills
the owned task-jsonl child after the bounded stop wait, preventing stale
cursor/task workers from occupying the next exact-window queue slot.

### Independent Ghidra MCP revalidation

The original Codex MCP process had captured an old environment and reported Ghidra as unconfigured. An independent REA 6.7.0 process was started with `GHIDRA_INSTALL_DIR=C:\tools\ghidra_12.1.4_PUBLIC`, Java 21 and the following large-binary profile overrides.

```text
REA_GHIDRA_STARTUP_TIMEOUT_MS=900000
REA_GHIDRA_DISABLED_ANALYZERS=Decompiler Switch Analysis,Stack,Function ID
```

REA doctor reported Ghidra 12.1.4, headless analysis, native decompiler and Java 21 as healthy. The new function evidence was obtained from the same `Skydive.exe` SHA-256 as this document's original investigation.

| Function | New evidence | Result |
| --- | --- | --- |
| `0x140848600` | `ev_415b89bcb8c3fd4b0614515b223b1def2ce63a4704a7e3927c16b65ef581a826` | `skydive_rtc_opening_v1` is read, peer readiness is checked, and a compact readiness state is packed under the state lock. |
| `0x140840280` | `ev_d5dcf91c2a4c3a025337ee1b36fb870e92e6096f6112421c91f4c8d92cbfb652` | Positive dimensions are validated before allocating the operation and entering Swift's task cancellation handler with `0x1408440f0`. |
| `0x140848b90` | `ev_56fc6bc6c287a09605660c682a315c77cfddb7c551554cf1ec40a2f5c992bb59` | Video admission calls `skydive_rtc_admit_video` only after `skydive_rtc_ready()` returns `1`, otherwise it enters cleanup. |

These are static shipped-artifact observations. They do not prove a server queue policy or a runtime frame rate. They do establish the readiness separation and cancellation shape that the local executor now follows.

## Design implications for DCC SkyDive

These are recommendations for the [session design](architecture.md). Runtime behavior in Skydive remains unverified.

- Show the selected target, microphone state and screen-sharing state separately. Require explicit permission for control. A voice prompt alone cannot establish capture scope or consent.
- Keep Stop reachable in compact and expanded views. Distinguish stopping playback, blocking further input and receiving task cancellation confirmation. The declarations leave Esc handling, voice interruption and in-flight work unresolved.
- Show connection progress separately from audio readiness. Keep a blocked or unconfirmed result visible with its reason and a safe next step. Reconnect timing, retry behavior and end-to-end latency require runtime evidence.
