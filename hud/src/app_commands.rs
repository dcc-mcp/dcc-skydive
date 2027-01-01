//! Global hotkey dispatch and WebView UI command handler for `App`.

use super::*;

/// Normalize speech and call-control preferences when switching models or
/// runtimes via the quick picker so incompatible Codex/Helium speech routes
/// cannot linger after the agent changes. Preserves the Computer Use toggle.
pub(crate) fn normalize_quick_model_prefs(
    prefs: &mut preferences::Preferences,
    next_choice: host::Choice,
) {
    prefs.choice = next_choice;
    if prefs.speech == preferences::Speech::Helium && !helium::selected(&prefs.choice) {
        prefs.speech = preferences::Speech::Local;
    }
    if prefs.choice.agent != "codex" {
        if prefs.speech == preferences::Speech::Codex {
            prefs.speech = preferences::Speech::Local;
        }
        prefs.call_control = false;
    }
}

impl App {
    pub(crate) fn hotkey(&mut self, id: u32, pressed: bool) -> Result<()> {
        use hotkeys::Function::*;
        let Some(action) = self.shortcuts.action(id) else {
            return Ok(());
        };
        if action == PushToTalk {
            if pressed {
                if self.voice_kind == "ptt" {
                    return Ok(());
                }
                ensure!(self.voice.is_none(), "{}", tr!("app.err.hangup_before_ptt"));
                self.start(Source::Push(self.device.clone()))?;
            } else if self.voice_kind == "ptt"
                && let Some(v) = &self.voice
            {
                v.signal(Mode::Release)
            }
            return Ok(());
        }
        if !pressed {
            return Ok(());
        }
        match action {
            Stop => self.reset(),
            Hangup => self.command(Command::Hangup)?,
            Interrupt => self.command(Command::Interrupt)?,
            Approve | Cancel
                if self
                    .computer_updates
                    .as_ref()
                    .is_some_and(computer::Updates::pending_takeover) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_takeover_ui(None, action == Approve, None);
                }
            }
            Approve | Cancel
                if self
                    .computer_updates
                    .as_ref()
                    .is_some_and(computer::Updates::pending_safety) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_safety_ui(None, action == Approve);
                }
            }
            Approve | Cancel
                if self
                    .computer_updates
                    .as_ref()
                    .is_some_and(computer::Updates::pending_focus) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_focus(None, action == Approve);
                }
            }
            Approve | Cancel if self.pending => self.submit(
                &if action == Approve {
                    tr!("app.action.confirm")
                } else {
                    tr!("app.action.cancel")
                },
                false,
            )?,
            Approve | Cancel => (),
            _ => {
                if matches!(action, Chat | NewChat | Messages | Settings) {
                    self.reveal_panel();
                }
                self.show(json!({"op":"shortcut","action":action}));
            }
        }
        Ok(())
    }
    pub(crate) fn command(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Hotkeys { bindings } => {
                ensure!(
                    self.voice_kind != "ptt",
                    "{}",
                    tr!("app.err.release_ptt_key")
                );
                let result = self.shortcuts.save(bindings);
                self.show(json!({"op":"keys","hotkeys":self.shortcuts.info(),"error":result.err().map(|e|e.to_string())}));
            }
            Command::Limit => {
                ensure!(
                    !self.busy && !self.pending && !self.remote && self.planning.is_none(),
                    "{}",
                    tr!("app.err.wait_current_task")
                );
                let t = self
                    .target
                    .as_ref()
                    .context(tr!("app.err.say_app_or_task_first"))?;
                let binding = (t.pid, t.window_id);
                self.only = Some(binding);
                self.journal.retain_target(binding);
                self.clear_draft();
                self.show(json!({"op":"limited","only":self.only,"can_undo":self.journal.can_undo_for(self.only)}));
            }
            Command::NewChat => {
                ensure!(
                    !self.busy && !self.pending && !self.remote,
                    "{}",
                    tr!("app.err.stop_before_new_chat")
                );
                self.reset();
                self.guide_clear(guidekit::presentation::CancelReason::Stop);
                self.parallel_dispatched_utterance = None;
                self.journal.clear();
                self.agent.new_chat();
                if !self.limit_from_host {
                    self.only = None;
                }
                self.show(json!({"op":"new_session","only":self.only}));
            }
            Command::Device { name } => self.device = name,
            Command::Painted { stage } => match stage.as_str() {
                "starting" => timing::mark("start_rendered"),
                "partial" => timing::mark("partial_rendered"),
                "rtc_caption" => timing::mark("rtc_caption_rendered"),
                "user" => timing::mark("transcript_rendered"),
                "live_final" => timing::mark("live_transcript_rendered"),
                "visual_result" => timing::mark("visual_result_rendered"),
                "approval" => timing::mark("approval_rendered"),
                "verified" => timing::mark("verified_rendered"),
                _ => (),
            },
            Command::Ready => {
                timing::mark("ready");
                platform::ensure_topmost(&self.panel);
                let input_info = if self.files.is_empty() {
                    audio_io::input_details()
                } else {
                    Vec::new()
                };
                let inputs: Vec<String> = input_info.iter().map(|d| d.name.clone()).collect();
                diag::record(
                    "app.ready",
                    json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "build": build_info(),
                        "speech": self.prefs.speech,
                        "media": self.prefs.media,
                        "computer": self.prefs.computer,
                        "call_control": self.prefs.call_control,
                        "speaker_focus": voice::shared_speaker_focus().status_json(),
                        "choice": self.agent.choice,
                        "inputs": input_info,
                    }),
                );
                let names: Vec<_> = self
                    .files
                    .iter()
                    .filter_map(|p| p.file_name())
                    .map(|n| n.to_string_lossy())
                    .collect();
                self.show(
                    json!({"op":"ready","build":build_info(),"inputs":inputs,"files":names,"hotkeys":self.shortcuts.info(),
                    "available":recognizer::model_dir().join("tokens.txt").is_file(),
                    "choice":self.agent.choice,"prefs":self.prefs,"speakerFocus":voice::shared_speaker_focus().status_json(),"outputMuted":self.output_muted.load(std::sync::atomic::Ordering::Acquire),
                    "localOnly":self.consent.locked(),"online":!self.consent.locked(),"only":self.only,
                    "heliumInstalled":helium::installed(),"canArm":!self.files.is_empty()&&self.fixture_scoped(),
                    "exchange":computer::exchange::description(),"canUndo":self.journal.can_undo_for(self.only)}),
                );
                if !self.consent.locked() {
                    if (self.prefs.computer || self.prefs.controls_call() || self.prefs.share_text)
                        && self.initial_prompt.is_none()
                    {
                        self.agent.computer = self.prefs.computer || self.prefs.controls_call();
                        self.agent.warm_in_background();
                    }
                    if self.files.is_empty() {
                        cua::warm_apps_in_background();
                        dcc_ecosystem::warm_in_background();
                        let host = self.agent.host.clone();
                        let choice = self.agent.choice.clone();
                        let emit = self.callback(Lane::View);
                        let defer_catalog = self.prefs.computer
                            || self.prefs.controls_call()
                            || self.prefs.share_text;
                        tokio::spawn(async move {
                            // Let standalone native-voice CueMesh prewarm finish without
                            // competing against a second embedded catalog server at t = 0.
                            if defer_catalog {
                                tokio::time::sleep(Duration::from_secs(4)).await;
                            }
                            if let Ok(data) = host.catalog(&choice).await {
                                emit(data);
                            }
                        });
                        self.start_schedule_listener();
                    }
                }
                if let Some(prompt) = self.initial_prompt.take()
                    && self.only.is_some()
                    && self.prefs.direct
                    && self.prefs.computer
                    && !self.consent.locked()
                {
                    let trimmed = prompt.trim().to_owned();
                    if !trimmed.is_empty() {
                        self.show(json!({"op":"user","text":trimmed}));
                        let use_live_stream = std::env::var("DCC_BUDDY_LIVE_STREAM")
                            .ok()
                            .is_some_and(|v| {
                                matches!(
                                    v.trim().to_ascii_lowercase().as_str(),
                                    "1" | "true" | "on"
                                )
                            });
                        if use_live_stream
                            && let Some(provider) =
                                realtime_cua::RealtimeProvider::resolve_direct_video()
                            && let Some(binding) = self.only
                        {
                            let emit = self.callback(Lane::View);
                            let host = self.agent.host.clone();
                            let device = self.device.clone();
                            let output_muted = self.output_muted.clone();
                            let (tx, rx) = tokio::sync::watch::channel(Mode::Listen);
                            self.planning = Some(tx);
                            self.busy = true;
                            let rt = tokio::runtime::Handle::current();
                            std::thread::spawn(move || {
                                rt.block_on(async move {
                                    let res = async {
                                        let windows = cua::matching_windows(Some(binding)).await?;
                                        let target = windows
                                            .into_iter()
                                            .next()
                                            .context("target window closed")?;
                                        realtime_cua::run_live_video_session(
                                            voice::LiveVideoCall {
                                                provider,
                                                host,
                                                target,
                                                device,
                                                initial_prompt: Some(trimmed),
                                            },
                                            rx,
                                            &emit,
                                            output_muted,
                                        )
                                        .await
                                    }
                                    .await;
                                    match res {
                                        Ok(()) => {
                                            diag::record(
                                                "plan.completed",
                                                json!({"mode": "live_stream"}),
                                            );
                                            emit(json!({
                                                "op": "result",
                                                "message": "Live streaming session completed",
                                                "verified": true,
                                            }));
                                        }
                                        Err(err) => {
                                            let msg = format!("{err:#}");
                                            diag::record(
                                                "plan.failed",
                                                json!({"mode": "live_stream", "error": diag::preview(&msg, 240)}),
                                            );
                                            emit(json!({
                                                "op": "plan_failed",
                                                "message": msg,
                                            }));
                                        }
                                    }
                                });
                            });
                        } else {
                            let routing = decision::Routing {
                                known: None,
                                only: self.only,
                                allow_model: true,
                                from_file: false,
                                replacement: false,
                            };
                            self.plan_with_permission(decision::Goal::Text(trimmed), routing, true);
                        }
                    }
                }
                if std::mem::take(&mut self.start_listening) {
                    if inputs.is_empty() {
                        self.show(json!({"op":"shortcut","action":"chat"}));
                        self.warn(&tr!("app.warn.mic_unavailable_text_open"));
                    } else {
                        self.listen(String::new())?;
                    }
                }
            }
            Command::Catalog { agent } => {
                self.consent.require_network()?;
                let mut choice = self.agent.choice.clone();
                if choice.agent != agent {
                    choice = if agent == helium::AGENT {
                        helium::choice()
                    } else {
                        host::Choice {
                            agent,
                            ..Default::default()
                        }
                    }
                }
                let host = self.agent.host.clone();
                let emit = self.callback(Lane::View);
                tokio::spawn(async move {
                    match host.catalog(&choice).await {
                        Ok(data) => emit(data),
                        Err(err) => emit(json!({"op":"warning","message":err.to_string()})),
                    }
                });
            }
            Command::ArmFixture => {
                ensure!(
                    self.fixture_scoped()
                        && !self.files.is_empty()
                        && self.prefs.direct
                        && (!self.busy || self.computer_updates.is_some())
                        && !self.pending
                        && self.voice.is_none(),
                    "{}",
                    tr!("app.err.fixture_scope_required")
                );
                self.armed_fixture = !self.armed_fixture;
                self.show(json!({"op":"armed","value":self.armed_fixture}));
            }
            Command::Configure { mut prefs } => {
                ensure!(
                    !self.busy && self.voice.is_none() && !self.pending,
                    "{}",
                    tr!("app.err.limit_before_switch_config")
                );
                prefs.validate()?;
                if self.consent.locked() {
                    ensure!(
                        prefs.speech == preferences::Speech::Local
                            && !prefs.computer
                            && !prefs.call_control
                            && !prefs.share_text
                            && prefs.choice == self.agent.choice,
                        "{}",
                        tr!("app.err.local_only_no_remote")
                    );
                } else if prefs.choice.agent == "codex" {
                    prefs.choice.effort =
                        host::sanitize_codex_effort(&prefs.choice.model, &prefs.choice.effort);
                }
                let language_changed = prefs.language != self.prefs.language;
                let next_locale = i18n::detect(Some(&prefs.language));
                let locale_changed = next_locale != i18n::locale();
                if self.files.is_empty()
                    && !self.consent.locked()
                    && self.agent.host.desktop.is_none()
                {
                    prefs.store()?;
                }
                self.clear_draft();
                self.armed_fixture = false;
                self.agent.choose(prefs.choice.clone());
                voice::shared_speaker_focus().set_mode(prefs.speaker_focus);
                self.prefs = prefs;
                if !self.consent.locked()
                    && self.files.is_empty()
                    && (self.prefs.computer || self.prefs.controls_call() || self.prefs.share_text)
                {
                    self.agent.computer = self.prefs.computer || self.prefs.controls_call();
                    self.agent.warm_in_background();
                }
                if language_changed || locale_changed {
                    i18n::set_locale(next_locale);
                    self.guide.set_title(&tr!("common.window.guide"));
                    let _ = self.hud.load_html(&render_hud_html());
                    let _ = self.overlay.load_html(&render_overlay_html());
                } else {
                    self.show(
                        json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs,"speakerFocus":voice::shared_speaker_focus().status_json()}),
                    );
                }
            }
            Command::EnrollVoiceprint => {
                ensure!(
                    !self.busy && self.voice.is_none() && !self.pending,
                    "{}",
                    tr!("app.err.limit_before_switch_config")
                );
                let device = self.device.clone();
                let emit = self.callback(Lane::View);
                self.show(json!({
                    "op": "speaker_focus",
                    "enrolling": true,
                    "status": voice::shared_speaker_focus().status_json(),
                    "message": tr!("ui.speaker_focus.recording"),
                }));
                let rt = tokio::runtime::Handle::current();
                std::thread::spawn(move || {
                    let result = rt.block_on(async {
                        let mut cap = audio_io::Capture::open(&device)?;
                        let mut pcm = Vec::with_capacity(crate::webrtc_peer::RATE as usize * 3);
                        let target_samples = (crate::webrtc_peer::RATE as usize * 26) / 10;
                        let deadline = Instant::now() + Duration::from_secs(4);
                        while pcm.len() < target_samples && Instant::now() < deadline {
                            match tokio::time::timeout(
                                Duration::from_millis(500),
                                cap.frames.recv(),
                            )
                            .await
                            {
                                Ok(Some(frame)) => pcm.extend_from_slice(&frame),
                                _ => break,
                            }
                        }
                        let _ = cap.finish();
                        voice::shared_speaker_focus().enroll_and_save(
                            &pcm,
                            crate::webrtc_peer::RATE,
                            "owner",
                        )
                    });
                    match result {
                        Ok(stored) => emit(json!({
                            "op": "speaker_focus",
                            "enrolling": false,
                            "status": voice::shared_speaker_focus().status_json(),
                            "message": tr!("ui.speaker_focus.enrolled", count = stored.sample_count),
                        })),
                        Err(err) => {
                            emit(json!({
                                "op": "speaker_focus",
                                "enrolling": false,
                                "status": voice::shared_speaker_focus().status_json(),
                            }));
                            emit(json!({
                                "op": "warning",
                                "message": tr!("ui.speaker_focus.enroll_failed", error = format!("{err:#}")),
                            }));
                        }
                    }
                });
            }
            Command::ClearVoiceprint => {
                ensure!(
                    !self.busy && self.voice.is_none() && !self.pending,
                    "{}",
                    tr!("app.err.limit_before_switch_config")
                );
                voice::shared_speaker_focus().clear_enrollment()?;
                self.show(json!({
                    "op": "speaker_focus",
                    "enrolling": false,
                    "status": voice::shared_speaker_focus().status_json(),
                    "message": tr!("ui.speaker_focus.cleared"),
                }));
            }
            Command::Undo => {
                self.trigger_undo(1, None)?;
            }
            Command::ExpandIsland => {
                self.exit_exec_island();
            }
            Command::ScheduleCancel { id } => {
                self.pending_fired_schedules.remove(&id);
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let emit = self.callback(Lane::Goal(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            client.delete_schedule(&id).await?;
                            let items = client.list_schedules().await.ok();
                            Ok::<_, anyhow::Error>(items)
                        }
                        .await;
                        match result {
                            Ok(Some(items)) => {
                                emit(json!({"op":"schedule_snapshot","items":items}));
                            }
                            Ok(None) => {
                                emit(json!({"op":"schedule_cancelled","id":id}));
                            }
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": tr!("app.schedule.cancel_failed", error = format!("{err:#}")),
                            })),
                        }
                    });
                }
            }
            Command::ScheduleFire { id } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let emit = self.callback(Lane::Goal(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            client.fire_schedule(&id).await?;
                            Ok::<_, anyhow::Error>(())
                        }
                        .await;
                        if let Err(err) = result {
                            emit(json!({
                                "op": "warning",
                                "message": tr!("app.schedule.fire_failed", error = format!("{err:#}")),
                            }));
                        }
                    });
                }
            }
            Command::ScheduleDismiss { id } => {
                self.pending_fired_schedules.remove(&id);
                if !self.busy && self.pending_fired_schedules.is_empty() {
                    self.exit_exec_island();
                }
            }
            Command::GoalSubmit {
                goal_id,
                content,
                idempotency_key,
                alias,
                silent,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let goal_aliases = Arc::clone(&self.goal_aliases);
                    let goal_submitted_hints = Arc::clone(&self.goal_submitted_hints);
                    let emit = self.callback(Lane::Goal(self.goal_epoch));
                    tokio::spawn(async move {
                        let observed_goal_id = goal_id.clone();
                        let known_aliases =
                            goal_aliases.lock().map(|m| m.clone()).unwrap_or_default();
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            let goal = personal_agent_core::policy::Goal {
                                id: goal_id.clone(),
                                scope: "personal.goal".into(),
                                active: true,
                                allow_proactive: true,
                            };
                            let trigger = personal_agent_core::policy::Trigger {
                                id: format!("trig-{idempotency_key}"),
                                goal_id,
                                idempotency_key,
                                requested_scope: "personal.goal".into(),
                                actionable: true,
                            };
                            let user_task = Some(personal_agent_core::http_adapter::UserTaskHint {
                                intent: personal_agent_core::http_adapter::UserTaskIntent::New,
                                alias,
                                target_id: None,
                                summary: None,
                            });
                            authority
                                .submit_goal_checked_with_hints(
                                    personal_goal::GoalSubmitRequest {
                                        goal,
                                        trigger,
                                        content,
                                        notification: personal_goal::notification_mode_for_evidence(
                                            silent,
                                        ),
                                        user_task,
                                    },
                                    &known_aliases,
                                    &goal_submitted_hints,
                                )
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok((receipt, resolved_hint)) => {
                                if let (Some(a), Some(task_id)) = (
                                    resolved_hint.as_ref().and_then(|h| h.alias.as_deref()),
                                    receipt.user_task_id.as_deref(),
                                ) {
                                    let key = a.trim().to_ascii_lowercase();
                                    if !key.is_empty()
                                        && let Ok(mut map) = goal_aliases.lock()
                                    {
                                        map.entry(key).or_insert_with(|| {
                                            personal_goal::ObservedAlias {
                                                user_task_id: task_id.to_string(),
                                                goal_id: observed_goal_id.clone(),
                                            }
                                        });
                                    }
                                }
                                if receipt.goal_id.as_deref() == Some(observed_goal_id.as_str()) {
                                    emit(json!({
                                        "op": "goal_receipt",
                                        "receipt": receipt,
                                    }))
                                }
                            }
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::GoalCancel {
                run_id,
                idempotency_key,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let emit = self.callback(Lane::Goal(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            authority
                                .cancel_run(run_id.clone(), idempotency_key)
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok(status) => emit(json!({
                                "op": "goal_receipt",
                                "receipt": {
                                    "run_id": run_id,
                                    "status": status,
                                },
                            })),
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::GoalResume {
                user_task_id,
                content,
                idempotency_key,
                existing_status,
                alias,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let goal_submitted_hints = Arc::clone(&self.goal_submitted_hints);
                    let emit = self.callback(Lane::Goal(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            authority
                                .resume_or_reopen_with_hints(
                                    None,
                                    content,
                                    idempotency_key,
                                    user_task_id,
                                    &existing_status,
                                    alias,
                                    &goal_submitted_hints,
                                )
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok((receipt, _)) => emit(json!({
                                "op": "goal_receipt",
                                "receipt": receipt,
                            })),
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::GoalPause {
                schedule_id,
                name,
                schedule_expr,
                prompt,
                expected_revision,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let emit = self.callback(Lane::Goal(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            authority
                                .pause_schedule(
                                    personal_agent_core::http_adapter::ScheduleRequest {
                                        id: schedule_id,
                                        name,
                                        schedule_expr,
                                        prompt,
                                        enabled: false,
                                    },
                                    expected_revision,
                                )
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok(record) => emit(json!({
                                "op": "goal_receipt",
                                "receipt": {
                                    "schedule_id": record.id,
                                    "schedule_revision": record.revision,
                                    "enabled": record.enabled,
                                },
                            })),
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::ScheduleConfirm { id, approve } => {
                let item = self.pending_fired_schedules.remove(&id);
                if approve && self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                }
                if approve
                    && !self.consent.locked()
                    && !self.consent.waiting()
                    && let Some(item) = item
                {
                    let app = item.target_app.filter(|s| !s.trim().is_empty());
                    self.enqueue_routed_task(item.prompt, app, true, false);
                    self.drain_task_queue();
                } else if !self.busy && self.pending_fired_schedules.is_empty() {
                    self.exit_exec_island();
                }
            }
            Command::QuickModel { agent, model } => {
                ensure!(
                    !self.busy && !self.pending && !self.remote,
                    "{}",
                    tr!("app.err.limit_before_switch_model")
                );
                self.consent.require_network()?;
                let mut next_prefs = self.prefs.clone();
                let next_choice = if agent == helium::AGENT {
                    helium::choice()
                } else if next_prefs.choice.agent == agent {
                    let mut c = next_prefs.choice.clone();
                    c.model = model;
                    if c.agent == "codex" {
                        c.effort = host::sanitize_codex_effort(&c.model, &c.effort);
                    }
                    c
                } else {
                    // Clear runtime-specific effort/tier when switching across
                    // agents so incompatible options never reject scoped_run.
                    host::Choice {
                        agent,
                        model,
                        effort: String::new(),
                        tier: String::new(),
                    }
                };
                normalize_quick_model_prefs(&mut next_prefs, next_choice);
                next_prefs.validate()?;
                if self.files.is_empty()
                    && !self.consent.locked()
                    && self.agent.host.desktop.is_none()
                {
                    next_prefs.store()?;
                }
                self.clear_draft();
                self.armed_fixture = false;
                self.agent.choose(next_prefs.choice.clone());
                self.prefs = next_prefs;
                if self.files.is_empty() && (self.prefs.computer || self.prefs.share_text) {
                    self.agent.warm_in_background();
                }
                self.show(json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs,"quick":true}));
            }
            Command::Continue { id, computer } => self.resume(id, computer)?,
            Command::FocusReview { id, approve } => {
                if let Some(current) = &self.computer_updates {
                    current.answer_focus(Some(&id), approve);
                }
            }
            Command::SafetyReview { id, approve } => {
                if let Some(current) = &self.computer_updates {
                    current.answer_safety_ui(Some(&id), approve);
                }
            }
            Command::TakeoverResume {
                id,
                resume,
                instruction,
            } => {
                if let Some(current) = &self.computer_updates {
                    current.answer_takeover_ui(Some(&id), resume, instruction);
                }
            }
            Command::Review { id, approve } => {
                if self.pending && id == self.review_id {
                    self.submit(
                        &if approve {
                            tr!("app.action.confirm")
                        } else {
                            tr!("app.action.cancel")
                        },
                        false,
                    )?;
                }
            }
            Command::Dismiss { id } => {
                if self.consent.dismiss(id) {
                    self.show(json!({"op":"draft_cleared"}))
                }
            }
            Command::Shape { rects } => {
                platform::shape(&self.panel, &rects);
                self.shaped_rect = panel_position::shaped_bounds(&self.panel, &rects);
            }
            Command::Drag => {
                let _ = self.panel.drag_window();
            }
            Command::Stop => self.reset(),
            Command::Close => {
                diag::record(
                    "app.closing",
                    json!({
                        "busy": self.busy,
                        "executing": self.executing,
                        "voice_kind": self.voice_kind,
                        "workers": self.workers,
                    }),
                );
                self.closing = Some(Instant::now() + Duration::from_secs(12));
                self.stop_voice(Mode::Stop);
                self.reset();
                self.panel.set_visible(false);
            }
            Command::Submit { text } => self.submit(&text, false)?,
            Command::Listen { device } => self.listen(device)?,
            Command::Playback { index } => {
                ensure!(
                    !self.busy && !self.pending && !self.consent.waiting(),
                    "{}",
                    tr!("app.err.finish_current_task")
                );
                self.start(Source::Playback(
                    self.files
                        .get(index)
                        .context(tr!("app.err.preview_only_assigned"))?
                        .clone(),
                ))?;
            }
            Command::File { index } => {
                timing::mark("playback_requested");
                self.start(Source::File(
                    self.files
                        .get(index)
                        .context(tr!("app.err.audio_file_unavailable"))?
                        .clone(),
                ))?;
            }
            Command::Call { device } => self.dial(device, None)?,
            Command::TestCall { index } => {
                let f = self
                    .files
                    .get(index)
                    .context(tr!("app.err.no_synthetic_sample"))?
                    .clone();
                self.dial(String::new(), Some(f))?;
            }
            Command::RtcEvent { id, state, sdp } => {
                if id == self.voice_epoch
                    && state.len() <= 32
                    && let Some(tx) = &self.desktop_events
                {
                    if state == "connected" {
                        timing::mark("rtc_transport_connected");
                    }
                    let _ = tx.try_send(desktop_peer::Event { state, sdp });
                }
            }
            Command::RtcMetrics { id, metrics } => {
                if id == self.voice_epoch && metrics.is_object() {
                    diag::record("rtc.metrics", metrics);
                }
            }
            Command::Ask { text } => {
                ensure!(
                    !text.trim().is_empty() && text.len() <= 8192,
                    "{}",
                    tr!("app.err.enter_cuemesh_task")
                );
                let pid = self.agent_target()?;
                self.show(json!({"op":"user","text":text}));
                self.start(Source::Text(self.agent.clone(), pid, text))?;
            }
            Command::Hangup => {
                self.clear_draft();
                if !self.task_queue.is_empty() {
                    self.task_queue.clear();
                    self.show(json!({"op":"task_queue","count":0}));
                }
                self.duplex.cancel_all();
                if self.busy || self.planning.is_some() || self.computer_updates.is_some() {
                    self.withdraw(false, false);
                }
                self.exit_exec_island();
                if matches!(self.voice_kind, "rtc" | "ptt" | "mic" | "sample") {
                    self.stop_voice(Mode::Hangup)
                }
            }
            Command::Mute { muted } => {
                if muted {
                    self.preview = None;
                }
                if matches!(self.voice_kind, "mic" | "rtc" | "ptt")
                    && let Some(v) = &self.voice
                {
                    v.signal(if muted { Mode::Mute } else { Mode::Listen })
                }
            }
            Command::Output { muted } => {
                self.output_muted
                    .store(muted, std::sync::atomic::Ordering::Release);
                self.show(json!({"op":"output","muted":muted}));
                if self.desktop_events.is_some() {
                    self.show(json!({"op":"rtc_output","id":self.voice_epoch,"silent":muted}));
                }
            }
            Command::TtsState { speaking } => {
                self.tts_speaking
                    .store(speaking, std::sync::atomic::Ordering::Release);
            }
            Command::Interrupt => {
                if self.voice_kind == "rtc"
                    && let Some(v) = &self.voice
                {
                    v.signal(Mode::Quiet)
                }
                self.show(json!({"op":"tts_barge_in"}));
                if self.voice_kind == "sample" {
                    self.stop_voice(Mode::Hangup)
                }
            }
        }
        Ok(())
    }
}
