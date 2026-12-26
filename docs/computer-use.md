# Computer Use in DCC SkyDive

## How a request runs

1. A local transcript, an acknowledged live utterance or a completed audio clip supplies the goal. With Computer Use enabled the complete instruction takes precedence over local command shortcuts.
2. The agent proposes an app name. The client resolves a window locally and checks any host binding. A launch uses the installed app catalog, accepts no model-supplied path or flags and waits for a stable window in the returned process. A launch alone cannot satisfy the remaining goal.
3. DCC-CUA supplies a task for one PID and native window handle. The planner sees only the target image, the current goal and prior inputs. A model may propose one bounded action, request more information, wait for loading or report visible evidence. A changed layout or an added requirement invalidates the proposal.
4. The client checks policy, obtains a fresh observation and submits the input through the same DCC-CUA task. Keyboard and pointer input require foreground delivery. A missing receipt stops the loop. The next step uses the updated frame. Stopping the task invalidates pending steps and retains the conversation.
5. A final visual assessment checks a new observation and reports what the model could see. This cannot prove file persistence, numerical accuracy or invisible scene state. Use independent application readback when correctness matters.

Explicitly scoped windows can combine an original audio clip and the initial image in a single Helium turn. The normal live path correlates CueMesh call, agent, session, utterance and completed run before dispatch. Live decision runs in Computer Use have read-only permission. Only the local DCC-CUA client dispatches physical input.

## Design references

* [OpenSky's realtime adapter](https://github.com/saadkamal/opensky/blob/74d5ffc89b2e226566711c428eb3aff845706757/app/realtime.js#L1-L15) uses normalized coordinates and a new observation after each operation. The DCC SkyDive driver maps the model's 0–999 coordinates to native image pixels using the exact window dimensions.
* [Freefall's live agent](https://github.com/walidboulanouar/freefall/blob/29eb69b4c4c58cfafed943e89b47bdf88d31c2ad/src/freefall/live/agent.py#L1-L13) separates conversation from its [longer planning loop](https://github.com/walidboulanouar/freefall/blob/29eb69b4c4c58cfafed943e89b47bdf88d31c2ad/src/freefall/brain/loop.py#L2044). DCC SkyDive keeps the voice provider independent from the decision model and checks cancellation before each physical dispatch.
* [OpenAI's computer use guide](https://developers.openai.com/api/docs/guides/tools-computer-use/) explains the observation and action cycle. [Gemini Helium](https://ai.google.dev/gemini-api/docs/models/gemini-helium) accepts audio and image inputs and returns text. The client uses the audio capability of the installed [Antigravity ACP runtime](https://antigravity.google/docs/ide/extensions/acp/) for the separate utterance mode.

## Preview evidence and limits

The experimental Windows `--exchange "Source App" "Destination App" NEW_FILE` mode limits one transfer to two fresh instances and one new geometry file. It accepts a verified live request naming the applications in order. A pinned target or Desktop context cannot expand into this mode. Each owned file dialog gets a new lease. Existing files, other processes, unexpected windows and unverified results stop the turn. Test recordings also require a separate one-use grant. The model can propose GUI input and the host supplies a file path only to the authorized file dialog. A menu or custom field may still prevent progress.

A Windows test with an active NVIDIA overlay demonstrated physical mouse and keyboard input to a disposable counter, refusal of an interactive cover, and creation and undo through the Maya shelf. A separate ten-object Maya to Blender transfer needed supervised intervention after the first automated click was blocked. All ten locations were checked through Blender's UI. This does not establish autonomous completion or human-speed operation.

On Windows a synthetic Mandarin request for three spheres in an already open, disposable Maya scene produced 13 acknowledged keyboard and mouse operations. An independent exact-window observation showed three separate spheres and three entries in the Outliner. The client used no Maya plugin, shell command or scene script. The initial run took about 146 seconds after speech ended, including about 119 seconds awaiting model responses. This was a functional test, with no comparison to another product's latency.

The visual path is experimental. Ambiguity, sensitive steps, occlusion, focus loss, window changes, unsupported actions or missing evidence can stop it. A stop cannot undo an input already sent. A separate window, popup or other application requires its own authorization. Do not use this preview for unattended high-impact tasks.
