# DCC SkyDive Voice build and acceptance

## Build

### Linux x64

The Linux preview targets Ubuntu 24.04, GTK 3, WebKitGTK 4.1 and ALSA. The workflow builds the client, CueMesh and DCC-CUA from pinned sources, checks the X11 capability manifest and tests the extracted archive without opening a microphone. Use the same source checkouts as Windows below, then run `bash scripts/linux.sh fetch` and `bash scripts/linux.sh build` on Linux. The fetch step uses an authenticated local GitHub CLI. The exact-window input backend requires local, uncomposited X11. It refuses Wayland, XWayland and unverified targets. The GTK surface building on Wayland does not imply that desktop input is supported there.

### Windows x64

Windows uses a fixed upgrade family and compares the three MSI version fields. Bump the package version for a changed Windows release, including a revised preview. The smoke test opens the MSI read-only and verifies the upgrade table, package labels and CLI version before accepting the artifacts. It does not install over the user's working environment.

Windows x64, stable Rust MSVC, Visual Studio C++ Build Tools, CMake, Node 22 or 24, npm, Git and PowerShell 7 are required. Run from the checkout with vx. CI builds the pinned Windows keyboard implementation and embeds the digest of that executable.

### Local test harness

Use scripts/voice-harness.ps1 for repeatable local checks. The default offline mode runs Rust formatting, core and HUD tests, Clippy, Web tests, Python latency checks and Python lint. package adds packaged executable smoke checks. all runs both. A measured voice evidence JSONL file can be added with -TraceManifest and -MediaDirectory. The script writes a JSON report with the commit, each step's exit code, duration and bounded output tail.

For local hands-on testing, use scripts/portable.ps1 after the release binaries are built. It creates a DCC SkyDive portable ZIP with a double-click entry named `DCC SkyDive Portable.cmd`. Keep the ZIP contents together. The package uses the DCC SkyDive executable names throughout.

The harness follows a layered test policy. Fast deterministic tests run on every change. Package and exact-window tests run separately. Real service calls remain an explicit acceptance lane with synthetic speech, fixed model options, a fresh disposable window, continuous StageCut recordings and independent readback. A failed setup or missing binding is recorded as a failed scenario and is excluded from latency statistics.

```powershell
$env:CMAKE_POLICY_VERSION_MINIMUM = '3.5'
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
./scripts/dependencies.ps1
# The script also pins SHERPA_ONNX_LIB_DIR to the extracted import libraries.
$env:SHERPA_ONNX_ARCHIVE_DIR = (Resolve-Path .work/vendor).Path
./scripts/verify-artwork.ps1
git clone --no-checkout https://github.com/dcc-mcp/cuemesh.git .work/cuemesh-source
git -C .work/cuemesh-source checkout --detach fd3a3ee3121f7aba6e696f540ba7f0beeccfeeaf
./scripts/build-cuemesh.ps1
git clone --no-checkout https://github.com/dcc-mcp/dcc-cua.git .work/cua-source
git -C .work/cua-source checkout --detach 00e77920c9673b92c2eab593cbc46f0ae82f8e13
vx cargo build --manifest-path .work/cua-source/Cargo.toml --release --locked --bin dcc-cua
vx cargo build --manifest-path .work/cua-source/Cargo.toml --release --locked -p dcc-cua-uia -p dcc-cua-sdk
$cua = (Resolve-Path target/release/dcc-cua.exe).Path
./scripts/use-cua.ps1 -Directory target/release
vx npm@24.15.0 ci --prefix hud/web
vx npm@24.15.0 run build --prefix hud/web
vx cargo test --locked
vx cargo build --locked --release
vx cargo build --manifest-path hud/Cargo.toml --locked --release
./scripts/build-office.ps1 target/release
./scripts/voice-fixtures.ps1 .work/voice
$env:DCC_SKYDIVE_TEST_MODEL = (Get-ChildItem .work/vendor/*x-asr* -Directory).FullName
$env:DCC_SKYDIVE_TEST_VOICE = (Resolve-Path .work/voice).Path
./scripts/test-client.ps1
./scripts/package.ps1 -Bin target/release -Cua $cua
./scripts/smoke.ps1
```

Run the extracted client. The build tree alone lacks the packaged model and helper files. Each self-test accepts one PCM WAV and an expected command. It runs the production decoder without sending input and exits nonzero on mismatch. For interactive acceptance use `--target PID HWND --voice-files` with disposable windows and synthetic WAV paths. The file mode disables microphone access. To authorize the next direct edit use **授权下一条**. An audio file cannot approve itself. Test calls and ordinary file playback have separate controls. Only distribute the reviewed exact-window recordings and anonymous timestamps.

CI builds the Windows DCC-CUA CLI, UIA worker and SDK from [00e77920](https://github.com/dcc-mcp/dcc-cua/commit/00e77920c9673b92c2eab593cbc46f0ae82f8e13). The client embeds all three SHA-256 digests. This integration contains the extended input and overlay fixes and still reports 1.35.0. CI checks the overlay test names and the smoke test compares the keyboard catalog to the native executable. Pull requests produce downloadable artifacts. A release candidate tag publishes the Windows artifacts only after the core, Windows and package tests pass. Each native Mac job appends its own matching ZIP and checksum after verification. A stable version requires all three platforms before publication.

For real-time paced tests, set `DCC_SKYDIVE_TIMING_PATH` to a new CSV path before launching with `--voice-files`. Only stage names and monotonic millisecond timestamps are recorded. The last voiced frame uses an RMS threshold of 0.005 on 20 ms blocks. Frame notifications use two WebView render callbacks. Dispatch time is the client request boundary. Record human review time separately from execution. For a meter check, provide one 48 kHz mono WAV and press **试听本地样本**. The input pass reads the waveform locally. The playback pass uses the device output callback. Neither creates a command or captures the microphone.

For a live call, use one 48 kHz mono PCM WAV under 16 seconds. In the open chat, compare `rtc_caption_rendered` (local draft) with `live_transcript_rendered` (remote final). Compare `live_run_verified` to `dispatch_requested` and `readback_verified` separately. Check both the final field and its edit counter in a separate target observation. For interruption trials, add a second spoken stop after a pause. Check `local_fence_closed` after speech, zero new dispatches, and the actual terminal state of each task. The user can hang up independently. The reference [Windows measurements](skydive-latency.zh-CN.md) identify synthetic inputs and measurement boundaries.

Run `bash scripts/macos.sh` on the intended native Mac. It accepts Apple Silicon and x86_64 and checks out the pinned CueMesh source if it is absent. It builds an ad hoc signed application with the pinned native runtime. Microphone, Accessibility and Screen Recording permissions are independent. CI verifies compilation, two local media peers, the bundled recognizer and binary checksums. Interactive macOS verification remains separate.

## Evidence boundaries

Mac builds verify the downloaded driver archive, sign any unsigned nested helper, then pin its post-signature digest in the client. The final bundle is verified recursively and includes a component receipt at `Contents/Resources/notices/native-components.sha256`. Missing hashes or changed files fail the bundle check.

### Cross-platform verification

The offline package check runs the bundled, digest-verified `dcc-cua manifest` and validates the OS, architecture, version, exact PID and window selectors, input action set on Unix and guarded key sequence contract. A whole-desktop fallback fails this check. This runs in the packaged Windows speech test and in `--check-bundle` on both Mac architectures and Linux. No microphone, session login or window control is involved.

The Mac pixel backend in the pinned [driver](https://github.com/dcc-mcp/dcc-cua/blob/v1.35.0/crates/dcc-cua-core/src/runtime/session/observation.rs#L682-L693) rejects live capture on this route. The client keeps its exact lease and obtains fresh snapshots. X11 can prefetch. Both require an already foreground window and reject unsupported gestures. A Mac test should also verify Retina coordinates, Command shortcuts, and refusal after a Space or focus change. On Linux separately test local X11, an obscured target and an unsupported Wayland session. For each desktop collect a continuous StageCut capture per authorized window and verify the resulting application state independently.

- The [X-ASR model](https://huggingface.co/GilgameshWind/X-ASR-zh-en) and [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) run locally. Only final utterances become commands. SAPI generates local test recordings. Real microphone quality requires separate measurement.
- [webrtc-rs](https://github.com/webrtc-rs/webrtc) transports 48 kHz mono Opus in 20 ms frames. Measure loopback separately from negotiation, recognition, scheduling, dispatch and readback.
- DCC-CUA validates each window, task and observation. Record native assistant and target separately using StageCut exact-window recordings. Review timing and content before sharing. Never capture unrelated user data.
- Local tests on 2026-12-23 used the DCC-MCP Core production reuse guide, local catalog and marketplace query `blender mesh`. The Kenney platformer template targets a game. Blender Extra Mesh Objects 0.4.1 is a GPL extension and unnecessary for this probe. The Blender data geometry skill supports a bounded native mesh and independent position and topology digests. The mug fixture uses original geometry. Its handle intersects the body as a separate connected component. Fabrication readiness was outside the test.
- The PowerPoint test uses a disposable title slide. The helper matches the document root, process, slide, scope and text fingerprint. No macros or arbitrary scripts are accepted. Changes stay unsaved. Check mixed fonts, protected views, slide changes and missing fonts independently.
- Installation is per-user. Uninstall removes product files and the shortcut while preserving session data. Interrupted or unconfirmed edits require reconciliation before repeating.
