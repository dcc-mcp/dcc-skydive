# dcc-skydive HUD Shell (`hud/`)

Standalone Windows compact floating HUD, scoped visual guidance overlay, and disposable sandbox viewport built on `dcc-skydive::SessionGate`.

## Scope

- Reuses `dcc-skydive::SessionGate` without modifying the root crate or duplicating SDK/backend bootstrap.
- Original compact dark translucent floating command strip with restrained cyan/ice-blue accents, a single luminous state orb, accessible icon-only vector controls (`aria-label`, tooltip, focus/pressed states), typed prompt input, explicit target selection, persistent **Stop**, and reduced-motion support. Empty task trace panels and redundant status rows are hidden until real activity; an optional details drawer expands on demand.
- Microphone is disabled by default: without an authorized live capture path (CueMesh SDK #6 is text-only), the control cannot enter `Listening`, `audio_level` stays `0.0`, and no waveform or latency is synthesized.
- Activity-driven task step strip showing the current step, target, real route (`local`, `mcp`, `cua`, `agent`) and verified receipt, plus a small official Agent Buddy companion anchored beside the viewport and driven by the same session events. Trace and avatar can be hidden without losing the conversation.
- Click-through, non-activating Win32 target-scope overlay (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`) distinguishing dashed planned hints, solid observed input trails, and semantic target highlights. Live overlays clear on Stop, Pause, Clear, target change or target invalidation while verified receipts remain.
- Built-in disposable sandbox viewport (`--with-demo-target`) for safe verification without touching unrelated windows. Only the current process's disposable target is auto-selected.
- Truthful capability status: CueMesh SDK backend and live microphone capture are explicitly reported as `not_connected` / `unavailable`; no fake audio waveforms or simulated SDK replies are generated.

## Run

```powershell
# Launch the floating HUD alongside the disposable sandbox viewport target
cargo run --manifest-path hud/Cargo.toml -- --with-demo-target

# Optionally append real local interaction & feedback timing events as JSONL
cargo run --manifest-path hud/Cargo.toml -- --with-demo-target --telemetry telemetry.jsonl
```

## Verification

```powershell
cargo fmt --all -- --check
cargo test --locked
cargo test --manifest-path hud/Cargo.toml --offline --locked
cargo clippy --manifest-path hud/Cargo.toml --offline --locked --all-targets -- -D warnings
```
