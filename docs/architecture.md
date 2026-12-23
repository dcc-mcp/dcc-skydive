# DCC Buddy Voice

The Rust client runs independently or accepts a private Desktop handoff. 小模, the local launcher, has three resting actions. A new conversation opens the text panel, voice enables the local input, and the bell opens recent messages. Model, approval, interruption and target state belong to the Rust process. The WebView sends commands and renders receipts. It never receives service credentials.

## Voice and decisions

1. The local decoder keeps X-ASR weights warm without opening the microphone. Only an explicit microphone action starts capture. Push-to-talk flushes buffered input on release. Muting discards partial input. `--voice-files` disables the microphone entirely.
2. Unambiguous commands use local structured operations. Named form edits preserve the literal value and the desired checkbox state. Unknown requests remain local until the user approves a single text handoff. The consent record holds the original text, source, model, window generation and a 90-second expiry. The WebView cannot substitute another string in the approval. `DCC_BUDDY_LOCAL_ONLY=1` also blocks the CueMesh client and the call path.
3. A model request uses the existing conversation and a read-only proposal. Runtime discovery is checked before session creation. Session, account and run identities are checked on receipts. The planner cannot grant its own approval or supply a native handle. A reply is distinct from a verified result.
4. WebRTC is a separate explicit action. CueMesh negotiates the Codex subscription provider, and the Rust peer owns ICE, Opus, media devices and the data channel. The Codex transcript pump owns the final handoff. The UI follows sequenced SSE events. Microphone levels follow accepted input, and response levels come from the post-mute speaker callback. Text or an enqueued frame cannot start a speaking animation.

## Target and action ownership

DCC-CUA discovers candidate windows from a named application, foreground metadata and registered GUI instances. Ambiguity requires clarification. A launch with `--target PID WINDOW_ID` passes both constraints to discovery and verifies the pair again at binding. Other windows cannot receive the request. Opening or switching apps is disabled while restricted. A user can also pin the current target in settings.

The client starts one DCC-CUA task per exact-window lease. A proposal reads the supported controls or bounded document state. A confirmation rechecks the current observation, authorization and target identity. Each step consumes one observation. Each subsequent step requires a fresh one. An idempotent request skips an already satisfied field. A failed or missing readback stops the batch. Raw key delivery does not prove the requested effect.

PowerPoint uses a narrowly scoped document helper for selection, slide and title fonts. Blender mesh creation requires a registered instance. Geometry counts, coordinates and topology are checked against independent scene data. This preview does not include whole-deck restyling, arbitrary document illustration or an autonomous Blender event watcher. Future proactive advice needs an opt-in instance event stream, per-session rate and cost limits, separate permission to speak and a fresh approval and readback for edits.

## Interruption

A leading cancellation phrase can revoke scheduling while speech is still partial. The only early operation is cancellation. The client closes the local session gate, clears stale approvals and advances the event generations before accepting a replacement. The backend cancellation request follows independently. Actions already in flight may have committed, so the client marks their result uncertain. A replacement is parsed only from a final utterance and requires fresh approval. Dictation beginning with “输入” preserves the literal text. Stopping playback, muting input, muting output, pausing execution and hanging up are independent operations. A new conversation explicitly resets the conversation history.

## Verification

Report speech recognition, model availability, media negotiation, connection, final speech handoff, planning, approval, dispatch and verified effects separately. Keep cold and warm samples distinct. The optional fixture timing CSV stores only relative times and stage names. Review the native client and target in separate continuous StageCut window recordings. Synthetic speech is identified in every acceptance report.
