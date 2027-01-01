//! CueMesh background schedule intent handling and SSE event stream listener.

use super::*;

impl App {
    pub(crate) fn handle_schedule_intent(&mut self, cls: duplex::TurnDecision, raw: &str) {
        if self.consent.locked() {
            self.warn(&tr!("app.schedule.offline"));
            return;
        }
        if cls.has_mixed_reminder() {
            let reminder = duplex::TurnDecision {
                kind: duplex::DuplexKind::Schedule,
                schedule: cls.schedule,
                ..Default::default()
            };
            self.handle_schedule_intent(reminder, raw);
            if cls.tasks.is_empty() {
                let app = (!cls.app.is_empty()).then_some(cls.app);
                self.enqueue_routed_task(cls.goal, app, cls.launch, cls.observe_only);
            } else {
                for goal in cls.tasks {
                    self.enqueue_routed_task(goal, None, false, cls.observe_only);
                }
            }
            self.drain_task_queue();
            return;
        }
        let intent = cls.schedule.unwrap_or_default();
        match intent.op.as_str() {
            "list" => {
                let pending: Vec<&dcc_skydive::cuemesh::ScheduleItem> = self
                    .schedules
                    .iter()
                    .filter(|s| s.enabled && s.status == "pending")
                    .collect();
                let msg = if pending.is_empty() {
                    tr!("app.schedule.list_empty")
                } else {
                    let items = pending
                        .iter()
                        .take(4)
                        .map(|s| s.title.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ");
                    tr!(
                        "app.schedule.list_header",
                        count = pending.len(),
                        items = items
                    )
                };
                self.show(json!({"op":"assistant","message":msg}));
            }
            "cancel" => {
                let needle = intent.cancel_query.trim().to_ascii_lowercase();
                let target = self
                    .schedules
                    .iter()
                    .find(|s| {
                        s.enabled
                            && s.status == "pending"
                            && !needle.is_empty()
                            && (s.title.to_ascii_lowercase().contains(&needle)
                                || s.prompt.to_ascii_lowercase().contains(&needle))
                    })
                    .or_else(|| {
                        self.schedules
                            .iter()
                            .find(|s| s.enabled && s.status == "pending")
                    })
                    .cloned();
                if let Some(item) = target {
                    let host = self.agent.host.clone();
                    let emit = self.callback(Lane::Schedule);
                    let confirm_msg = tr!("app.schedule.cancelled", title = item.title);
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            client.delete_schedule(&item.id).await?;
                            let items = client.list_schedules().await.ok();
                            Ok::<_, anyhow::Error>(items)
                        }
                        .await;
                        match result {
                            Ok(Some(items)) => {
                                emit(json!({"op":"schedule_snapshot","items":items}));
                                emit(json!({"op":"assistant","message":confirm_msg}));
                            }
                            Ok(None) => {
                                emit(json!({"op":"schedule_cancelled","id":item.id}));
                                emit(json!({"op":"assistant","message":confirm_msg}));
                            }
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": tr!("app.schedule.cancel_failed", error = format!("{err:#}")),
                            })),
                        }
                    });
                } else {
                    self.show(json!({"op":"assistant","message":tr!("app.schedule.not_found")}));
                }
            }
            _ => {
                let prompt = if intent.prompt.trim().is_empty() {
                    if cls.goal.trim().is_empty() {
                        raw.to_owned()
                    } else {
                        cls.goal
                    }
                } else {
                    intent.prompt
                };
                let kind = if intent.kind == "execute" {
                    "execute".to_string()
                } else {
                    "remind".to_string()
                };
                let title =
                    (!intent.title.trim().is_empty()).then(|| intent.title.trim().to_string());
                let target_app = (!intent.target_app.trim().is_empty())
                    .then(|| intent.target_app.trim().to_string())
                    .or_else(|| (!cls.app.is_empty()).then_some(cls.app));
                let req = dcc_skydive::cuemesh::CreateScheduleRequest {
                    title: title.clone(),
                    kind: Some(kind.clone()),
                    prompt: prompt.clone(),
                    target_app,
                    requires_confirm: Some(
                        kind == "execute" || intent.requires_confirm.unwrap_or(false),
                    ),
                    delay_seconds: intent.delay_seconds,
                    run_at: None,
                    cron: intent.cron.filter(|s| !s.trim().is_empty()),
                    one_shot: None,
                };
                let host = self.agent.host.clone();
                let emit = self.callback(Lane::Schedule);
                let display_title =
                    title.unwrap_or_else(|| prompt.chars().take(28).collect::<String>());
                let delay = intent.delay_seconds;
                let confirm_msg = match delay {
                    Some(sec) if sec >= 60 && sec % 60 == 0 => {
                        tr!(
                            "app.schedule.created_in",
                            minutes = sec / 60,
                            title = display_title
                        )
                    }
                    Some(sec) => {
                        tr!(
                            "app.schedule.created_sec",
                            seconds = sec,
                            title = display_title
                        )
                    }
                    None => tr!("app.schedule.created", title = display_title),
                };
                tokio::spawn(async move {
                    let result = async {
                        let client = host.connect().await?;
                        let created = client.create_schedule(&req).await?;
                        Ok::<_, anyhow::Error>(created)
                    }
                    .await;
                    match result {
                        Ok(created) => {
                            emit(json!({"op":"schedule_created","schedule":created}));
                            emit(json!({"op":"assistant","message":confirm_msg}));
                        }
                        Err(err) => emit(json!({
                            "op": "warning",
                            "message": tr!("app.schedule.create_failed", error = format!("{err:#}")),
                        })),
                    }
                });
            }
        }
    }
    pub(crate) fn start_schedule_listener(&mut self) {
        if self.schedule_listener_started || self.consent.locked() || !self.files.is_empty() {
            return;
        }
        self.schedule_listener_started = true;
        let host = self.agent.host.clone();
        let emit = self.callback(Lane::Schedule);
        let stagger = self.prefs.computer || self.prefs.controls_call() || self.prefs.share_text;
        tokio::spawn(async move {
            if stagger {
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
            let mut backoff_secs = 2u64;
            loop {
                let connected = match host.connect().await {
                    Ok(client) => client,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                        backoff_secs = (backoff_secs * 2).min(10);
                        continue;
                    }
                };
                let mut resp = match connected.open_schedule_events().await {
                    Ok(resp) => {
                        backoff_secs = 2;
                        resp
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                        backoff_secs = (backoff_secs * 2).min(10);
                        continue;
                    }
                };
                let mut sse = decision::SseBuffer::default();
                loop {
                    let chunk = match resp.chunk().await {
                        Ok(Some(bytes)) => bytes,
                        Ok(None) | Err(_) => break,
                    };
                    for (event_name, raw) in sse.push(&chunk) {
                        if let Some(msg) = parse_schedule_sse_event(&event_name, &raw) {
                            emit(msg);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(10);
            }
        });
    }
}

pub(crate) fn schedule_alert(
    item: dcc_skydive::cuemesh::ScheduleItem,
    pending: &mut std::collections::HashMap<String, dcc_skydive::cuemesh::ScheduleItem>,
) -> Value {
    // A legacy false flag carries no user grant. Only ScheduleConfirm can queue work.
    let needs_confirm = item.kind == "execute";
    let message = if needs_confirm {
        let message = tr!("app.schedule.fired_confirm", title = item.title);
        pending.insert(item.id.clone(), item.clone());
        message
    } else {
        tr!("app.schedule.fired_remind", text = item.prompt)
    };
    json!({
        "op": "schedule_fired",
        "item": item,
        "needs_confirm": needs_confirm,
        "message": message,
    })
}

pub(crate) fn parse_schedule_sse_event(event_name: &str, raw: &str) -> Option<Value> {
    let payload = serde_json::from_str::<Value>(raw).ok()?;
    match event_name {
        "schedule.snapshot" => Some(json!({
            "op": "schedule_snapshot",
            "items": payload["schedules"].clone(),
        })),
        "schedule.created" => Some(json!({
            "op": "schedule_created",
            "schedule": payload["schedule"].clone(),
        })),
        "schedule.cancelled" => Some(json!({
            "op": "schedule_cancelled",
            "id": payload["id"].clone(),
        })),
        "schedule.fired" => Some(json!({
            "op": "schedule_fired",
            "schedule": payload["schedule"].clone(),
        })),
        _ => None,
    }
}
