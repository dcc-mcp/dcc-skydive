//! Task submission, sequential task queue orchestration, visual CUA worker launch,
//! and completion dispatch for `App`.

use super::*;

impl App {
    pub(crate) fn submit(&mut self, text: &str, file: bool) -> Result<()> {
        self.submit_input(text, file, None, false)
    }
    pub(crate) fn submit_input(
        &mut self,
        text: &str,
        file: bool,
        audio: Option<String>,
        voice_final: bool,
    ) -> Result<()> {
        ensure!(
            !text.trim().is_empty() && text.len() <= 2048,
            "{}",
            tr!("app.err.describe_action")
        );
        use interruption::Request;
        let cut = voice_final && std::mem::take(&mut self.cut_early);
        let mut replacement = false;
        let text = match interruption::parse(text) {
            Some(Request::Quiet) => {
                self.command(Command::Interrupt)?;
                return Ok(());
            }
            Some(Request::Hangup) => {
                self.command(Command::Hangup)?;
                return Ok(());
            }
            Some(req @ (Request::Stop | Request::Pause)) => {
                if !cut {
                    self.withdraw(false, req == Request::Pause);
                }
                return Ok(());
            }
            Some(Request::Replace(next)) => {
                self.revoke_for_replacement(cut);
                if !self.task_queue.is_empty() {
                    self.task_queue.clear();
                    self.show(json!({"op":"task_queue","count":0}));
                }
                timing::mark("replacement_received");
                if !file && self.try_handle_instant_action(next, None) {
                    return Ok(());
                }
                if self.prefs.direct
                    && (self.prefs.computer || self.prefs.share_text)
                    && !file
                    && !self.consent.locked()
                {
                    let routing = decision::Routing {
                        known: None,
                        only: self.only,
                        allow_model: true,
                        from_file: false,
                        replacement: false,
                    };
                    self.plan_with_permission(
                        decision::Goal::Text(next.to_owned()),
                        routing,
                        self.prefs.computer,
                    );
                    return Ok(());
                }
                if self.prefs.computer || self.visual_goal.is_some() {
                    return self.offer_replacement(next, file);
                }
                replacement = true;
                next
            }
            None if cut => {
                self.warn(&tr!("app.warn.paused_unclear"));
                return Ok(());
            }
            None => text,
        };
        let cmd = intent::parse(text);
        if cmd == Some(Intent::Stop) {
            self.reset();
            return Ok(());
        }
        let allow_in_call_typing =
            allow_in_call_typing(file, self.remote, self.voice_kind, self.computer_active());
        ensure!(
            !self.remote
                || allow_in_call_typing
                || matches!(cmd, Some(Intent::Confirm | Intent::Cancel | Intent::Clear)),
            "{}",
            tr!("app.err.finish_call_or_task")
        );
        if self.consent.waiting() && cmd == Some(Intent::Cancel) {
            self.clear_draft();
            return Ok(());
        }
        if cmd == Some(Intent::Cancel) && self.busy {
            self.reset();
            return Ok(());
        }
        if self.busy {
            if !file && self.try_handle_instant_action(text, None) {
                self.show(json!({"op":"user","text":text}));
                return Ok(());
            }
            if !file
                && let Some(extra) = &self.computer_updates
                && extra.pending_takeover()
            {
                if extra.answer_takeover_speech(text) {
                    self.show(json!({"op":"user","text":text}));
                }
                return Ok(());
            }
            if !file
                && let Some(extra) = &self.computer_updates
                && extra.pending_safety()
            {
                if extra.answer_safety_speech(text) {
                    self.show(json!({"op":"user","text":text}));
                } else {
                    self.show(json!({"op":"status","transient":true,"message":tr!("computer.review_needed", purpose = text)}));
                }
                return Ok(());
            }
            if file {
                if let Some(extra) = &self.computer_updates {
                    ensure!(
                        self.armed_fixture && self.only.is_some(),
                        "{}",
                        tr!("app.err.fixture_auth_required")
                    );
                    self.armed_fixture = false;
                    extra.add(text)?;
                    self.show(json!({"op":"armed","value":false}));
                    timing::mark("visual_goal_updated");
                    self.show(json!({"op":"user","text":text}));
                    self.show(
                        json!({"op":"computer_status","message":tr!("app.status.amend_retained")}),
                    );
                    return Ok(());
                }
                bail!("{}", tr!("app.err.busy_command_not_queued"));
            }
            if self.consent.locked() {
                bail!("{}", tr!("app.err.busy_command_not_queued"));
            }
            if duplex::is_pure_breath_filler(text) {
                return Ok(());
            }
            self.show(json!({"op":"user","text":text}));
            self.show(json!({"op":"status","transient":true,"message":tr!("app.duplex.thinking")}));
            let (d_epoch, mut rx) = self.duplex.begin();
            let emit = self.callback(Lane::Duplex(d_epoch));
            let agent = self.agent.clone();
            let utterance = text.to_owned();
            let active_app = self
                .target
                .as_ref()
                .map(|t| t.app_name.clone())
                .unwrap_or_default();
            let active_goal = self.visual_goal.clone().unwrap_or_default();
            tokio::spawn(async move {
                let windows = duplex::snapshot_windows_fast().await;
                let active_brief = Some(duplex::ActiveTaskBrief {
                    app: active_app,
                    goal: active_goal,
                });
                match duplex::classify_turn(
                    &agent,
                    &utterance,
                    &windows,
                    active_brief,
                    None,
                    &mut rx,
                    &emit,
                )
                .await
                {
                    Ok(decision) => emit(json!({
                        "op": "duplex_mid_turn",
                        "ok": true,
                        "decision": decision,
                        "raw": utterance,
                    })),
                    Err(err) => emit(json!({
                        "op": "duplex_mid_turn",
                        "ok": false,
                        "error": format!("{err:#}"),
                        "raw": utterance,
                    })),
                }
            });
            return Ok(());
        }
        ensure!(
            !file || cmd != Some(Intent::Confirm),
            "{}",
            tr!("app.err.recording_cannot_confirm")
        );
        if let Some(intent @ (Intent::Confirm | Intent::Cancel | Intent::Clear)) = cmd {
            ensure!(self.bound, "{}", tr!("app.err.no_pending_action"));
            if intent == Intent::Confirm {
                ensure!(self.pending, "{}", tr!("app.err.no_pending_action"))
            }
            self.pending = false;
            if intent == Intent::Confirm {
                timing::mark("confirmation_received")
            }
            return self.submit_window(intent, text);
        }
        ensure!(!self.pending, "{}", tr!("app.err.resolve_pending_first"));
        if !file
            && audio.is_none()
            && let Some(undo_cmd) = rollback::parse_undo_command(text)
        {
            self.clear_draft();
            self.show(json!({"op":"user","text":text}));
            return match undo_cmd {
                rollback::UndoCommand::Pure { steps } => self.trigger_undo(steps, None),
                rollback::UndoCommand::WithFollowup { steps, followup } => {
                    self.trigger_undo(steps, Some(followup))
                }
            };
        }
        self.clear_draft();
        self.show(json!({"op":"user","text":text}));
        if !file && audio.is_none() && self.try_handle_instant_action(text, None) {
            return Ok(());
        }
        self.guide_write_reply(
            &tr!("ui.guide.reply_working"),
            text,
            Some(&tr!("ui.guide.starting_parallel")),
            None,
        );
        let is_audio = audio.is_some();
        if is_audio {
            self.consent.require_network()?;
            ensure!(
                self.prefs.speech == preferences::Speech::Helium
                    && helium::selected(&self.agent.choice),
                "{}",
                tr!("app.err.no_raw_audio_route")
            );
        }
        let routing = decision::Routing {
            known: self.binding(),
            only: if replacement {
                self.binding()
            } else {
                self.only
            },
            allow_model: !self.consent.locked()
                && (is_audio || self.prefs.share_text || self.prefs.computer),
            from_file: file,
            replacement,
        };
        let goal = audio
            .map(|wave| decision::Goal::Audio {
                wave,
                transcript: text.to_owned(),
            })
            .unwrap_or_else(|| decision::Goal::Text(text.to_owned()));
        if allow_in_call_typing {
            self.plan_with_permission(goal, routing, true);
        } else {
            self.plan(goal, routing);
        }
        Ok(())
    }
    pub(crate) fn plan(&mut self, goal: decision::Goal, routing: decision::Routing) {
        self.plan_with_permission(goal, routing, false);
    }
    /// Line up an additional independent task without disturbing the running one.
    /// Physical keyboard/mouse input is a single shared resource, so tasks run
    /// back-to-back, but the user never has to wait to speak the next request.
    pub(crate) fn enqueue_task(&mut self, goal: String) {
        self.enqueue_routed_task(goal, None, false, false);
    }
    pub(crate) fn enqueue_routed_task(
        &mut self,
        goal: String,
        app: Option<String>,
        launch: bool,
        observe_only: bool,
    ) {
        let goal = goal.trim().to_owned();
        if goal.is_empty() {
            return;
        }
        match task_queue::push_task(
            &mut self.task_queue,
            task_queue::QueuedTask {
                goal: goal.clone(),
                app,
                launch,
                observe_only,
            },
        ) {
            Some(position) => {
                diag::record(
                    "task_queue.enqueued",
                    json!({"position": position, "goal": diag::preview(&goal, 72)}),
                );
                self.show(json!({"op":"task_queue","count":self.task_queue.len(),"added":goal,"position":position}));
            }
            None => self.warn(&tr!("app.queue.full_or_duplicate")),
        }
    }
    pub(crate) fn drain_task_queue(&mut self) {
        if self.task_queue.is_empty()
            || self.busy
            || self.pending
            || self.planning.is_some()
            || self.consent.waiting()
            || (self.remote && !self.computer_active())
            || self.closing.is_some()
        {
            return;
        }
        let Some(queued) = self.task_queue.pop_front() else {
            return;
        };
        diag::record(
            "task_queue.started",
            json!({"goal": diag::preview(&queued.goal, 72), "remaining": self.task_queue.len()}),
        );
        self.show(json!({"op":"task_queue","count":self.task_queue.len(),"started":queued.goal}));
        let routing = decision::Routing {
            known: None,
            only: self.only,
            allow_model: !self.consent.locked() && (self.prefs.share_text || self.prefs.computer),
            from_file: false,
            replacement: false,
        };
        let goal = queued_task_goal(queued);
        if self.prefs.direct && (self.prefs.computer || self.prefs.share_text) {
            self.plan_with_permission(goal, routing, self.prefs.computer);
        } else {
            self.plan(goal, routing);
        }
    }
    pub(crate) fn plan_with_permission(
        &mut self,
        goal: decision::Goal,
        routing: decision::Routing,
        computer_once: bool,
    ) {
        self.run_direct = self.prefs.direct
            && (!routing.replacement || computer_once)
            && (!routing.from_file
                || ((self.armed_fixture || (computer_once && routing.replacement))
                    && (self.only.is_some()
                        || (computer::exchange::enabled()
                            && matches!(&goal, decision::Goal::VisualCall { .. })))));
        if routing.from_file && routing.allow_model || !matches!(goal, decision::Goal::Text(_)) {
            self.armed_fixture = false;
            self.show(json!({"op":"armed","value":false}));
        }
        self.plan_epoch += 1;
        let epoch = self.plan_epoch;
        let (tx, rx) = tokio::sync::watch::channel(Mode::Listen);
        let esc_mode_tx = tx.clone();
        self.planning = Some(tx);
        self.busy = true;
        let goal_text = match &goal {
            decision::Goal::Text(words)
            | decision::Goal::Routed { text: words, .. }
            | decision::Goal::VisualCall { text: words, .. }
            | decision::Goal::Audio {
                transcript: words, ..
            } => words.clone(),
            decision::Goal::Live(_) => String::new(),
        };
        self.show(json!({"op":"working","goal":goal_text}));
        let proxy = self.proxy.clone();
        let speak = self.callback(Lane::Plan(epoch));
        let mut agent = self.agent.clone();
        let visual = (self.prefs.computer
            || computer_once
            || (matches!(&goal, decision::Goal::VisualCall { .. }) && self.computer_active()))
            && !self.consent.locked();
        agent.computer |= visual;
        self.visual_goal = visual.then_some(goal_text);
        let authorized = self.run_direct;
        self.computer_updates =
            visual.then(|| computer::Updates::with_tts_speaking(Arc::clone(&self.tts_speaking)));
        self.work_area = None;
        self.yielded = false;
        let updates = self.computer_updates.clone();
        let preview = self.preview.take();
        if visual {
            self.window_epoch += 1;
            self.session = None;
            self.bound = false;
            self.scope = None;
            self.clear();
        }
        let esc_watcher_enabled = visual && !routing.from_file;
        self.workers += 1;
        tokio::spawn(async move {
            let _double_esc = esc_watcher_enabled.then(|| {
                let esc_proxy = proxy.clone();
                computer::takeover::DoubleEscWatcher::start(esc_mode_tx, move || {
                    let _ = esc_proxy.send_event(EventMsg::DoubleEscStop(epoch));
                })
            });
            let result = if let Some(updates) = updates {
                if !authorized {
                    Err(anyhow::anyhow!("{}", tr!("app.err.unpermitted_input")))
                } else if computer::exchange::enabled() {
                    let mut rx = rx;
                    computer::exchange::run(goal, routing, &agent, updates, &mut rx, &speak)
                        .await
                        .map(decision::Decision::Computer)
                } else if let Some((name, cmd, caption)) = computer::spoken_edit(&goal) {
                    timing::mark("live_field_selected");
                    async {
                        let mut route = decision::route(name, cmd, caption, routing, &rx).await?;
                        if let decision::Decision::Route(t, scope, Intent::Act(action), _, read) =
                            &mut route
                        {
                            decision::allowed_application(&t.app_name)?;
                            *scope = session::FieldRead::scope(action)?;
                            if *scope == cua::Scope::Form {
                                timing::mark("live_form_selected");
                            }
                            if let Some(p) = preview {
                                *read = p.field(t).await?;
                            }
                        }
                        ensure!(
                            !rx.has_changed().unwrap_or(true),
                            "{}",
                            tr!("app.err.field_stopped")
                        );
                        ensure!(
                            updates.seal_if_idle(),
                            "{}",
                            tr!("app.err.field_paused_by_update")
                        );
                        Ok(route)
                    }
                    .await
                } else {
                    let mut rx = rx;
                    computer::run_decision(goal, routing, &agent, updates, &mut rx, &speak, preview)
                        .await
                }
            } else {
                decision::resolve(goal, routing, agent, rx, &speak).await
            };
            let _ = proxy.send_event(EventMsg::Decision(epoch, result));
        });
    }
    pub(crate) fn dispatch(
        &mut self,
        epoch: u64,
        result: Result<decision::Decision>,
    ) -> Result<()> {
        self.workers = self.workers.saturating_sub(1);
        if epoch != self.plan_epoch {
            return Ok(());
        }
        self.planning = None;
        self.visual_goal = None;
        self.busy = false;
        if self.computer_updates.is_some() || self.yielded {
            platform::yield_pointer(&self.panel, false);
            self.yielded = false;
        }
        self.guide_yielded = false;
        self.computer_updates = None;
        self.executing = false;
        self.exit_exec_island();
        self.last_computer_activity = Some(Instant::now());
        match result {
            Ok(decision::Decision::Computer(outcome)) => {
                diag::record(
                    "plan.completed",
                    json!({
                        "app": outcome.target.app_name,
                        "observed": outcome.observed,
                        "actions": outcome.actions,
                    }),
                );
                memory::record_turn(
                    &self.live_goal,
                    &outcome.target.app_name,
                    &self.live_goal,
                    &outcome.message,
                    outcome.observed,
                );
                self.prior = Some((outcome.target.pid, outcome.target.window_id));
                if outcome.actions > 0 {
                    self.journal.record(
                        outcome.target.clone(),
                        outcome.message.clone(),
                        outcome.actions,
                    );
                }
                let can_undo = self.journal.can_undo_for(self.only);
                self.target = Some(outcome.target);
                self.armed_fixture = false;
                self.run_direct = false;
                timing::mark(if outcome.observed {
                    "screen_result_observed"
                } else {
                    "screen_needs_review"
                });
                self.bound_guidekit_active = false;
                if self.hud_active {
                    let done_payload = json!({
                        "phase": if outcome.observed { "done" } else { "error" },
                        "note": outcome.message,
                        "stepStatus": if outcome.observed { "done" } else { "error" },
                    });
                    let _ = self
                        .overlay
                        .evaluate_script(&format!("jarvis({done_payload})"));
                    if let Some(rect) = self.hud_rect {
                        platform::overlay(&self.guide, Some(rect));
                    }
                    self.hud_active = false;
                    self.hide = Some(
                        Instant::now() + Duration::from_secs(if outcome.observed { 4 } else { 5 }),
                    );
                }
                if !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
                let guide_title = if outcome.observed {
                    tr!("ui.guide.reply_done")
                } else {
                    tr!("computer.user_action_needed_title")
                };
                if outcome.observed {
                    self.guide_write_reply(&guide_title, &outcome.message, None, Some(6));
                } else {
                    self.guide_write_action_note(&guide_title, &outcome.message, 24);
                }
                self.show(json!({"op":"result","message":outcome.message,"visual":true,"actions":outcome.actions,"warning":!outcome.observed,"can_undo":can_undo}));
                if let Some(binding) = self.only
                    && self.voice_kind == "rtc"
                    && self.remote
                    && self.computer_active()
                    && !self.consent.locked()
                    && self.files.is_empty()
                    && self.preview.is_none()
                    && self.session.is_none()
                    && !self.pending
                {
                    self.preview = Some(computer::Preview::begin(
                        binding,
                        self.callback(Lane::Voice(self.voice_epoch)),
                    ));
                }
            }
            Ok(decision::Decision::NeedsModel(text, routing)) => {
                let event = match self.consent.offer(
                    epoch,
                    &text,
                    routing,
                    self.window_epoch,
                    &self.agent.choice,
                ) {
                    consent::Prompt::Locked => json!({"op":"local_limit"}),
                    consent::Prompt::Ask => {
                        json!({"op":"request_consent","text":text,"id":epoch,"agent":self.agent.choice.agent,"computer":self.run_direct})
                    }
                };
                self.show(event);
            }
            Ok(decision::Decision::Route(t, scope, cmd, caption, read)) => {
                self.armed_fixture = false;
                self.run_direct = preferences::direct(&cmd, self.run_direct, false, false);
                ensure!(
                    self.only.is_none_or(|b| b == (t.pid, t.window_id)),
                    "{}",
                    tr!("app.err.outside_authorized_window")
                );
                if self.bound
                    && self.scope == Some(scope)
                    && self
                        .target
                        .as_ref()
                        .is_some_and(|old| old.pid == t.pid && old.window_id == t.window_id)
                {
                    return self.submit_window(cmd, &caption);
                }
                self.clear();
                self.window_epoch += 1;
                self.bound = false;
                self.queued = Some((cmd, caption));
                self.scope = Some(scope);
                self.workers += 1;
                self.busy = true;
                self.target = Some(t.clone());
                self.show(json!({"op":"binding","name":t.title,"pid":t.pid}));
                self.session = Some(session::Session::start(
                    t,
                    scope,
                    self.callback(Lane::Window(self.window_epoch)),
                    read,
                ));
            }
            other => {
                self.armed_fixture = false;
                self.run_direct = false;
                self.window_epoch += 1;
                self.session = None;
                self.scope = None;
                self.bound = false;
                self.target = None;
                match other {
                    Ok(decision::Decision::Ignored) => {
                        self.clear();
                        self.show(json!({"op":"ignored"}));
                    }
                    Ok(decision::Decision::Hangup) => {
                        self.clear();
                        self.command(Command::Hangup)?;
                    }
                    Ok(decision::Decision::Schedule { decision, raw }) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.handle_schedule_intent(*decision, &raw);
                    }
                    Ok(decision::Decision::Reply(message)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.guide_write_reply(
                            &tr!("ui.guide.reply_speaking"),
                            &message,
                            None,
                            Some(8),
                        );
                        self.show(json!({"op":"result","message":message,"unbound":true}))
                    }
                    Ok(decision::Decision::ScreenWrite(text)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.guide_handwrite_screen_note(&text, 20);
                        let msg = tr!("ui.guide.screen_handwritten", text = text);
                        self.show(json!({"op":"result","message":msg,"unbound":true}))
                    }
                    Ok(decision::Decision::ClearScreen) => {
                        self.clear();
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        let msg = tr!("ui.guide.screen_cleared");
                        self.show(json!({"op":"result","message":msg,"unbound":true}))
                    }
                    Ok(decision::Decision::CloseApp(app_query)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        if self.files.is_empty() && !self.consent.locked() {
                            self.run_close_app(app_query);
                        }
                    }
                    Err(e) => {
                        timing::mark("plan_failed");
                        let err_text = format!("{e:#}");
                        diag::record(
                            "plan.failed",
                            json!({"error": diag::preview(&err_text, 160)}),
                        );
                        self.guide_write_reply(
                            &tr!("ui.guide.reply_error"),
                            &err_text,
                            None,
                            Some(5),
                        );
                        if self.hud_active
                            && let Some(rect) = self.hud_rect
                        {
                            let err_payload = json!({"phase":"error","error":err_text});
                            let _ = self
                                .overlay
                                .evaluate_script(&format!("jarvis({err_payload})"));
                            platform::overlay(&self.guide, Some(rect));
                            self.hud_active = false;
                            self.hide = Some(Instant::now() + Duration::from_secs(5));
                        } else {
                            self.clear();
                        }
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.show(json!({"op":"plan_failed","message":err_text}))
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(())
    }
    pub(crate) fn submit_window(&mut self, intent: Intent, caption: &str) -> Result<()> {
        let edit = intent == Intent::Confirm;
        let hide = intent == Intent::Confirm && self.scope == Some(Scope::Pointer);
        self.session
            .as_ref()
            .context(tr!("app.err.reconnect_target"))?
            .submit(intent, caption.to_owned())?;
        self.executing = edit;
        if hide {
            self.panel.set_visible(false);
            self.hidden_for_input = true;
        }
        self.busy = true;
        self.clear();
        self.show(json!({"op":"working","goal":caption}));
        Ok(())
    }
    pub(crate) fn restore_panel(&mut self) {
        if self.hidden_for_input {
            self.hidden_for_input = false;
            platform::show_without_activation(&self.panel);
        }
    }
}

pub(crate) fn queued_task_goal(queued: task_queue::QueuedTask) -> decision::Goal {
    match queued.app {
        Some(app) => decision::Goal::Routed {
            app,
            launch: queued.launch,
            text: queued.goal,
            observe_only: queued.observe_only,
        },
        None if queued.observe_only => decision::Goal::Routed {
            app: String::new(),
            launch: queued.launch,
            text: queued.goal,
            observe_only: true,
        },
        None => decision::Goal::Text(queued.goal),
    }
}

pub(crate) fn switch_task_goal(
    goal: String,
    app: String,
    launch: bool,
    observe_only: bool,
) -> decision::Goal {
    if !app.is_empty() || observe_only {
        decision::Goal::Routed {
            app,
            launch,
            text: goal,
            observe_only,
        }
    } else {
        decision::Goal::Text(goal)
    }
}

pub(crate) fn allow_in_call_typing(
    file: bool,
    remote: bool,
    voice_kind: &str,
    computer_active: bool,
) -> bool {
    !file && remote && voice_kind == "rtc" && computer_active
}
