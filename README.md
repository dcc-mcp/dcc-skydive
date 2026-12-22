# DCC Skydive

A standalone, voice-first creative desktop assistant. Work with a selected DCC application through live guidance, screen annotations and interruptible, verified actions.

**Status:** text-only interim milestone. A standalone Rust client connects to a CueMesh v1 service through its documented HTTP API; live voice, capture and DCC execution are not enabled yet.

## Standalone bootstrap

Requirements: a CueMesh `0.14.x` (or compatible `0.x`) local service and an explicit owner token. Desktop is not required.

```sh
cargo build --release --locked
dcc-skydive --url http://127.0.0.1:7474 --token "$CUEMESH_TOKEN" status
dcc-skydive --url http://127.0.0.1:7474 --token "$CUEMESH_TOKEN" connect
dcc-skydive --url http://127.0.0.1:7474 --token "$CUEMESH_TOKEN" --session "$SESSION_ID" prompt --text "hello"
dcc-skydive --url http://127.0.0.1:7474 --token "$CUEMESH_TOKEN" --session "$SESSION_ID" history
dcc-skydive --url http://127.0.0.1:7474 --token "$CUEMESH_TOKEN" cancel --run-id "$RUN_ID"
```

`status` is read-only and reports client version, CueMesh version/health, readiness and capability gaps. `connect` verifies product identity, exact compatible version, API version and the authenticated account/workspace. `session` runs an interactive text loop; `/stop` or `/quit` hangs up while preserving the conversation in CueMesh. `--session <id>` reopens the same conversation. `--token` / `CUEMESH_TOKEN` is required; credentials from other products are never read or copied.

No microphone, screen capture, automatic upload or native input injection occurs at startup. Voice WebRTC, DCC-CUA/DCC MCP action lanes and an installer are separate later milestones.

## Architecture

- CueMesh is the session, agent runtime, model configuration, approval and durable task backend. The standalone client consumes its documented interfaces; running DCC MCP Desktop is not a requirement.
- DCC-CUA owns window-scoped observation and UI action authorization. DCC MCP owns typed application operations such as scene editing and verification.
- Agent Buddy and GuideKit provide reusable visual feedback and step guidance where supported. The client coordinates presentation, not native input injection.

Start in guidance mode. Switch to control only after a host-owned grant for the exact selected target. Stop, user takeover and voice interruption are first-class events. Stopping audio playback and cancelling an outstanding task are separate operations. No screen or microphone capture at startup; no background upload by default.

See [architecture and first milestone](docs/architecture.md).

## Development

```sh
vx just check
```

Windows and macOS are target platforms; the pure Rust checks also run on Linux. No standalone installer or live voice capability is released yet.

MIT licensed.
