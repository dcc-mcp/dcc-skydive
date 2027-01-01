//! Target window selection, fast routing, and newly launched window/tray waiting.

use super::*;

impl Turn<'_> {
    pub(super) async fn think(&mut self, prompt: &str, frame: Option<&str>) -> Result<String> {
        running(self.mode)?;
        if self.audio
            && let Some(data) = frame
        {
            let c = self.agent.host.connect().await?;
            return tokio::select! {
                biased;
                _=self.mode.changed()=>bail!("{}", tr!("computer.audio_wait_stopped")),
                reply=self.agent.audio_session.turn(&c,&self.agent.choice,prompt,self.opening_wave.take(),Some(data))=>reply
            };
        }
        decision::ask(self.agent, prompt, frame, self.mode, self.emit).await
    }
    pub(super) async fn think_step(
        &mut self,
        prompt: &str,
        frame: Option<&str>,
        lane: usize,
    ) -> Result<String> {
        running(self.mode)?;
        if self.audio
            && let Some(data) = frame
        {
            return self.think(prompt, Some(data)).await;
        }
        decision::ask_stream_lane(
            self.agent,
            prompt,
            frame,
            self.mode,
            self.emit,
            decision::planning_context("plan_only"),
            lane,
            Some(|line: &str| compact::parse_plan_bounded(line).is_ok()),
        )
        .await
    }
    pub(super) async fn select(&mut self, input: Goal, routing: Routing) -> Result<SelectRoute> {
        let mut windows_prefetched: Option<Vec<Target>> = None;
        let may_clarify = matches!(input, Goal::Text(_))
            && routing.allow_model
            && routing.known.is_none()
            && !routing.from_file
            && !routing.replacement
            && self.agent.host.desktop.is_none()
            && !crate::host::local_only();
        let mut dest = match input {
            // Already classified by the mid-turn duplex router: skip a second
            // 8-20s LLM classification call when draining the task queue.
            Goal::Routed {
                app,
                launch,
                text,
                observe_only,
            } => {
                self.goal = text.clone();
                self.observe_only = observe_only;
                Destination {
                    controls: Vec::new(),
                    edit: None,
                    app,
                    launch,
                    goal: text,
                    ask: String::new(),
                    mode: String::new(),
                    tasks: Vec::new(),
                }
            }
            // On an explicitly scoped window, audio and first observation
            // share one model turn. Never send that same clip again.
            Goal::Audio { wave, transcript } if routing.only.is_some() => {
                self.goal = transcript;
                self.opening_wave = Some(wave);
                Destination {
                    controls: Vec::new(),
                    edit: None,
                    app: String::new(),
                    launch: false,
                    goal: self.goal.clone(),
                    ask: String::new(),
                    mode: String::new(),
                    tasks: Vec::new(),
                }
            }
            Goal::Audio { wave, .. } => {
                let c = self.agent.host.connect().await?;
                let result = tokio::select! {
                    biased;
                    _=self.mode.changed()=>bail!("{}", tr!("computer.audio_listen_stopped")),
                    r=self.agent.audio_session.turn(&c,&self.agent.choice,ROUTE,Some(wave),None)=>r?,
                };
                let desired: Destination = parse(&result)?;
                self.goal = desired.goal.clone();
                desired
            }
            Goal::VisualCall { text, route } => {
                match parse::<Destination>(&route) {
                    Ok(dest) => {
                        if !dest.tasks.is_empty() {
                            let mut items: Vec<String> = dest
                                .tasks
                                .into_iter()
                                .filter_map(QueuedItem::into_task)
                                .collect();
                            if !items.is_empty() {
                                let first = items.remove(0);
                                if !items.is_empty() {
                                    (self.emit)(json!({"op":"enqueue_tasks","tasks":items}));
                                }
                                let existing =
                                    cua::matching_windows(None).await.unwrap_or_default();
                                let classified = crate::duplex::classify_turn(
                                    self.agent, &first, &existing, None, None, self.mode, self.emit,
                                )
                                .await?;
                                self.goal = if classified.goal.is_empty() {
                                    first
                                } else {
                                    classified.goal
                                };
                                windows_prefetched = Some(existing);
                                Destination {
                                    controls: Vec::new(),
                                    edit: None,
                                    app: classified.app,
                                    launch: classified.launch,
                                    goal: self.goal.clone(),
                                    ask: String::new(),
                                    mode: String::new(),
                                    tasks: Vec::new(),
                                }
                            } else {
                                ensure!(
                                    !dest.goal.trim().is_empty() || !dest.ask.is_empty(),
                                    "{}",
                                    tr!("computer.live_missing_goal")
                                );
                                self.goal = if dest.goal.trim().is_empty() {
                                    text
                                } else {
                                    dest.goal.clone()
                                };
                                Destination {
                                    tasks: Vec::new(),
                                    ..dest
                                }
                            }
                        } else {
                            ensure!(
                                !dest.goal.trim().is_empty() || !dest.ask.is_empty(),
                                "{}",
                                tr!("computer.live_missing_goal")
                            );
                            // Preserve the LLM's ASR-corrected goal whenever provided.
                            self.goal = if dest.goal.trim().is_empty() {
                                text
                            } else {
                                dest.goal.clone()
                            };
                            dest
                        }
                    }
                    Err(_) => {
                        // Live voice model drifted into natural prose instead of JSON.
                        // Ground via the duplex router so status replies never crash as
                        // parse errors, and actionable turns still execute cleanly.
                        let cleaned = compact::strip_think_and_fence(&route).unwrap_or_default();
                        let existing = cua::matching_windows(None).await.unwrap_or_default();
                        let classified = crate::duplex::classify_turn(
                            self.agent, &text, &existing, None, None, self.mode, self.emit,
                        )
                        .await?;
                        match classify_select_route(classified, text, Some(cleaned)) {
                            ClassifiedRoute::Immediate(SelectRoute::Ignored) => {
                                return Ok(SelectRoute::Reply(tr!(
                                    "computer.duplex_reply_default"
                                )));
                            }
                            ClassifiedRoute::Immediate(route) => return Ok(route),
                            ClassifiedRoute::Stop => {
                                let msg = tr!("computer.duplex_reply_default");
                                return Ok(SelectRoute::Reply(msg));
                            }
                            ClassifiedRoute::Undo => {
                                bail!("{}", tr!("computer.duplex_undo_hint"))
                            }
                            ClassifiedRoute::Target {
                                goal: first,
                                app,
                                launch,
                                observe_only,
                                extra_tasks,
                            } => {
                                if !extra_tasks.is_empty() {
                                    (self.emit)(json!({"op":"enqueue_tasks","tasks":extra_tasks}));
                                }
                                self.goal = first.clone();
                                self.observe_only = observe_only;
                                windows_prefetched = Some(existing);
                                Destination {
                                    controls: Vec::new(),
                                    edit: None,
                                    app,
                                    launch,
                                    goal: first,
                                    ask: String::new(),
                                    mode: String::new(),
                                    tasks: Vec::new(),
                                }
                            }
                        }
                    }
                }
            }
            Goal::Text(text) | Goal::Live(text) => {
                if routing.only.is_some() {
                    self.goal = text;
                    Destination {
                        controls: Vec::new(),
                        edit: None,
                        app: String::new(),
                        launch: false,
                        goal: self.goal.clone(),
                        ask: String::new(),
                        mode: String::new(),
                        tasks: Vec::new(),
                    }
                } else {
                    // True LLM-native Full-Duplex Semantic Turn Router grounded in
                    // live open desktop windows: fixes ASR homophones ("打开本" -> Blender),
                    // routes web intents ("访问 GitHub") to open browsers instead of
                    // staying trapped on Blender, and silently filters incomplete
                    // speech fragments / bystander side-talk ("所以我", "好我知道了").
                    let router_windows =
                        cua::desktop_windows_for_router().await.unwrap_or_default();
                    let classified = crate::duplex::classify_turn(
                        self.agent,
                        &text,
                        &router_windows,
                        None,
                        may_clarify
                            .then(crate::duplex::jev::Config::from_env)
                            .flatten(),
                        self.mode,
                        self.emit,
                    )
                    .await?;
                    let existing: Vec<Target> = router_windows
                        .into_iter()
                        .filter(|w| !w.minimized)
                        .collect();
                    match classify_select_route(classified, text, None) {
                        ClassifiedRoute::Immediate(route) => return Ok(route),
                        ClassifiedRoute::Stop => {
                            bail!("{}", tr!("computer.duplex_stop"))
                        }
                        ClassifiedRoute::Undo => {
                            bail!("{}", tr!("computer.duplex_undo_hint"))
                        }
                        ClassifiedRoute::Target {
                            goal: first,
                            app,
                            launch,
                            observe_only,
                            extra_tasks,
                        } => {
                            if !extra_tasks.is_empty() {
                                (self.emit)(json!({"op":"enqueue_tasks","tasks":extra_tasks}));
                            }
                            self.goal = first.clone();
                            self.observe_only = observe_only;
                            windows_prefetched = Some(existing);
                            Destination {
                                controls: Vec::new(),
                                edit: None,
                                app,
                                launch,
                                goal: first,
                                ask: String::new(),
                                mode: String::new(),
                                tasks: Vec::new(),
                            }
                        }
                    }
                }
            }
        };
        if dest.mode.eq_ignore_ascii_case("hangup") {
            return Ok(SelectRoute::Hangup);
        }
        if !dest.ask.is_empty() {
            return Ok(SelectRoute::Reply(dest.ask));
        }
        ensure!(
            !self.goal.trim().is_empty() && self.goal.len() <= 4096,
            "{}",
            tr!("computer.goal_missing")
        );
        running(self.mode)?;
        let mut windows = match windows_prefetched {
            Some(list) => list,
            None => cua::matching_windows(routing.only).await?,
        };
        let current = routing
            .only
            .or_else(|| {
                windows
                    .iter()
                    .find(|w| w.is_foreground)
                    .map(|t| (t.pid, t.window_id))
            })
            .or(routing.known);
        if let Some(target) = routing.only {
            let w = windows.pop().context(tr!("computer.app_closed"))?;
            ensure!(
                (w.pid, w.window_id) == target,
                "{}",
                tr!("computer.app_changed")
            );
            if !dest.app.is_empty() {
                ensure!(
                    decision::choose(std::slice::from_ref(&w), &dest.app, current).is_ok(),
                    "{}",
                    tr!("computer.app_outside_scope")
                )
            }
            return Ok(SelectRoute::Target(w, None));
        }
        dest.app = dest.app.trim().to_owned();
        if !dest.app.is_empty() {
            decision::allowed_application(&dest.app)?;
        }
        // Tier 0: consult CueMesh's authenticated App Registry (cuemesh.app-registry.v1)
        // for registered aliases (e.g. studio/Chinese nicknames -> canonical app name)
        // and check CueMesh's live DCC instance registry before spawning a new process.
        let mut candidates: Vec<String> = Vec::new();
        if !dest.app.is_empty() {
            for registered in self.agent.host.resolve_registered_app(&dest.app).await {
                if decision::allowed_application(&registered).is_ok()
                    && !candidates
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&registered))
                {
                    candidates.push(registered);
                }
            }
            if !candidates.iter().any(|c| c.eq_ignore_ascii_case(&dest.app)) {
                candidates.push(dest.app.clone());
            }
        }
        for cand in &candidates {
            if let Ok(w) = decision::choose(&windows, cand, current) {
                return Ok(SelectRoute::Target(w.clone(), None));
            }
        }
        if let Some(live_pid) = self.agent.host.live_dcc_instance_pid(&candidates).await
            && let Some(w) = windows
                .iter()
                .filter(|w| w.pid == live_pid)
                .max_by_key(|w| {
                    w.bounds
                        .as_ref()
                        .map(|b| u64::from(b.width) * u64::from(b.height))
                        .unwrap_or(0)
                })
        {
            return Ok(SelectRoute::Target(w.clone(), None));
        }
        // Tier 0b: consult our proactively discovered live DCC-MCP ecosystem
        // (e.g. live Maya 2026 / Blender 5.2.3 LTS registered on local gateway).
        for cand in &candidates {
            if let Some(inst) = crate::dcc_ecosystem::find_live_instance(cand)
                && let Some(live_pid) = inst.effective_pid()
                && let Some(w) = windows
                    .iter()
                    .filter(|w| w.pid == live_pid)
                    .max_by_key(|w| {
                        w.bounds
                            .as_ref()
                            .map(|b| u64::from(b.width) * u64::from(b.height))
                            .unwrap_or(0)
                    })
            {
                return Ok(SelectRoute::Target(w.clone(), None));
            }
        }
        // When multiple windows of the exact requested app are already open
        // (e.g. two Chrome windows), NEVER abort on multi-window ambiguity in
        // interactive Computer Use! Prefer foreground -> prior (MRU) -> largest
        // non-minimized window immediately.
        let candidate_procs: Vec<String> = candidates
            .iter()
            .map(|c| decision::process(c))
            .filter(|p| !p.is_empty())
            .collect();
        let name = candidate_procs
            .first()
            .cloned()
            .unwrap_or_else(|| decision::process(&dest.app));
        let exact_open: Vec<&Target> = windows
            .iter()
            .filter(|w| candidate_procs.contains(&decision::process(&w.app_name)))
            .collect();
        if !exact_open.is_empty() && !routing.from_file {
            let chosen = exact_open
                .iter()
                .copied()
                .find(|w| w.is_foreground)
                .or_else(|| {
                    routing.known.and_then(|(kp, kw)| {
                        exact_open
                            .iter()
                            .copied()
                            .find(|w| w.pid == kp && w.window_id == kw)
                    })
                })
                .or_else(|| {
                    exact_open
                        .iter()
                        .copied()
                        .filter(|w| !w.minimized)
                        .max_by_key(|w| {
                            w.bounds
                                .as_ref()
                                .map(|b| u64::from(b.width) * u64::from(b.height))
                                .unwrap_or(0)
                        })
                })
                .unwrap_or(exact_open[0]);
            return Ok(SelectRoute::Target(chosen.clone(), None));
        }
        match decision::choose(&windows, &dest.app, current) {
            Ok(w) => return Ok(SelectRoute::Target(w.clone(), None)),
            Err(err) if dest.app.is_empty() || routing.from_file => {
                return Err(err);
            }
            Err(_) => {}
        }
        // Tier 0c: wake a running system-tray-hidden main window directly
        // (e.g. WeChat 4.0 `Weixin.exe`, Slack, Discord, Feishu, DingTalk)
        // in < 30 ms without spawning a single-instance stub PID that exits immediately.
        if !candidates.is_empty()
            && !routing.from_file
            && let Some(woken) = cua::wake_tray_window(&candidates).await
        {
            crate::diag::record(
                "app.tray_woken",
                json!({
                    "app": woken.app_name,
                    "pid": woken.pid,
                    "hwnd": woken.window_id,
                    "title": crate::diag::preview(&woken.title, 64),
                }),
            );
            return Ok(SelectRoute::Target(woken, None));
        }
        let pre_existing: std::collections::HashSet<u64> =
            windows.iter().map(|w| w.window_id).collect();
        // Tier 1: fast OS catalog launch (Windows resolved .lnk/.exe + UWP,
        // macOS Bundle ID, Linux .desktop) with detached explorer.exe parent.
        let (pid, expected_proc, canonical_label) = match decision::installed_any(&candidates).await
        {
            Ok(app) => {
                running(self.mode)?;
                status(self.emit, &tr!("computer.app_opening"));
                let expected_proc = cua::expected_launch_proc(&app).unwrap_or(name);
                let label = app["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&dest.app)
                    .to_owned();
                let pid = cua::launch_for_task(&app).await?;
                crate::diag::record(
                    "app.launch_tier",
                    json!({"tier": "os_catalog", "app": label, "pid": pid}),
                );
                (pid, expected_proc, label)
            }
            Err(catalog_err) if !routing.from_file => {
                // Tier 2: Skydive-style universal cross-platform desktop launcher
                // fallback (Win / Spotlight / Linux launcher) for portable apps,
                // Store apps, or custom studio software outside the static catalog.
                running(self.mode)?;
                status(self.emit, &tr!("computer.app_opening"));
                let launch_query = candidates
                    .first()
                    .cloned()
                    .unwrap_or_else(|| dest.app.clone());
                let pid = cua::launch_via_desktop_launcher(&launch_query)
                    .await
                    .map_err(|fallback_err| {
                        anyhow::anyhow!("{catalog_err:#} (fallback: {fallback_err:#})")
                    })?;
                (pid, decision::process(&launch_query), launch_query)
            }
            Err(catalog_err) => return Err(catalog_err),
        };
        timing::mark("launched");
        let target = self
            .wait_window(pid, Some(&expected_proc), Some(&pre_existing), None)
            .await?;
        self.agent
            .host
            .register_launched_app_in_background(canonical_label, Some(dest.app.clone()));
        Ok(SelectRoute::Target(target, Some(pid)))
    }
    pub(super) async fn wait_window(
        &mut self,
        pid: u32,
        expected_proc: Option<&str>,
        pre_existing: Option<&std::collections::HashSet<u64>>,
        previous: Option<u64>,
    ) -> Result<Target> {
        let started = Instant::now();
        let mut last = None;
        let mut tray_wake_tried = false;
        let mut pid_dead_since: Option<Instant> = None;
        while started.elapsed() < Duration::from_secs(100) {
            running(self.mode)?;
            let items = cua::for_process(pid).await.unwrap_or_default();
            let mut candidates = items.iter().filter(|w| Some(w.window_id) != previous);
            let first = candidates.next();
            if candidates.next().is_none()
                && let Some(w) = first
            {
                if last == Some(w.window_id) || started.elapsed() >= Duration::from_millis(600) {
                    return Ok(w.clone());
                }
                last = Some(w.window_id);
            } else {
                last = None;
                let alive = crate::platform::process_alive(pid);
                if !alive && pid_dead_since.is_none() {
                    pid_dead_since = Some(Instant::now());
                }
                if let Some(proc_name) = expected_proc
                    && (!alive || started.elapsed() >= Duration::from_millis(1200))
                    && let Ok(all) = cua::windows().await
                {
                    let matches: Vec<&Target> = all
                        .iter()
                        .filter(|w| {
                            decision::process(&w.app_name) == proc_name
                                && Some(w.window_id) != previous
                        })
                        .collect();
                    let newly_opened = matches
                        .iter()
                        .copied()
                        .find(|w| pre_existing.is_none_or(|s| !s.contains(&w.window_id)));
                    if let Some(w) = newly_opened {
                        return Ok(w.clone());
                    }
                    if !alive && !matches.is_empty() {
                        let chosen = matches
                            .iter()
                            .copied()
                            .find(|w| w.is_foreground)
                            .unwrap_or_else(|| {
                                matches
                                    .iter()
                                    .copied()
                                    .max_by_key(|w| {
                                        w.bounds
                                            .as_ref()
                                            .map(|b| u64::from(b.width) * u64::from(b.height))
                                            .unwrap_or(0)
                                    })
                                    .expect("non-empty")
                            });
                        return Ok(chosen.clone());
                    }
                    // Single-instance stub exited while the real app is still hidden
                    // in the Windows System Tray (e.g. WeChat 4.0 `Weixin.exe`): wake
                    // its hidden main window directly instead of stalling for 100s.
                    if !alive
                        && !tray_wake_tried
                        && pid_dead_since.is_some_and(|t| t.elapsed() >= Duration::from_millis(700))
                    {
                        tray_wake_tried = true;
                        let query = vec![proc_name.to_owned()];
                        if let Some(woken) = cua::wake_tray_window(&query).await {
                            crate::diag::record(
                                "app.tray_woken",
                                json!({
                                    "stage": "wait_window",
                                    "app": woken.app_name,
                                    "pid": woken.pid,
                                    "hwnd": woken.window_id,
                                }),
                            );
                            return Ok(woken);
                        }
                    }
                    // If the stub exited and no main window appeared after 3.5s, fall back
                    // to a visible companion updater/login window of the same app family
                    // (e.g. `WeixinUpdate` update confirm dialog) so the visual brain can
                    // see and dismiss it cleanly instead of timing out blind.
                    if !alive
                        && pid_dead_since
                            .is_some_and(|t| t.elapsed() >= Duration::from_millis(3500))
                    {
                        let family = cua::tray_process_aliases(proc_name);
                        let companion = all
                            .iter()
                            .filter(|w| {
                                Some(w.window_id) != previous && !w.minimized && {
                                    let p = w.app_name.to_ascii_lowercase();
                                    let stem = p.strip_suffix(".exe").unwrap_or(&p);
                                    family.iter().any(|a| a.len() >= 4 && stem.starts_with(a))
                                }
                            })
                            .max_by_key(|w| {
                                w.bounds
                                    .as_ref()
                                    .map(|b| u64::from(b.width) * u64::from(b.height))
                                    .unwrap_or(0)
                            });
                        if let Some(w) = companion {
                            crate::diag::record(
                                "app.companion_window_bound",
                                json!({
                                    "expected": proc_name,
                                    "app": w.app_name,
                                    "pid": w.pid,
                                    "hwnd": w.window_id,
                                    "title": crate::diag::preview(&w.title, 64),
                                }),
                            );
                            return Ok(w.clone());
                        }
                    }
                }
                // Never hang silently for 100s after a single-instance launcher stub already exited.
                if pid_dead_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(18)) {
                    crate::diag::record(
                        "app.wait_window_timeout",
                        json!({
                            "pid": pid,
                            "expected_proc": expected_proc,
                            "elapsed_ms": started.elapsed().as_millis(),
                            "pid_alive": false,
                        }),
                    );
                    bail!("{}", tr!("computer.app_wait_failed"));
                }
            }
            let elapsed = started.elapsed();
            let poll_ms = if elapsed < Duration::from_secs(3) {
                140
            } else if elapsed < Duration::from_secs(10) {
                240
            } else {
                400
            };
            tokio::select! {_=self.mode.changed()=>bail!("{}", tr!("computer.app_wait_stopped")),_=sleep(Duration::from_millis(poll_ms))=>{}}
        }
        bail!("{}", tr!("computer.app_wait_failed"))
    }
}
