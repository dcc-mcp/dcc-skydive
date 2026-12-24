# DCC Buddy Voice

The Rust client runs independently or accepts a private Desktop handoff. 小模 has three resting actions. A new conversation opens the text panel, voice starts the selected audio route and the bell opens recent messages. Model, approval, interruption and target state belong to the Rust process. The WebView sends commands and renders receipts. It never receives service credentials.

Only a genuinely new, unlocked Codex profile defaults to direct Computer Use during an explicitly started call. Local speech, typing, shared sessions and saved choices keep their own permissions. A new standalone Codex planner can use a private CueMesh Team manifest with scheduling tools disabled. The catalog connection stays separate from this single call conversation. An existing Desktop or externally selected session keeps its original service and agent.

## Voice and decisions

1. The local decoder keeps X-ASR weights warm without opening the microphone. Only an explicit microphone action starts capture. Push-to-talk flushes buffered input on release. Muting discards partial input. `--voice-files` disables the microphone entirely.
2. Unambiguous commands use local structured operations. Named form edits preserve the literal value and the desired checkbox state. Unknown requests remain local until the user approves a single text handoff. The consent record holds the original text, source, model, window generation and a 90-second expiry. The WebView cannot substitute another string in the approval. `DCC_BUDDY_LOCAL_ONLY=1` also blocks the CueMesh client and the call path.
3. A model request uses the existing conversation and a read-only proposal. Runtime discovery is checked before session creation. Session, account and run identities are checked on receipts. The planner cannot grant its own approval or supply a native handle. A reply is distinct from a verified result.
4. WebRTC is an explicit action. CueMesh negotiates the Codex subscription provider. The default engine reuses Desktop's peer implementation with Rust-owned input and Web Audio playback. The optional Rust peer owns ICE, Opus, device output and the data channel. The Codex transcript pump owns the final handoff. The client follows sequenced SSE events. Input levels follow accepted PCM. Output levels come from a post-gain analyser or the Rust speaker callback. Text or an enqueued frame cannot start a speaking animation.
5. Helium original-audio mode can prepare an ACP process during an explicitly started utterance. A single completed WAV and, when authorized and already bound, the first window image share a model turn. The next decision stays in that conversation. A live Codex call instead delegates a completed transcript through CueMesh.

## Target and action ownership

When Computer Use is enabled and a single target has already been authorized, voice startup can warm its DCC-CUA capture session locally. The capture task never activates the target or performs input during this phase. It waits at most one minute for a matching request. The local client obtains its first model image only once the goal is admitted. An unbound voice session does no speculative desktop capture.

For an unambiguous single-field transcript on Windows, the client can switch from the pixel task to a narrower field task during the model turn. A local hint selects a read only. The result stays in memory for at most 20 seconds. The same live run must supply a matching, complete edit with read-only agent permissions. The client checks the exact target, original field identity and prior value against a fresh observation at dispatch. The old control token is never reused. A second observation verifies the effect. Interruption releases pending work, and a changed value prevents the edit.

Playback and task cancellation are separate. Stopping playback silences the local sink. Stopping work also asks CueMesh to interrupt the task. Only a still-active audio response may be cancelled on the media connection. The Desktop peer correlates the cancellation event so a concurrent response completion cannot turn an idle cancellation into a hangup.

When a live call has Computer Use enabled, a bounded local decoder can show provisional text in the open chat. It reads the existing audio frames. It cannot open an input device, send a transcript, start a model task or authorize a mutation. A leading stop phrase can only revoke an active task. A generation change discards stale captions on mute, interruption, remote finalization and teardown. The remote transcript remains the input for planning. A second read-only task created by the server for a stop phrase can be cancelled only after checking the call, agent, session, utterance, source, permission and exact run identity.

The planner handshake listens to a dedicated cancellation channel. Muting the microphone or stopping playback during setup leaves negotiation running. A transport error immediately requests cancellation of the planner. A rejected planning contract closes any call returned for the same session and agent.

In [Computer Use mode](computer-use.md), a visual turn owns one window. DCC-CUA reads the actual pixels. The agent proposes a bounded input and checks the next frame. A named edit may use a separate, more restricted DCC-CUA task on that same window to verify the field identity, prior value and resulting value. The agent never supplies native control tokens. The older local command and document routes remain available when this mode is off.

DCC-CUA discovers candidate windows from a named application, foreground metadata and registered GUI instances. Ambiguity requires clarification. A launch with `--target PID WINDOW_ID` passes both constraints to discovery and verifies the pair again at binding. Other windows cannot receive the request. Opening or switching apps is disabled while restricted. A user can also pin the current target in settings.

The client starts one DCC-CUA task per exact-window lease. A proposal reads the supported controls or bounded document state. A confirmation rechecks the current observation, authorization and target identity. Each step consumes one observation. Each subsequent step requires a fresh one. An idempotent request skips an already satisfied field. A failed or missing readback stops the batch. Raw key delivery does not prove the requested effect.

PowerPoint uses a narrowly scoped document helper for selection, slide and title fonts. Blender mesh creation requires a registered instance. Geometry counts, coordinates and topology are checked against independent scene data. This preview does not include whole-deck restyling, arbitrary document illustration or an autonomous Blender event watcher. Future proactive advice needs an opt-in instance event stream, per-session rate and cost limits, separate permission to speak and a fresh approval and readback for edits.

## Interruption

A leading cancellation phrase can revoke scheduling while speech is still partial. The only early operation is cancellation. The client closes the local session gate, clears stale approvals and advances the event generations before accepting a replacement. The backend cancellation request follows independently. Actions already in flight may have committed, so the client marks their result uncertain. A replacement is parsed only from a final utterance and requires fresh approval. Dictation beginning with “输入” preserves the literal text. Stopping playback, muting input, muting output, pausing execution and hanging up are independent operations. A new conversation explicitly resets the conversation history.

## Verification

Report speech recognition, model availability, media negotiation, connection, final speech handoff, planning, approval, dispatch and verified effects separately. Keep cold and warm samples distinct. The optional fixture timing CSV stores only relative times and stage names. Review the native client and target in separate continuous StageCut window recordings. Synthetic speech is identified in every acceptance report.
