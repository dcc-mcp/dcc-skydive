# DCC Buddy Voice

The Windows client uses Rust, Tao and WebView2. DCC-CUA owns exact-window UI actions. DCC MCP handles Blender data and a separate document helper handles PowerPoint text. CueMesh owns model execution, conversation identity and realtime negotiation.

See [build and acceptance](../docs/release.md) and the [usage guide](../README.md).

## Experimental clarification

The standalone HUD can optionally ask Jev whether two open applications both fit a short category request. This adds a direct external API request that can incur TypeSafe charges. CueMesh still owns planning and execution. The only early result is a local question asking which window to use.

The option is off by default. To opt in for a standalone process, set `DCC_BUDDY_JEV_CLARIFY=1`, supply `JEV_API_KEY` through the environment and set `JEV_ENDPOINT` to exactly `https://api.typesafe.ai/v1/systemone`. Unset the opt-in flag to disable it. The request uses `jev-1.16.0`, a fixed category and two canonical application identifiers from the built-in list. The provider can learn which applications are open. No titles, window handles, images, audio or verbatim transcript are sent to Jev.

Local-only mode, shared sessions, bound targets and ordinary commands remain outside this path. The 350 ms trial budget includes a window refresh. A failed or uncertain result falls through to the existing classifier. This budget is experimental and carries no latency guarantee.
