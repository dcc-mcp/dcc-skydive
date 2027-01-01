//! GuideKit desktop overlay presenters, instant local desktop shortcuts,
//! and execution-island docking for `App`.

use super::*;

/// Filter out raw JSON / route envelopes so GuideKit's on-screen `Mark::Reply`
/// card only ever writes clean human-readable replies.
pub(crate) fn guide_readable_text(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.starts_with("```")
        || trimmed.contains("\"permission_mode\"")
        || trimmed.contains("\"ready\":true")
    {
        return None;
    }
    Some(trimmed)
}

impl App {
    pub(crate) fn ensure_desktop_guide(&mut self) -> Option<&guide_overlay::DesktopGuideWriter> {
        if self.desktop_guide.is_none() {
            self.desktop_guide = guide_overlay::shared_desktop_writer();
        }
        self.desktop_guide.as_ref()
    }
    pub(crate) fn guide_write_action_note(&mut self, title: &str, body: &str, ttl_secs: u64) {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.write_screen_note(title, trimmed);
            let until = Instant::now() + Duration::from_secs(ttl_secs);
            self.screen_note_until = Some(until);
            self.desktop_guide_clear_at = Some(until);
        }
    }
    pub(crate) fn screen_note_active(&self) -> bool {
        self.screen_note_until
            .is_some_and(|until| Instant::now() < until)
    }
    pub(crate) fn guide_handwrite_screen_note(&mut self, text: &str, ttl_secs: u64) {
        duplex::remember_screen_note(text);
        self.last_screen_note = Some(text.to_owned());
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.handwrite_on_screen(text);
            let until = Instant::now() + Duration::from_secs(ttl_secs);
            self.screen_note_until = Some(until);
            self.desktop_guide_clear_at = Some(until);
        }
    }
    pub(crate) fn run_close_app(&mut self, app_query: String) {
        let target_key = decision::process(&app_query);
        if self
            .target
            .as_ref()
            .is_some_and(|t| decision::process(&t.app_name) == target_key)
            && (self.busy || self.computer_updates.is_some())
        {
            self.withdraw(true, false);
        }
        self.guide_write_reply(
            &tr!("ui.guide.reply_ack"),
            &tr!("ui.guide.closing_app", app = app_query),
            None,
            Some(6),
        );
        let emit = self.callback(Lane::Schedule);
        let query_owned = app_query;
        tokio::spawn(async move {
            match cua::close_app_windows(&query_owned).await {
                Ok(outcome) if outcome.closed == 0 && outcome.remaining == 0 => {
                    emit(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.close_app_not_running", app = query_owned),
                    }));
                }
                Ok(outcome) if outcome.remaining == 0 => {
                    emit(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.closed_app", app = outcome.app_name),
                    }));
                }
                Ok(outcome) => {
                    emit(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.close_app_prompt", app = outcome.app_name),
                    }));
                }
                Err(err) => {
                    emit(json!({
                        "op": "warning",
                        "message": tr!("ui.guide.close_app_failed", app = query_owned, error = format!("{err:#}")),
                    }));
                }
            }
        });
    }
    pub(crate) fn guide_write_reply(
        &mut self,
        title: &str,
        body: &str,
        status: Option<&str>,
        ttl_secs: Option<u64>,
    ) {
        if self.screen_note_active() {
            return;
        }
        let Some(clean) = guide_readable_text(body) else {
            if let Some(st) = status.and_then(guide_readable_text) {
                self.guide_update_status(title, st);
            }
            return;
        };
        let clean = clean.to_owned();
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.write_reply(title, &clean, status);
            self.desktop_guide_clear_at = ttl_secs.map(|s| Instant::now() + Duration::from_secs(s));
        }
    }
    pub(crate) fn guide_stream_reply(&mut self, title: &str, body: &str, status: Option<&str>) {
        if self.screen_note_active() {
            return;
        }
        let Some(clean) = guide_readable_text(body) else {
            return;
        };
        let clean = clean.to_owned();
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.stream_reply(title, &clean, status);
            self.desktop_guide_clear_at = None;
        }
    }
    pub(crate) fn guide_update_status(&mut self, title: &str, status: &str) {
        if self.screen_note_active() {
            return;
        }
        let Some(clean) = guide_readable_text(status) else {
            return;
        };
        let clean = clean.to_owned();
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.update_status(title, &clean);
            self.desktop_guide_clear_at = None;
        }
    }
    pub(crate) fn guide_finish_stream(
        &mut self,
        title: &str,
        final_text: Option<&str>,
        ttl_secs: Option<u64>,
    ) {
        if self.screen_note_active() {
            return;
        }
        let clean = final_text.and_then(guide_readable_text).map(str::to_owned);
        if let Some(writer) = self.desktop_guide.as_ref() {
            writer.finish_stream(title, clean.as_deref());
            self.desktop_guide_clear_at = ttl_secs.map(|s| Instant::now() + Duration::from_secs(s));
        } else if let Some(text) = clean {
            self.guide_write_reply(title, &text, None, ttl_secs);
        }
    }
    pub(crate) fn guide_clear(&mut self, reason: guidekit::presentation::CancelReason) {
        self.desktop_guide_clear_at = None;
        self.screen_note_until = None;
        self.live_reply_buf.clear();
        if let Some(writer) = self.desktop_guide.as_ref() {
            writer.clear(reason);
        }
    }
    /// Skydive-style `< 10 ms` local fast-path for instant desktop actions that
    /// should never wait 5–25s on CueMesh/LLM turns or freeze a running task:
    /// 1. Explicit on-screen handwriting / clear ink (`"手写 DCC MCP"`, `"手写的那种"`,
    ///    `"把 DCC MCP 写在屏幕上"`, `"擦掉"`) -> 60fps GuideKit GPU ink overlay
    /// 2. Explicit close/quit ANY desktop app (`"关闭 Discord"`, `"关闭飞书"`,
    ///    `"关闭 Slack"`, `"退出 Maya"`) -> universal native `WM_CLOSE`
    /// 3. Mid-turn parallel launch of another app (`"打开 Maya"` while Blender is busy)
    ///    or instant mid-turn enqueue for a multi-step task on another app.
    pub(crate) fn try_handle_instant_action(
        &mut self,
        text: &str,
        utterance_id: Option<&str>,
    ) -> bool {
        // 1a. Clear on-screen GuideKit ink/note ("擦掉", "清屏").
        if (self.screen_note_active() || self.desktop_guide_clear_at.is_some())
            && duplex::is_clear_screen_ink(text)
        {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            self.guide_clear(guidekit::presentation::CancelReason::Stop);
            self.show(json!({
                "op": "assistant",
                "message": tr!("ui.guide.screen_cleared"),
            }));
            return true;
        }
        // 1b. Follow-up handwriting style request ("呃,手写的那种", "改成手写").
        if duplex::is_handwrite_followup(text)
            && let Some(prev) = self.last_screen_note.clone()
        {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            diag::record(
                "live.screen_handwrite_followup",
                json!({
                    "utterance_id": utterance_id,
                    "text": diag::preview(&prev, 80),
                }),
            );
            self.guide_handwrite_screen_note(&prev, 18);
            self.show(json!({
                "op": "assistant",
                "message": tr!("ui.guide.screen_handwritten", text = prev),
            }));
            return true;
        }
        // 1c. On-screen handwriting via GuideKit 60fps GPU ink overlay (works during active tasks!).
        if let Some(req) = duplex::parse_screen_write_request(text) {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            diag::record(
                "live.screen_write",
                json!({
                    "utterance_id": utterance_id,
                    "handwrite": req.handwrite,
                    "text": diag::preview(&req.text, 80),
                }),
            );
            self.last_screen_note = Some(req.text.clone());
            self.guide_handwrite_screen_note(&req.text, 18);
            self.show(json!({
                "op": "assistant",
                "message": tr!("ui.guide.screen_handwritten", text = req.text),
            }));
            return true;
        }
        if !self.files.is_empty() || self.consent.locked() {
            return false;
        }
        // 2. Universal native fast close (`WM_CLOSE` / `osascript`, including minimized apps!)
        // without redundant AI V-ask confirmation.
        if let Some(app_query) = duplex::parse_close_app(text) {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            self.run_close_app(app_query);
            return true;
        }
        // 3. Mid-turn parallel background launch or instant enqueue for a DIFFERENT app
        // without calling `extra.hold()` or stalling the running task.
        if self.busy
            && self.prefs.direct
            && (self.prefs.computer || self.computer_active())
            && !self.pending
            && let Some(fast) = duplex::fast_local_execute(text, &[])
            && !fast.app.is_empty()
        {
            let active_proc = self
                .target
                .as_ref()
                .map(|t| decision::process(&t.app_name))
                .unwrap_or_default();
            let req_proc = decision::process(&fast.app);
            if !req_proc.is_empty() && req_proc != active_proc {
                if let Some(id) = utterance_id {
                    self.parallel_dispatched_utterance = Some(id.to_owned());
                }
                if fast.launch && duplex::is_pure_launch_goal(&fast.goal, &fast.app) {
                    let app_label = fast.app.clone();
                    self.guide_write_reply(
                        &tr!("ui.guide.reply_ack"),
                        &tr!("ui.guide.launching_bg", app = app_label),
                        None,
                        Some(6),
                    );
                    let emit = self.callback(Lane::Schedule);
                    let host = self.agent.host.clone();
                    tokio::spawn(async move {
                        match cua::launch_app_detached(&app_label).await {
                            Ok((resolved, _pid)) => {
                                host.register_launched_app_in_background(
                                    resolved.clone(),
                                    Some(app_label.clone()),
                                );
                                emit(json!({
                                    "op": "assistant",
                                    "message": tr!("ui.guide.launched_bg", app = resolved),
                                }));
                            }
                            Err(err) => {
                                emit(json!({
                                    "op": "warning",
                                    "message": tr!("ui.guide.launch_bg_failed", app = app_label, error = format!("{err:#}")),
                                }));
                            }
                        }
                    });
                    return true;
                }
                self.enqueue_routed_task(fast.goal, Some(fast.app), fast.launch, fast.observe_only);
                return true;
            }
        }
        false
    }
    pub(crate) fn enter_exec_island(&mut self) {
        if self.exec_docked {
            return;
        }
        self.saved_panel_pos = panel_position::dock_top_center(&self.panel);
        let allow_hud_capture = std::env::var("DCC_BUDDY_HUD_ALLOW_CAPTURE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        if !allow_hud_capture {
            platform::set_capture_excluded(&self.panel, true);
        }
        self.exec_docked = true;
        if !self.yielded && !self.hidden_for_input {
            platform::rejoin_topmost(&self.panel);
        }
        self.show(json!({"op":"exec_island","active":true}));
    }
    pub(crate) fn exit_exec_island(&mut self) {
        if !self.exec_docked {
            return;
        }
        self.exec_docked = false;
        platform::set_capture_excluded(&self.panel, false);
        if let Some(prev) = self.saved_panel_pos.take() {
            self.panel.set_outer_position(prev);
            place_on_screen(&self.panel, false);
        }
        self.show(json!({"op":"exec_island","active":false}));
    }
}
