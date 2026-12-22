# Architecture and first milestone

## Product

An independently installable application, focused on low-friction creative assistance instead of a general-purpose IDE. The user opens a small floating bar, selects a target, talks or types, and sees concise captions, progress, pointers and annotations. Guidance is useful without enabling input. Control is optional, explicit and bounded. The active target and Stop remain visible.

| Layer | Ownership |
| --- | --- |
| Standalone app | Small floating bar, input, target selection, guidance/control modes, approval UI, accessibility and lifecycle |
| Session coordinator (Rust core) | Turn generation, fresh observation admission, interruption, action receipts, backpressure and UI state |
| CueMesh SDK | Model/provider configuration, live-call negotiation, agent runs, approval, durable events and receipts |
| DCC-CUA / DCC MCP | Exact target observation and action; structured application operations; independently verified readback |
| Agent Buddy / GuideKit | Reusable cursor/annotation/status and fact-driven guidance, with explicit platform support |

The app should use the released SDK/runtime interfaces rather than importing a Desktop source tree or shipping a duplicate driver. The initial standalone build may start or connect to a compatible local CueMesh instance without Desktop, with explicit setup, version checks and a clear unavailable state. The user retains control of credentials and provider configuration; never copy subscription tokens or send raw credentials to a model. Reuse the central node routing when later supporting SSH and Windows Sandbox.

## Interaction loop

1. Open the floating bar by shortcut or tray action. Select a target with its verified identity, choose voice or text, and explicitly start observation.
2. Use the existing scoped CUA live stream and semantic readback; use typed DCC MCP operations where they uniquely meet the request. Only provide a fresh, relevant view or structured delta to the model. Avoid re-encoding or sending unchanged screen content unnecessarily.
3. Guide mode displays click-through annotations and explains the next step without sending input. Control mode requires the host's exact-target task grant and current evidence. A read or partial transcript does not authorize a mutation.
4. Show waiting, observing, acting, verifying and paused states. An action receipt saying input was sent does not prove success; report the independent readback separately.
5. On explicit Stop or user takeover, stop admitting new actions immediately, request cancellation through the established CueMesh/CUA APIs, release owned input and stop old audio playback. Keep the conversation and finished work. An already committed action is not automatically undone. If action outcome is uncertain, reconcile before continuing. A new direction requires fresh evidence and a current grant.
6. Hang up without discarding the task. Do not auto-run the next pending action. Reconnect to the same session when supported.

Default to a scoped target and local processing/metadata. Show what observation is sent to the selected provider and obtain permission before capture or audio. No raw microphone or screen persistence by default; explicit diagnostic exports must be bounded and sanitized. Do not claim cross-platform overlay or provider barge-in support until verified.

## Milestone 0: state contract (this branch)

Dependency-free Rust state tests model the single-owner client-side admission gate for guidance and control. This is not an authorization implementation, a native input fence, or a guarantee of cancelling a running action. The host must serialize gate use and validate its own grant, target and actual observation at dispatch. The gate only prevents stale local scheduling decisions; CueMesh and DCC-CUA own cancellation and execution.

## Milestone 1: independent usable slice

- Select compatible released or candidate CueMesh SDK/server and DCC-CUA interfaces; link exact versions and hashes. Launch an independent app with a single target selector, voice/text bar, clear Stop and status. Use the existing SDK; do not start a second conversation database.
- Implement typed Guidance mode and verified click-through overlay; first deliver Windows, with macOS parity tracked separately. Reuse existing Agent Buddy protocol only for capabilities actually present.
- Wire a bounded live call to the same target through CueMesh and allow one harmless typed DCC MCP operation or exact-window CUA action. Confirm independent readback in a disposable Blender scene.
- Test explicit Stop, provider playback interruption, user takeover, and cancelled task receipt separately. Continue the same conversation without dispatching stale actions or losing delivered work. If a provider lacks audio barge-in, make that visible instead of implying support.
- First-run flow must diagnose missing components, permissions and unsupported providers. No requirement to install Desktop, and no background capture during onboarding.

## Performance and acceptance

Compare exact pinned versions on the same Windows fixture: voice onset to first feedback, observation age, capture/encode, inference round trip, action dispatch, verified readback and Stop-to-admission-closed. Measure P50/P95 and success count; report cancellation acknowledgement separately from local admission closure. Test a normal path, a deliberate wrong target, a user interrupt during a predictable multi-step edit, a transient disconnection and a missing component. No live claim based solely on core unit tests or edited videos.

Do not set an arbitrary timeout or speed goal that weakens host authorization, exact target identity or result verification. More providers, a full interactive terminal, remote execution and automatic recovery are follow-up features after this first standalone path works.


## Two execution lanes, one authority

The standalone application is also a bidirectional agent console. Quick, unambiguous, authorized DCC operations use the typed application API or scoped UI action. Longer creative tasks (reference-guided modeling, material generation, rendering, multi-application workflows) are handed to a selected specialist through the CueMesh SDK, not implemented as a second scheduler.

The client shows the active run, execution node, target, approvals, progress and artifacts; new user input may steer an existing run only when that attempt supports it, otherwise it becomes a clearly separate next turn. A command failure is a structured receipt, not a reason to silently retry. Child agents must use the same target and permission scope. Parent and child actions must not race on the same application; CueMesh owns routing, grants and task lifecycle. Task cancellation, local action admission closure and audio interruption are separate observable outcomes.

Shared memory, session history, preferences, skills and optional model gateway are accessed through CueMesh's existing authorized account/workspace APIs. No second memory engine, no copying raw transcript history to a third-party store, and no automatic expansion of grants when a memory suggests an operation. Reconnect and handoff must preserve the exact session, attempt, target and node. The same conversation can later continue from another authorized surface.

## Interaction and speed targets

Use a compact always-accessible bar with a keyboard shortcut, target badge, voice/text switch, listening/working state, a visible Stop control, short optional spoken responses and captions. The user can ask for a pointer or follow a tiny step-by-step guide without granting control. Annotations are target-scoped and click-through, can be dismissed immediately, and must not hide controls or steal focus. Default to a small UI; expand details, delegated tasks and artifacts on demand.

Keep observation alive while authorized actions execute. Prefer the smallest relevant semantic delta or typed DCC state; request fresh visual detail for custom viewports. Reuse persistent SDK sessions and send bounded batches only with fresh verified evidence and explicit stopping conditions. Partial speech can inform read-only anticipation, not authorize an action. On takeover, close local scheduling admission and request upstream cancellation; do not pretend a native command already issued was undone.

Measure the entire user-visible path, not only capture: speech/text to first feedback, decision-to-action, action-to-verified-readback, handoff-to-first-progress, and interrupt-to-no-more-dispatch. Use objective task success, total elapsed time, number of model turns, bytes/tokens where observable, and P50/P95 under identical fixtures. Optimize the slowest measured component before adding new libraries or model dependencies.
