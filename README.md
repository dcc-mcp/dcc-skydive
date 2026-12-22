# DCC Skydive

A standalone, voice-first creative desktop assistant. Work with a selected DCC application through live guidance, screen annotations and interruptible, verified actions.

**Status:** early development. The first core is an offline state contract, not a working voice assistant or a computer-control implementation.

## Architecture

- CueMesh is the session, agent runtime, model configuration, approval and durable task backend. The standalone client consumes its SDK and documented interfaces; running DCC MCP Desktop is not a requirement.
- DCC-CUA owns window-scoped observation and UI action authorization. DCC MCP owns typed application operations such as scene editing and verification.
- Agent Buddy and GuideKit provide reusable visual feedback and step guidance where supported. The client coordinates presentation, not native input injection.

Start in guidance mode. Switch to control only after a host-owned grant for the exact selected target. Stop, user takeover and voice interruption are first-class events. Stopping audio playback and cancelling an outstanding task are separate operations. No screen or microphone capture at startup; no background upload by default.

See [architecture and first milestone](docs/architecture.md).

## Development

```sh
cargo test --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
```

Windows and macOS are target platforms; the initial pure Rust tests also run on Linux. No standalone installer or live capability is released yet.

MIT licensed.
