# dcc-skydive HUD (`hud/`)

Original Windows voice-first adaptive island and scoped visual guidance shell built on `dcc-skydive::SessionGate`.

## Scope

- Compact luminous island with an amplitude-driven orb: deformation follows measured local PCM16 microphone RMS while the user speaks and measured output RMS while the assistant speaks. Quiet, thinking, disconnected and stopped states never synthesize motion.
- CueMesh Live Call control plane (`docs/live-calls.md`, `docs/buddy-voice.md`): real WebRTC SDP offer/answer with the `oai-events` channel, `/api/v1/live/dcc-sessions` for target-bound calls with fail-closed target verification, sequenced SSE replay via `after`, final-only utterances, and separate `POST .../interrupt` vs `DELETE ...` hangup.
- Voice mode hides the persistent composer and shows icon-only controls (start call, mute, hangup, stop, expand). Expanding reveals the same session's chronological transcript, timing receipts, task trace and small official Agent Buddy companion; collapsing never creates a new session.
- Mute, hangup and task Stop are distinct semantics: mute keeps the call and capture device active with zero input amplitude; hangup releases capture/playback and returns to streaming text; Stop interrupts local playback and requests backend cancellation with a separate receipt.
- Click-through target-scope overlay distinguishes dashed planned hints, semantic highlights and observed input trails, clearing live overlays on Stop, Pause, Clear, target change or invalidation while retaining verified receipts.

## Run

```powershell
# Local CueMesh service owns provider credentials; HUD accepts only a loopback origin.
cargo run --manifest-path hud/Cargo.toml -- --with-demo-target --live-origin http://127.0.0.1:7474

# Controlled local reproduction without opening a real microphone or speaker:
cargo run --manifest-path hud/Cargo.toml -- --with-demo-target --test-audio --live-origin http://127.0.0.1:7474 --telemetry telemetry.jsonl
```

Raw microphone capture/playback stays local except for the negotiated WebRTC media path; credentials are never copied into the WebView, SDP, or telemetry.

## Verification

```powershell
cargo fmt --all -- --check
cargo test --locked
cargo test --manifest-path hud/Cargo.toml --offline --locked
cargo clippy --manifest-path hud/Cargo.toml --offline --locked --all-targets -- -D warnings
```
