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

## Design implications for DCC Buddy

These are recommendations for the [session design](architecture.md). Runtime behavior in Skydive remains unverified.

- Show the selected target, microphone state and screen-sharing state separately. Require explicit permission for control. A voice prompt alone cannot establish capture scope or consent.
- Keep Stop reachable in compact and expanded views. Distinguish stopping playback, blocking further input and receiving task cancellation confirmation. The declarations leave Esc handling, voice interruption and in-flight work unresolved.
- Show connection progress separately from audio readiness. Keep a blocked or unconfirmed result visible with its reason and a safe next step. Reconnect timing, retry behavior and end-to-end latency require runtime evidence.
