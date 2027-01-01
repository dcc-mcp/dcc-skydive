//! Reactive event dispatcher across voice, CUA planning, duplex routing,
//! rollback journal, and schedule lanes.

use super::*;

impl App {
    pub(crate) fn update(&mut self, lane: Lane, mut value: Value) -> Result<()> {
        let op = value["op"].as_str().unwrap_or_default();
        if matches!(op, "released" | "ended") {
            self.workers = self.workers.saturating_sub(1);
        }
        match lane {
            Lane::Plan(id) if id != self.plan_epoch => {
                if op == "backend" {
                    self.show(value)
                } else if op == "computer_yield"
                    && value["active"] == false
                    && (self.yielded || self.computer_updates.is_none())
                {
                    if self.yielded {
                        platform::yield_pointer(&self.panel, false);
                        self.yielded = false;
                    }
                    self.guide_yielded = false;
                    if !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                }
                return Ok(());
            }
            Lane::Voice(id) if id != self.voice_epoch => {
                if op == "backend" {
                    self.show(value)
                }
                return Ok(());
            }
            Lane::Window(id) if id != self.window_epoch => {
                if op == "released" {
                    self.show(value)
                }
                return Ok(());
            }
            Lane::Undo(id) if id != self.undo_epoch => {
                if op == "undo_done"
                    && let (Some(pid), Some(window), Some(entry_id), Some(applied)) = (
                        value["target_pid"].as_u64(),
                        value["target_window"].as_u64(),
                        value["entry_id"].as_u64(),
                        value["applied_steps"].as_u64(),
                    )
                    && applied > 0
                {
                    self.journal
                        .consume_applied((pid as u32, window), entry_id, applied as usize);
                }
                return Ok(());
            }
            Lane::Duplex(id) if !self.duplex.is_live(id) => return Ok(()),
            Lane::Goal(id) if id != self.goal_epoch => return Ok(()),
            _ => (),
        }
        match op {
            "enqueue_tasks" => {
                if let Some(items) = value["tasks"].as_array() {
                    for item in items {
                        if let Some(goal) = item.as_str() {
                            self.enqueue_task(goal.to_owned());
                        }
                    }
                }
                return Ok(());
            }
            "island_mode" => {
                self.show(value);
                return Ok(());
            }
            "schedule_snapshot" => {
                if let Ok(items) = serde_json::from_value::<Vec<dcc_skydive::cuemesh::ScheduleItem>>(
                    value["items"].clone(),
                ) {
                    self.schedules = items;
                    self.show(json!({"op":"schedules","items":self.schedules}));
                }
                return Ok(());
            }
            "schedule_created" => {
                if let Ok(item) = serde_json::from_value::<dcc_skydive::cuemesh::ScheduleItem>(
                    value["schedule"].clone(),
                ) {
                    self.schedules.retain(|s| s.id != item.id);
                    self.schedules.insert(0, item);
                    self.show(json!({"op":"schedules","items":self.schedules}));
                }
                return Ok(());
            }
            "schedule_cancelled" => {
                if let Some(id) = value["id"].as_str() {
                    self.schedules.retain(|s| s.id != id);
                    self.pending_fired_schedules.remove(id);
                    self.show(json!({"op":"schedules","items":self.schedules}));
                }
                return Ok(());
            }
            "schedule_fired" => {
                if let Ok(item) = serde_json::from_value::<dcc_skydive::cuemesh::ScheduleItem>(
                    value["schedule"].clone(),
                ) {
                    self.schedules.retain(|s| s.id != item.id);
                    if !item.one_shot && item.enabled {
                        self.schedules.push(item.clone());
                    }
                    self.show(json!({"op":"schedules","items":self.schedules}));
                    let alert = schedule_alert(item, &mut self.pending_fired_schedules);
                    self.enter_exec_island();
                    self.show(alert);
                }
                return Ok(());
            }
            "computer_hud" => {
                if let Ok(rect) = serde_json::from_value::<[i32; 4]>(value["rect"].clone()) {
                    self.hud_rect = Some(rect);
                }
                if value["guidekit"] == true {
                    // GuideKit owns the 60fps D3D11/D2D/DComp GPU canvas directly
                    // with WDA_EXCLUDEFROMCAPTURE; keep the legacy WebView2 guide hidden
                    // and clear any redundant desktop status card so only the crisp
                    // top-center StatusPill appears over the target window.
                    self.bound_guidekit_active = true;
                    if value["reset"] == true && !self.screen_note_active() {
                        self.guide_clear(guidekit::presentation::CancelReason::StepChange);
                    }
                    if self.hud_active {
                        platform::overlay(&self.guide, None);
                        self.hud_active = false;
                    }
                    if !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                    return Ok(());
                }
                self.bound_guidekit_active = false;
                self.hud_active = true;
                self.hide = None;
                let _ = self.overlay.evaluate_script(&format!("jarvis({value})"));
                if !self.guide_yielded
                    && let Some(rect) = self.hud_rect
                {
                    platform::overlay(&self.guide, Some(rect));
                    if !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                }
                return Ok(());
            }
            "computer_yield" => {
                let active = value["active"] == true;
                self.last_computer_activity = Some(Instant::now());
                if let Some(updates) = &self.computer_updates {
                    if let Ok(rect) = serde_json::from_value::<[i32; 4]>(value["rect"].clone())
                        && let Some(live_area) = panel_position::Rect::from_rect(rect)
                    {
                        self.work_area = Some(live_area);
                    }
                    if active {
                        // Always hide the click-through guide overlay during physical
                        // input yield — even during post-turn fade-out when `hud_active`
                        // is already false — so dcc-cua's occlusion fence never sees
                        // `DCC Buddy · 指引` above the target window.
                        platform::overlay(&self.guide, None);
                        self.guide_yielded = true;
                    } else if self.guide_yielded {
                        self.guide_yielded = false;
                        if self.hud_active
                            && let Some(rect) = self.hud_rect
                        {
                            platform::overlay(&self.guide, Some(rect));
                        }
                    }
                    let action_pt = serde_json::from_value::<[i32; 2]>(value["point"].clone()).ok();
                    let yield_now = active
                        && panel_position::needs_yield_for_action(
                            &self.panel,
                            self.shaped_rect,
                            self.work_area,
                            action_pt,
                            self.exec_docked,
                        );
                    if yield_now || yield_now != self.yielded {
                        platform::yield_pointer(&self.panel, yield_now);
                        self.yielded = yield_now;
                    }
                    if !active && !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                    if let Some(seq) = value["seq"].as_u64() {
                        updates.acknowledge_yield(seq, yield_now);
                    }
                } else if !active {
                    if self.yielded {
                        platform::yield_pointer(&self.panel, false);
                        self.yielded = false;
                    }
                    if self.guide_yielded {
                        self.guide_yielded = false;
                        if self.hud_active
                            && let Some(rect) = self.hud_rect
                        {
                            platform::overlay(&self.guide, Some(rect));
                            if !self.hidden_for_input {
                                platform::ensure_topmost(&self.panel);
                            }
                        }
                    }
                }
                return Ok(());
            }
            "computer_dispatch" => {
                self.executing = true;
                self.last_computer_activity = Some(Instant::now());
                return Ok(());
            }
            "computer_bound" => {
                self.work_area =
                    serde_json::from_value::<cua::WindowBounds>(value["bounds"].clone())
                        .ok()
                        .and_then(|bounds| {
                            (bounds.width > 0 && bounds.height > 0)
                                .then(|| {
                                    panel_position::Rect::from_rect([
                                        bounds.x?,
                                        bounds.y?,
                                        bounds.width as i32,
                                        bounds.height as i32,
                                    ])
                                })
                                .flatten()
                        });
                self.enter_exec_island();
                if let (Some(pid), Some(window)) = (value["pid"].as_u64(), value["window"].as_u64())
                {
                    self.prior = Some((pid as u32, window))
                }
            }
            "focus_review" => {
                self.exit_exec_island();
                if let Some(msg) = value["message"].as_str().filter(|s| !s.trim().is_empty()) {
                    self.guide_write_action_note(
                        &tr!("computer.user_action_needed_title"),
                        msg,
                        25,
                    );
                }
            }
            "safety_review" => {
                let purpose = value["purpose"].as_str().unwrap_or_default();
                let code = value["code"].as_str().unwrap_or_default();
                let secs = value["timeout_secs"].as_u64().unwrap_or(10);
                let note = tr!(
                    "computer.safety_screen_note",
                    purpose = purpose,
                    code = code,
                    secs = secs
                );
                self.guide_write_action_note(
                    &tr!("computer.user_action_needed_title"),
                    &note,
                    secs.saturating_add(2),
                );
            }
            "safety_review_ended" => {
                self.guide_clear(guidekit::presentation::CancelReason::StepChange);
            }
            "human_takeover_paused" => {
                self.enter_exec_island();
                if !self.yielded && !self.hidden_for_input {
                    platform::rejoin_topmost(&self.panel);
                }
                let pause_msg = value["message"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&tr!("computer.human_takeover_paused_hint"))
                    .to_owned();
                self.guide_write_action_note(&tr!("ui.guide.reply_paused"), &pause_msg, 120);
            }
            "human_takeover_resumed" => {
                self.guide_clear(guidekit::presentation::CancelReason::StepChange);
            }
            "computer_status" => {
                if !self.yielded && !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
                if !self.bound_guidekit_active
                    && !(self.only.is_some() && self.prefs.computer)
                    && let Some(msg) = value["message"].as_str()
                {
                    self.guide_update_status(&tr!("ui.guide.reply_working"), msg);
                }
            }
            "listening" => {
                if !self.yielded && !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
            }
            "assistant" => {
                if let Some(msg) = value["message"].as_str() {
                    self.guide_write_reply(&tr!("ui.guide.reply_speaking"), msg, None, Some(6));
                }
            }
            "screen_answer" => {
                if let Some(text) = value["text"].as_str().filter(|s| !s.trim().is_empty()) {
                    let title = value["title"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| tr!("ui.guide.screen_note_title"));
                    duplex::remember_screen_note(text);
                    self.last_screen_note = Some(text.to_owned());
                    if let Some(writer) = self.ensure_desktop_guide() {
                        writer.write_reply(&title, text, None);
                        let until = Instant::now() + Duration::from_secs(24);
                        self.screen_note_until = Some(until);
                        self.desktop_guide_clear_at = Some(until);
                    }
                    self.show(json!({"op":"assistant","message":text}));
                }
                return Ok(());
            }
            "screen_handwrite" => {
                if let Some(text) = value["text"].as_str().filter(|s| !s.trim().is_empty()) {
                    self.guide_handwrite_screen_note(text, 20);
                    self.show(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.screen_handwritten", text = text),
                    }));
                }
                return Ok(());
            }
            "screen_clear" => {
                self.screen_note_until = None;
                self.desktop_guide_clear_at = None;
                if let Some(writer) = &self.desktop_guide {
                    writer.clear(guidekit::presentation::CancelReason::Stop);
                }
                self.show(json!({
                    "op": "assistant",
                    "message": tr!("ui.guide.screen_cleared"),
                }));
                return Ok(());
            }
            "live"
                if self.remote
                    && (helium::selected(&self.agent.choice) || self.computer_active()) =>
            {
                match value["event"].as_str() {
                    Some("live.transcript.done") => {
                        let raw_text = value["data"]["text"].as_str().unwrap_or_default();
                        let script = diag::classify_script(raw_text);
                        diag::record(
                            "live.transcript",
                            json!({
                                "utterance_id": value["data"]["utteranceId"],
                                "script": script,
                                "chars": raw_text.chars().count(),
                                "preview": diag::preview(raw_text, 80),
                            }),
                        );
                        if script.is_likely_drift() {
                            diag::record(
                                "transcript.script_anomaly",
                                json!({
                                    "dominant": script.dominant,
                                    "unexpected": script.unexpected,
                                    "preview": diag::preview(raw_text, 80),
                                }),
                            );
                            // Drop pure foreign-script noise hallucinations (e.g. Hindi Devanagari
                            // on quiet remote mic static) before they can trigger bogus actions.
                            if script.cjk == 0 && script.latin == 0 {
                                diag::record(
                                    "transcript.script_dropped",
                                    json!({"dominant": script.dominant}),
                                );
                                return Ok(());
                            }
                            self.warn(&tr!("app.warn.transcript_drift"));
                        }
                        let normalized_owned = duplex::normalize_asr_transcript(raw_text);
                        let text = normalized_owned.as_str();
                        if text != raw_text.trim() {
                            diag::record(
                                "transcript.asr_normalized",
                                json!({
                                    "raw": diag::preview(raw_text, 64),
                                    "normalized": diag::preview(text, 64),
                                }),
                            );
                        }
                        use interruption::Request;
                        let cut = std::mem::take(&mut self.cut_early);
                        if !cut
                            && (self.busy || self.computer_updates.is_some())
                            && duplex::is_isolated_fragment(text)
                        {
                            diag::record(
                                "live.fragment_ignored",
                                json!({"preview": diag::preview(text, 32)}),
                            );
                            return Ok(());
                        }
                        if !cut
                            && self.files.is_empty()
                            && (self.busy || self.computer_updates.is_some())
                            && duplex::is_correction_utterance(text)
                            && let Some(extra) = &self.computer_updates
                        {
                            // Mid-turn correction ("是DCC-MCP啊" / "不是，是..."): amend the
                            // active task immediately and drop stale queued copies instead of
                            // piling up duplicate tasks behind the wrong search.
                            if !self.task_queue.is_empty() {
                                self.task_queue.clear();
                                self.show(json!({"op":"task_queue","count":0}));
                            }
                            diag::record(
                                "live.mid_turn_correction_applied",
                                json!({"correction": diag::preview(text, 80)}),
                            );
                            let _ = extra.accept(text);
                            self.guide_write_reply(&tr!("ui.guide.reply_ack"), text, None, Some(3));
                            return Ok(());
                        }
                        match interruption::parse(text) {
                            Some(action @ (Request::Stop | Request::Pause)) => {
                                if !self.task_queue.is_empty() {
                                    self.task_queue.clear();
                                    self.show(json!({"op":"task_queue","count":0}));
                                }
                                self.duplex.cancel_all();
                                if !cut {
                                    self.withdraw(true, action == Request::Pause);
                                }
                                return Ok(());
                            }
                            Some(Request::Replace(next)) => {
                                self.revoke_for_replacement(cut);
                                if !self.task_queue.is_empty() {
                                    self.task_queue.clear();
                                    self.show(json!({"op":"task_queue","count":0}));
                                }
                                self.duplex.cancel_all();
                                timing::mark("replacement_received");
                                let replace_utt = value["data"]["utteranceId"]
                                    .as_str()
                                    .filter(|s| !s.is_empty());
                                if self.files.is_empty()
                                    && self.try_handle_instant_action(next, replace_utt)
                                {
                                    return Ok(());
                                }
                                if self.prefs.direct
                                    && (self.prefs.computer || self.prefs.share_text)
                                    && self.files.is_empty()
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
                                return self.offer_replacement(next, !self.files.is_empty());
                            }
                            Some(Request::Quiet) => return self.command(Command::Interrupt),
                            Some(Request::Hangup) => return self.command(Command::Hangup),
                            None if cut => {
                                self.warn(&tr!("app.warn.paused_unclear"));
                                return Ok(());
                            }
                            None => (),
                        }
                        let id = value["data"]["utteranceId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .context(tr!("app.err.missing_utterance_id"))?;
                        if self.live_utterance.as_deref() == Some(id) {
                            return Ok(());
                        }
                        if self.computer_active()
                            && self.live_utterance.is_some()
                            && self.parallel_dispatched_utterance.is_none()
                        {
                            ensure!(
                                self.live_goal.len() + text.len() <= 4096,
                                "{}",
                                tr!("app.err.task_too_long")
                            );
                            self.live_goal.push('\n');
                            self.live_goal.push_str(text);
                        } else {
                            self.live_goal = text.to_owned();
                        }
                        self.live_utterance = Some(id.into());
                        self.live_reply_buf.clear();
                        self.parallel_dispatched_utterance = None;
                        if self.files.is_empty() && self.try_handle_instant_action(text, Some(id)) {
                            return Ok(());
                        }
                        if let Some(extra) = &self.computer_updates {
                            extra.hold();
                        } else if let Some(preview) = self.preview.take() {
                            self.preview = Some(preview.prepare_field(&self.live_goal));
                        }
                        // Parallel Action-First Execution (Skydive-style): immediately kick
                        // off desktop commands at t = 0 ms straight into visual CUA instead
                        // of waiting 3–5s for a blind text router (which has no screenshot
                        // and often refuses with `{"ask":...}`).
                        if self.computer_active()
                            && self.files.is_empty()
                            && !self.pending
                            && !self.busy
                            && self.computer_updates.is_none()
                            && self.prefs.direct
                            && !self.consent.locked()
                        {
                            if let Some(fast) = duplex::fast_local_execute(text, &[]) {
                                self.parallel_dispatched_utterance = Some(id.to_owned());
                                diag::record(
                                    "live.parallel_dispatch",
                                    json!({
                                        "utterance_id": id,
                                        "mode": "fast_app",
                                        "app": fast.app,
                                        "launch": fast.launch,
                                        "goal": diag::preview(&fast.goal, 96),
                                    }),
                                );
                                self.guide_write_reply(
                                    &tr!("ui.guide.reply_ack"),
                                    text,
                                    Some(&tr!("ui.guide.starting_parallel")),
                                    None,
                                );
                                self.plan_with_permission(
                                    decision::Goal::Routed {
                                        app: fast.app,
                                        launch: fast.launch,
                                        text: fast.goal,
                                        observe_only: fast.observe_only,
                                    },
                                    decision::Routing {
                                        only: self.only,
                                        known: self.binding(),
                                        from_file: false,
                                        ..Default::default()
                                    },
                                    self.prefs.controls_call(),
                                );
                            } else if duplex::is_direct_visual_action(text) {
                                self.parallel_dispatched_utterance = Some(id.to_owned());
                                diag::record(
                                    "live.parallel_dispatch",
                                    json!({
                                        "utterance_id": id,
                                        "mode": "direct_visual",
                                        "goal": diag::preview(text, 96),
                                    }),
                                );
                                self.guide_write_reply(
                                    &tr!("ui.guide.reply_ack"),
                                    text,
                                    Some(&tr!("ui.guide.starting_parallel")),
                                    None,
                                );
                                self.plan(
                                    decision::Goal::Text(text.to_owned()),
                                    decision::Routing {
                                        only: self.only,
                                        known: self.binding(),
                                        allow_model: true,
                                        from_file: false,
                                        replacement: false,
                                    },
                                );
                            }
                        }
                    }
                    Some("live.approval.requested") if self.computer_active() => {
                        timing::mark("voice_approval_required");
                        self.withdraw(true, true);
                        self.warn(&tr!("app.warn.approval_required"));
                        return Ok(());
                    }
                    Some("live.interrupted" | "live.transcript.rejected") => {
                        self.preview = None;
                        self.live_utterance = None;
                        self.parallel_dispatched_utterance = None;
                        self.live_goal.clear();
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        if self
                            .computer_updates
                            .as_ref()
                            .is_some_and(computer::Updates::held)
                        {
                            self.withdraw(true, true);
                        }
                    }
                    Some("live.reply.delta") => {
                        if let Some(delta) = value["data"]["delta"].as_str()
                            && !delta.is_empty()
                            && self.live_reply_buf.len() < 2048
                        {
                            self.live_reply_buf.push_str(delta);
                            let buf = self.live_reply_buf.clone();
                            let title = if self.busy || self.computer_updates.is_some() {
                                tr!("ui.guide.reply_ack")
                            } else {
                                tr!("ui.guide.reply_speaking")
                            };
                            self.guide_stream_reply(&title, &buf, None);
                        }
                        return Ok(());
                    }
                    Some("live.reply.done") if value["proposal"].is_string() => {
                        let utt_str = value["utterance"].as_str().unwrap_or_default();
                        if !utt_str.is_empty()
                            && self.parallel_dispatched_utterance.as_deref() == Some(utt_str)
                        {
                            self.parallel_dispatched_utterance = None;
                            let _ = live_call::take_matching(
                                &mut self.live_utterance,
                                &value["utterance"],
                            );
                            self.live_goal.clear();
                            self.live_reply_buf.clear();
                            self.show(json!({"op":"live_plan"}));
                            return Ok(());
                        }
                        let reply_text = value["data"]["text"].as_str();
                        let still_running = self.busy || self.computer_updates.is_some();
                        let done_title = if still_running {
                            tr!("ui.guide.reply_ack")
                        } else {
                            tr!("ui.guide.reply_speaking")
                        };
                        self.guide_finish_stream(
                            &done_title,
                            reply_text,
                            (!still_running).then_some(6),
                        );
                        self.live_reply_buf.clear();
                        if !live_call::take_matching(&mut self.live_utterance, &value["utterance"])
                        {
                            timing::mark("stale_live_reply_dropped");
                            if self.live_utterance.is_none() {
                                self.show(json!({"op":"live_plan"}));
                            }
                            return Ok(());
                        }
                        timing::mark("live_plan_accepted");
                        self.show(json!({"op":"live_plan"}));
                        if let Some(extra) = &self.computer_updates
                            && self.files.is_empty()
                        {
                            let proposal = value["proposal"].as_str().unwrap_or_default();
                            let active_app = self.target.as_ref().map(|t| t.app_name.as_str());
                            if !computer::accepts_update(proposal, active_app) {
                                // Not an amendment of the running task: keep it
                                // running and answer or queue what was said.
                                extra.release();
                                self.live_goal.clear();
                                match computer::interjection(proposal, active_app) {
                                    computer::Interjection::Reply(text) => {
                                        self.guide_write_reply(
                                            &tr!("ui.guide.reply_speaking"),
                                            &text,
                                            None,
                                            Some(8),
                                        );
                                        self.show(json!({"op":"assistant","message":text}));
                                    }
                                    computer::Interjection::Tasks(list) => {
                                        for goal in list {
                                            self.enqueue_task(goal);
                                        }
                                    }
                                    computer::Interjection::NeedsSplit(goal) => {
                                        let (d_epoch, mut rx) = self.duplex.begin();
                                        let emit = self.callback(Lane::Duplex(d_epoch));
                                        let agent = self.agent.clone();
                                        let active_app_owned =
                                            active_app.unwrap_or_default().to_owned();
                                        let active_goal =
                                            self.visual_goal.clone().unwrap_or_default();
                                        tokio::spawn(async move {
                                            let windows = duplex::snapshot_windows_fast().await;
                                            let active_brief = Some(duplex::ActiveTaskBrief {
                                                app: active_app_owned,
                                                goal: active_goal,
                                            });
                                            match duplex::classify_turn(
                                                &agent,
                                                &goal,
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
                                                    "raw": goal,
                                                })),
                                                Err(err) => emit(json!({
                                                    "op": "duplex_mid_turn",
                                                    "ok": false,
                                                    "error": format!("{err:#}"),
                                                    "raw": goal,
                                                })),
                                            }
                                        });
                                    }
                                    computer::Interjection::Ignore => {}
                                }
                                return Ok(());
                            }
                            return extra.accept(&std::mem::take(&mut self.live_goal));
                        }
                        ensure!(
                            !self.pending && !self.busy,
                            "{}",
                            tr!("app.err.active_operation_not_queued")
                        );
                        if !self.files.is_empty() && !(self.armed_fixture && self.fixture_scoped())
                        {
                            self.show(
                                json!({"op":"status","message":tr!("app.status.test_call_reply")}),
                            );
                            return Ok(());
                        }
                        let proposal = value["proposal"]
                            .as_str()
                            .context(tr!("app.err.live_call_no_decision"))?
                            .to_owned();
                        let input = if self.computer_active() {
                            decision::Goal::VisualCall {
                                text: std::mem::take(&mut self.live_goal),
                                route: proposal,
                            }
                        } else {
                            decision::Goal::Live(proposal)
                        };
                        self.plan(
                            input,
                            decision::Routing {
                                only: self.only,
                                known: self.binding(),
                                from_file: !self.files.is_empty(),
                                ..Default::default()
                            },
                        );
                        return Ok(());
                    }
                    Some("live.reply.done") => {
                        let cancelled = value["data"]["cancelled"] == true;
                        if cancelled {
                            self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        } else {
                            let reply_text = value["data"]["text"].as_str();
                            let still_running = self.busy || self.computer_updates.is_some();
                            self.guide_finish_stream(
                                &tr!("ui.guide.reply_speaking"),
                                reply_text,
                                (!still_running).then_some(6),
                            );
                            self.live_reply_buf.clear();
                        }
                    }
                    _ => (),
                }
            }
            "live" if self.remote => match value["event"].as_str() {
                Some("live.transcript.done") => {
                    self.live_reply_buf.clear();
                }
                Some("live.interrupted" | "live.transcript.rejected") => {
                    self.guide_clear(guidekit::presentation::CancelReason::Stop);
                }
                Some("live.reply.delta") => {
                    if let Some(delta) = value["data"]["delta"].as_str()
                        && !delta.is_empty()
                        && self.live_reply_buf.len() < 2048
                    {
                        self.live_reply_buf.push_str(delta);
                        let buf = self.live_reply_buf.clone();
                        self.guide_stream_reply(&tr!("ui.guide.reply_speaking"), &buf, None);
                    }
                }
                Some("live.reply.done") => {
                    if value["data"]["cancelled"] == true {
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                    } else {
                        let reply_text = value["data"]["text"].as_str();
                        self.guide_finish_stream(
                            &tr!("ui.guide.reply_speaking"),
                            reply_text,
                            Some(6),
                        );
                        self.live_reply_buf.clear();
                    }
                }
                _ => (),
            },
            "bound" => {
                self.bound = true;
                self.busy = false;
                self.show(value);
                if let Some((cmd, caption)) = self.queued.take() {
                    self.submit_window(cmd, &caption)?;
                }
                return Ok(());
            }
            "lost" => {
                self.reset();
            }
            "result" => {
                if value["pending"] == true && std::mem::take(&mut self.run_direct) {
                    ensure!(
                        self.bound && self.session.is_some(),
                        "{}",
                        tr!("app.err.permission_released")
                    );
                    timing::mark("direct_admitted");
                    self.show(json!({"op":"direct","message":value["message"]}));
                    return self
                        .submit_window(Intent::Confirm, &tr!("app.window.authorized_action"));
                }
                self.run_direct = false;
                self.executing = false;
                self.pending = value["pending"] == true;
                if value["pending"] == true {
                    self.review_id += 1;
                    value["review_id"] = json!(self.review_id);
                    timing::mark("preview_ready")
                }
                if value["verified"] == true {
                    timing::mark("readback_verified")
                }
                self.restore_panel();
                self.busy = false;
                self.clear();
                if value["pending"] != true
                    && value["unbound"] != true
                    && value["warning"] != true
                    && value["mutated"] == true
                    && let Some(t) = self.target.clone()
                {
                    let fallback = tr!("app.window.fallback_name");
                    let summary = value["message"].as_str().unwrap_or(&fallback).to_owned();
                    self.journal.record(t, summary, 1);
                }
                value["can_undo"] = json!(self.journal.can_undo_for(self.only));
                if let Some(overlay) = value.get("overlay") {
                    let grid = overlay["grid"] == true;
                    let rect = serde_json::from_value(overlay["rect"].clone())?;
                    self.overlay.evaluate_script(&format!("hint({grid})"))?;
                    platform::overlay(&self.guide, Some(rect));
                    self.hide =
                        Some(Instant::now() + Duration::from_secs(if grid { 30 } else { 5 }));
                }
            }
            "ended" => {
                self.preview = None;
                // The built-in engine could not open any audio path on this
                // network (typically UDP blocked). Fall back once to the
                // browser engine, remember it, and redial without a dead end.
                let fallback = self.voice_kind == "rtc"
                    && value["rtc_unreachable"] == true
                    && self.prefs.media == preferences::Media::Rust;
                if self.voice_kind == "rtc" {
                    self.live_goal.clear();
                    self.armed_fixture = false;
                    if self
                        .computer_updates
                        .as_ref()
                        .is_some_and(computer::Updates::held)
                    {
                        self.withdraw(true, true);
                    }
                }
                self.desktop_events = None;
                self.live_utterance = None;
                self.cut_early = false;
                self.voice_kind = "";
                self.voice = None;
                self.remote = false;
                if fallback {
                    diag::record("rtc.fallback_desktop", json!({"from": "rust"}));
                    self.prefs.media = preferences::Media::Desktop;
                    if let Err(e) = self.prefs.store() {
                        diag::record("prefs.store_failed", json!({"error": format!("{e:#}")}));
                    }
                    value["error"] = Value::Null;
                    self.show(value);
                    self.show(
                        json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs}),
                    );
                    self.show(
                        json!({"op":"status","message":tr!("app.status.rtc_fallback_desktop")}),
                    );
                    return self.dial(self.device.clone(), None);
                }
            }
            "duplex_mid_turn" => {
                if let Lane::Duplex(id) = lane {
                    self.duplex.finish(id);
                }
                let raw = value["raw"].as_str().unwrap_or_default().to_owned();
                if value["ok"] != true {
                    // Never lose what the user said: queue it and let the normal
                    // planner decide once the current task is done.
                    diag::record(
                        "duplex.fallback_enqueue",
                        json!({"error": diag::preview(value["error"].as_str().unwrap_or_default(), 140)}),
                    );
                    if !duplex::is_pure_breath_filler(&raw) {
                        self.enqueue_task(raw);
                        self.drain_task_queue();
                    }
                    return Ok(());
                }
                let Ok(cls) =
                    serde_json::from_value::<duplex::TurnDecision>(value["decision"].clone())
                else {
                    return Ok(());
                };
                if cls.has_mixed_reminder() {
                    self.handle_schedule_intent(cls, &raw);
                    return Ok(());
                }
                match cls.kind {
                    duplex::DuplexKind::Ignore => {
                        self.show(json!({
                            "op": "status",
                            "transient": true,
                            "message": tr!("app.duplex.ignored_side_talk"),
                        }));
                    }
                    duplex::DuplexKind::Reply => {
                        let msg = if cls.reply.is_empty() {
                            cls.goal
                        } else {
                            cls.reply
                        };
                        if !msg.is_empty() {
                            self.guide_write_reply(
                                &tr!("ui.guide.reply_speaking"),
                                &msg,
                                None,
                                Some(8),
                            );
                            self.show(json!({"op":"assistant","message":msg}));
                        }
                    }
                    duplex::DuplexKind::ScreenWrite => {
                        let text = if !cls.goal.is_empty() {
                            cls.goal
                        } else if !cls.reply.is_empty() {
                            cls.reply
                        } else {
                            self.last_screen_note
                                .clone()
                                .or_else(duplex::last_screen_note)
                                .unwrap_or(raw)
                        };
                        if !text.trim().is_empty() {
                            self.guide_handwrite_screen_note(&text, 20);
                            self.show(json!({
                                "op": "assistant",
                                "message": tr!("ui.guide.screen_handwritten", text = text),
                            }));
                        }
                    }
                    duplex::DuplexKind::ClearScreen => {
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        self.show(json!({
                            "op": "assistant",
                            "message": tr!("ui.guide.screen_cleared"),
                        }));
                    }
                    duplex::DuplexKind::CloseApp => {
                        let app_query = if !cls.app.is_empty() {
                            cls.app
                        } else if !cls.goal.is_empty() {
                            cls.goal
                        } else {
                            raw
                        };
                        if self.files.is_empty() && !self.consent.locked() {
                            self.run_close_app(app_query);
                        }
                    }
                    duplex::DuplexKind::Stop => {
                        self.withdraw(false, true);
                    }
                    duplex::DuplexKind::Hangup => {
                        let raw_utt = value["raw"].as_str().unwrap_or_default();
                        // Guard against the LLM router confusing an external app close
                        // request with hanging up the DCC Buddy voice call.
                        if self.files.is_empty() && self.try_handle_instant_action(raw_utt, None) {
                            return Ok(());
                        }
                        self.command(Command::Hangup)?;
                        return Ok(());
                    }
                    duplex::DuplexKind::Undo => {
                        self.withdraw(false, false);
                        let followup = (!cls.goal.is_empty()).then_some(cls.goal);
                        self.trigger_undo(cls.undo_steps.max(1), followup)?;
                    }
                    duplex::DuplexKind::Amend => {
                        let addition = if cls.goal.is_empty() {
                            value["raw"].as_str().unwrap_or_default().to_owned()
                        } else {
                            cls.goal
                        };
                        if let Some(extra) = &self.computer_updates
                            && !addition.trim().is_empty()
                        {
                            let _ = extra.add(&addition);
                            timing::mark("visual_goal_updated");
                            self.show(json!({
                                "op": "computer_status",
                                "message": tr!("app.duplex.merged_addition", addition = diag::preview(&addition, 42)),
                            }));
                        } else if !addition.trim().is_empty() {
                            // The task it amended already finished; run it next.
                            self.enqueue_task(addition);
                            self.drain_task_queue();
                        }
                    }
                    duplex::DuplexKind::Enqueue | duplex::DuplexKind::Execute => {
                        if !cls.tasks.is_empty() {
                            for item in cls.tasks {
                                self.enqueue_task(item);
                            }
                        } else {
                            let new_goal = if cls.goal.is_empty() {
                                value["raw"].as_str().unwrap_or_default().to_owned()
                            } else {
                                cls.goal
                            };
                            if cls.app.is_empty()
                                && self.files.is_empty()
                                && self.try_handle_instant_action(&new_goal, None)
                            {
                                return Ok(());
                            }
                            let app = (!cls.app.is_empty()).then_some(cls.app);
                            self.enqueue_routed_task(new_goal, app, cls.launch, cls.observe_only);
                        }
                        self.drain_task_queue();
                    }
                    duplex::DuplexKind::Schedule => {
                        self.handle_schedule_intent(cls, &raw);
                    }
                    duplex::DuplexKind::SwitchTask => {
                        let new_goal = if cls.goal.is_empty() {
                            value["raw"].as_str().unwrap_or_default().to_owned()
                        } else {
                            cls.goal
                        };
                        if !new_goal.trim().is_empty() {
                            self.revoke_for_replacement(false);
                            timing::mark("replacement_received");
                            if self.prefs.direct && (self.prefs.computer || self.prefs.share_text) {
                                let routing = decision::Routing {
                                    known: None,
                                    only: self.only,
                                    allow_model: !self.consent.locked(),
                                    from_file: false,
                                    replacement: false,
                                };
                                self.plan_with_permission(
                                    switch_task_goal(
                                        new_goal,
                                        cls.app,
                                        cls.launch,
                                        cls.observe_only,
                                    ),
                                    routing,
                                    self.prefs.computer,
                                );
                            } else {
                                return self.offer_replacement(&new_goal, false);
                            }
                        }
                    }
                }
                return Ok(());
            }
            "undo_done" => {
                self.undo_cancel = None;
                self.busy = false;
                if let (Some(pid), Some(window), Some(entry_id), Some(applied)) = (
                    value["target_pid"].as_u64(),
                    value["target_window"].as_u64(),
                    value["entry_id"].as_u64(),
                    value["applied_steps"].as_u64(),
                ) && applied > 0
                {
                    self.journal
                        .consume_applied((pid as u32, window), entry_id, applied as usize);
                }
                let ok = value["ok"] == true;
                let cancelled = value["cancelled"] == true;
                let fallback = tr!("app.rollback.default_done");
                let msg = value["message"].as_str().unwrap_or(&fallback).to_owned();
                let followup = value["followup"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.show(json!({
                    "op": if ok { "result" } else { "plan_failed" },
                    "message": msg,
                    "unbound": true,
                    "undone": ok,
                    "can_undo": self.journal.can_undo_for(self.only),
                }));
                if ok
                    && !cancelled
                    && let Some(next_goal) = followup
                {
                    return self.submit(&next_goal, false);
                }
                return Ok(());
            }
            "partial" | "rtc_caption" => {
                if op == "rtc_caption" {
                    if !self.remote || !self.computer_active() || self.voice_kind != "rtc" {
                        return Ok(());
                    }
                    timing::mark("rtc_caption_received");
                }
                if !self.cut_early
                    && (self.busy
                        || self.pending
                        || self.consent.waiting()
                        || self.live_utterance.is_some())
                    && value["text"].as_str().is_some_and(interruption::early)
                {
                    if self.visual_goal.is_none() && self.live_utterance.is_some() {
                        self.visual_goal = Some(self.live_goal.clone());
                    }
                    self.cut_early = true;
                    self.withdraw(true, true);
                    return Ok(());
                }
                // Speculative speech-overlap pre-warm: while the user is still
                // speaking (>= 4 chars), warm the CueMesh session and start
                // speculative target frame capture in parallel so handoff cost
                // is already paid before endpointing finishes.
                if op == "partial"
                    && !self.busy
                    && !self.pending
                    && !self.remote
                    && !self.consent.waiting()
                    && !self.consent.locked()
                    && self.files.is_empty()
                    && value["text"]
                        .as_str()
                        .is_some_and(|t| t.trim().chars().count() >= 4)
                    && self
                        .partial_warmed_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(6))
                {
                    self.partial_warmed_at = Some(Instant::now());
                    if self.prefs.computer || self.prefs.share_text {
                        self.agent.warm_in_background();
                    }
                    if self.prefs.computer
                        && self.preview.is_none()
                        && self.session.is_none()
                        && let Some(binding) = self.only.or(self.prior)
                    {
                        timing::mark("partial_speculative_prewarm");
                        self.preview = Some(computer::Preview::begin_speculative(
                            binding,
                            self.callback(Lane::View),
                        ));
                    }
                }
            }
            "final" => {
                timing::mark("asr_final");
                let text = value["text"].as_str().unwrap_or_default();
                if self.consent.waiting()
                    && value["file"] != true
                    && interruption::parse(text).is_none()
                    && !matches!(intent::parse(text), Some(Intent::Stop | Intent::Cancel))
                {
                    return Ok(());
                }
                return self.submit_input(
                    text,
                    value["file"] == true,
                    value["audio"].as_str().map(str::to_owned),
                    true,
                );
            }
            _ => (),
        }
        self.show(value);
        Ok(())
    }
}
