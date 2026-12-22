# dcc-skydive HUD Shell (`hud/`)

Standalone Windows compact floating HUD, scoped visual guidance overlay, and disposable sandbox viewport built on `dcc-skydive::SessionGate`.

## Scope

- Reuses `dcc-skydive::SessionGate` without modifying the root crate or duplicating SDK/backend bootstrap.
- Original dark translucent floating HUD with restrained cyan/ice-blue accents, luminous state orb and truthful waveform, readable state labels (`Idle`, `Listening`, `Thinking`, `Guiding`, `Working`, `Awaiting approval`, `Paused`, `Stopped`, `Warning`, `Success`), explicit target selection, typed prompt input, persistent **Stop**, `Pause`/`Resume`, `Clear`, collapsible details drawer, and reduced-motion support.
- Compact task step strip showing the current step, target, real route (`local`, `mcp`, `cua`, `agent`) and verified receipt, plus an Agent Buddy companion driven by the same session events using the project's official character state assets. Trace and avatar can be hidden without losing the conversation.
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
