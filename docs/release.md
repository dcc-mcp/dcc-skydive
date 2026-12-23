# DCC Buddy Voice build and acceptance

## Build

Windows x64, stable Rust MSVC, Visual Studio C++ Build Tools, CMake, Node 22 or 24, npm, Git and PowerShell 7 are required. Run from the checkout with vx. CI builds the pinned Windows keyboard implementation and embeds the digest of that executable.

```powershell
$env:CMAKE_POLICY_VERSION_MINIMUM = '3.5'
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
./scripts/dependencies.ps1
$env:SHERPA_ONNX_ARCHIVE_DIR = (Resolve-Path .work/vendor).Path
./scripts/verify-artwork.ps1
git clone --no-checkout https://github.com/dcc-mcp/dcc-cua.git .work/cua-source
git -C .work/cua-source checkout --detach 71de33fb39ddbdbc5ace3de3f8d5c69b798e3788
vx cargo build --manifest-path .work/cua-source/Cargo.toml --release --locked --bin dcc-cua
$cua = (Resolve-Path target/release/dcc-cua.exe).Path
$env:DCC_BUDDY_CUA_SHA256 = (Get-FileHash $cua).Hash.ToLowerInvariant()
vx npm@24.15.0 ci --prefix hud/web
vx npm@24.15.0 run build --prefix hud/web
vx cargo test --locked
vx cargo build --locked --release
vx cargo build --manifest-path hud/Cargo.toml --locked --release
./scripts/build-office.ps1 target/release
./scripts/voice-fixtures.ps1 .work/voice
$env:BUDDY_TEST_MODEL = (Get-ChildItem .work/vendor/*x-asr* -Directory).FullName
$env:BUDDY_TEST_VOICE = (Resolve-Path .work/voice).Path
Copy-Item target/release/*.dll -Destination (Resolve-Path target/release/deps).Path -Force
vx cargo test --release --manifest-path hud/Cargo.toml --locked -- --include-ignored --skip configured_service_media --nocapture
./scripts/package.ps1 -Bin target/release -Cua $cua
./scripts/smoke.ps1
```

Run the extracted client. The build tree alone lacks the packaged model and helper files. Each self-test accepts one PCM WAV and an expected command. It runs the production decoder without sending input and exits nonzero on mismatch. For interactive acceptance use `--voice-files` with one or more test WAV paths. The extra buttons load real speech samples. Recordings cannot approve their own actions.

CI builds the DCC-CUA CLI from [71de33fb](https://github.com/dcc-mcp/dcc-cua/commit/71de33fb39ddbdbc5ace3de3f8d5c69b798e3788) and uses the published 1.35.0 UIA worker and SDK. The smoke test compares the keyboard catalog to the native executable. Pull requests produce downloadable artifacts. Version tags trigger release after validation. A prerelease suffix marks a GitHub prerelease.

The Apple Silicon preview uses `bash scripts/macos.sh` on an arm64 Mac. It builds an ad hoc signed application with the pinned native runtime. Microphone, Accessibility and Screen Recording permissions are independent. CI verifies compilation, two local media peers, the bundled recognizer and binary checksums. Interactive macOS verification remains separate.

## Evidence boundaries

- The [X-ASR model](https://huggingface.co/GilgameshWind/X-ASR-zh-en) and [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) run locally. Only final utterances become commands. SAPI generates local test recordings. Real microphone quality requires separate measurement.
- [webrtc-rs](https://github.com/webrtc-rs/webrtc) transports 48 kHz mono Opus in 20 ms frames. Measure loopback separately from negotiation, recognition, scheduling, dispatch and readback.
- DCC-CUA validates each window, task and observation. Record native assistant and target separately using StageCut exact-window recordings. Review timing and content before sharing. Never capture unrelated user data.
- Local tests on 2026-12-23 used the DCC-MCP Core production reuse guide, local catalog and marketplace query `blender mesh`. The Kenney platformer template targets a game. Blender Extra Mesh Objects 0.4.1 is a GPL extension and unnecessary for this probe. The Blender data geometry skill supports a bounded native mesh and independent position and topology digests. The mug fixture uses original geometry. Its handle intersects the body as a separate connected component. Fabrication readiness was outside the test.
- The PowerPoint test uses a disposable title slide. The helper matches the document root, process, slide, scope and text fingerprint. No macros or arbitrary scripts are accepted. Changes stay unsaved. Check mixed fonts, protected views, slide changes and missing fonts independently.
- Installation is per-user. Uninstall removes product files and the shortcut while preserving session data. Interrupted or unconfirmed edits require reconciliation before repeating.
