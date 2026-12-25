//! A worker owns the exact-window lease. No screen contents leave this module.
use crate::{
    Emit,
    cua::{Lease, Scope, Target, VERSION},
    intent::{Action, Intent, normalize},
};
use anyhow::{Context, Result, bail, ensure};
use dcc_skydive::{Observation, SessionGate};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

mod field_read;
mod verifier;
pub(crate) use field_read::FieldRead;

pub struct Session {
    gate: Arc<Mutex<SessionGate>>,
    tx: mpsc::Sender<(Intent, String)>,
}
pub struct Fence(Arc<Mutex<SessionGate>>, u64);
impl Fence {
    pub fn check(&self) -> Result<()> {
        let gate = self.0.lock().unwrap();
        ensure!(
            gate.mode() == dcc_skydive::Mode::Control && gate.generation() == self.1,
            "{}",
            tr!("computer.session_stopped")
        );
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.gate.lock().unwrap().interrupt();
    }
}
impl Session {
    pub fn start(
        target: Target,
        scope: Scope,
        emit: Emit,
        prepared: Option<Box<FieldRead>>,
    ) -> Self {
        let (tx, mut rx) = mpsc::channel::<(Intent, String)>(1);
        let gate = Arc::new(Mutex::new(SessionGate::default()));
        let local = gate.clone();
        tokio::spawn(async move {
            let opened = match prepared {
                Some(field) => field.bind(&target, scope).await,
                None => Lease::start(target, scope).await.map(|lease| (lease, None)),
            };
            let (mut host, read) = match opened {
                Ok(parts) => parts,
                Err(e) => {
                    emit(json!({"op":"lost","message":e.to_string()}));
                    emit(json!({"op":"released","ok":false}));
                    return;
                }
            };
            crate::timing::mark("lease_bound");
            if !rx.is_closed() {
                if scope != Scope::Guide {
                    local.lock().unwrap().enter_control()
                }
                let label = format!(
                    "provider=dcc-cua runtime={VERSION} pid={} hwnd={}",
                    host.target.pid, host.target.window_id
                );
                emit(json!({"op":"bound","binding":label,"message":tr!("computer.session_bound")}));
            }
            let mut machine = Machine {
                scope,
                gate: local,
                read,
                seq: 0,
                pending: None,
                grid: None,
            };
            while let Some((intent, caption)) = rx.recv().await {
                if rx.is_closed() {
                    break;
                }
                if matches!(intent, Intent::Stop) {
                    break;
                }
                let start = Instant::now();
                match machine.run(&mut host, intent, &caption).await {
                    Ok(mut result) => {
                        result["op"] = json!("result");
                        if !result["mutated"].is_boolean() {
                            result["mutated"] = json!(false);
                        }
                        result["elapsed"] = json!(start.elapsed().as_millis());
                        emit(result)
                    }
                    Err(e) => {
                        machine.pending = None;
                        machine.grid = None;
                        let failed = e.is::<TransportError>();
                        emit(
                            json!({"op":if failed{"lost"}else{"result"},"warning":true,"mutated":false,"message":format!("{e:#}")}),
                        );
                        if failed {
                            break;
                        }
                    }
                }
            }
            let released = host.stop().await.is_ok();
            emit(json!({"op":"released","ok":released}));
        });
        Self { gate, tx }
    }
    pub fn submit(&self, intent: Intent, caption: String) -> Result<()> {
        self.tx
            .try_send((intent, caption))
            .map_err(|_| anyhow::anyhow!("{}", tr!("computer.session_busy")))
    }
}

#[derive(Debug)]
struct TransportError;
impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&tr!("computer.session_closed"))
    }
}
impl std::error::Error for TransportError {}

type Rect = [i32; 4];
struct Pending {
    action: Action,
    before: Value,
    at: Instant,
    caption: String,
    verifier: Option<verifier::Readback>,
}
struct Machine {
    gate: Arc<Mutex<SessionGate>>,
    scope: Scope,
    read: Option<field_read::Evidence>,
    seq: u64,
    pending: Option<Pending>,
    grid: Option<Grid>,
}
#[derive(Clone, Copy, Debug)]
struct Grid {
    source: Rect,
    visible: Rect,
    at: Instant,
    depth: u8,
}

impl Grid {
    fn new(area: Rect) -> Self {
        Self {
            source: area,
            visible: area,
            at: Instant::now(),
            depth: 0,
        }
    }
    fn valid(&self, rect: Rect) -> bool {
        self.source == rect && self.at.elapsed() < Duration::from_secs(30)
    }
    fn zoom(self, n: u8) -> Result<Self> {
        ensure!(
            (1..=81).contains(&n) && self.depth < 2,
            "{}",
            tr!("computer.session_grid_zoom_first")
        );
        let [x, y, w, h] = self.visible;
        let col = i32::from((n - 1) % 9);
        let row = i32::from((n - 1) / 9);
        let visible = [
            x + w * col / 9,
            y + h * row / 9,
            w * (col + 1) / 9 - w * col / 9,
            h * (row + 1) / 9 - h * row / 9,
        ];
        ensure!(
            visible[2] >= 54 && visible[3] >= 54,
            "{}",
            tr!("computer.session_grid_too_small")
        );
        Ok(Self {
            visible,
            at: Instant::now(),
            depth: self.depth + 1,
            ..self
        })
    }
    fn pixel(self, n: u8, s: &Value) -> Result<Value> {
        ensure!(
            (1..=81).contains(&n) && self.valid(source(s)?),
            "{}",
            tr!("computer.session_grid_expired")
        );
        let axis = |key: &str, i: usize, cell: u8| -> Result<u64> {
            let pixels = s["coordinate_space"][key]
                .as_u64()
                .filter(|v| (9..100000).contains(v))
                .context(tr!("computer.session_grid_invalid_size"))?;
            let rel = f64::from(self.visible[i] - self.source[i])
                + f64::from(self.visible[i + 2]) * f64::from(2 * cell + 1) / 18.;
            Ok((rel * pixels as f64 / f64::from(self.source[i + 2])).floor() as u64)
        };
        Ok(json!({"x":axis("width",0,(n-1)%9)?,"y":axis("height",1,(n-1)/9)?}))
    }
}

fn nodes(tree: &Value) -> Result<&[Value]> {
    ensure!(
        tree["root"]["accessibility_available"] == true && tree["root"]["degraded"] != true,
        "{}",
        tr!("computer.session_control_no_tree")
    );
    Ok(tree["root"]["elements"]
        .as_array()
        .context(tr!("computer.session_control_no_list"))?)
}
pub(crate) fn pick<'a>(tree: &'a Value, name: &str) -> Result<&'a Value> {
    let key = normalize(name);
    ensure!(
        !key.is_empty() && tree["root"]["truncated"] != true,
        "{}",
        tr!("computer.session_control_empty")
    );
    let mut items: Vec<_> = nodes(tree)?
        .iter()
        .filter(|e| {
            e["enabled"] == true
                && e["offscreen"] == false
                && e["is_password"] == false
                && e["name"].as_str().is_some_and(|s| normalize(s) == key)
        })
        .collect();
    // WPF buttons have a duplicate Text child with the same accessible name.
    if items.iter().any(|e| e["role"] != "Text") {
        items.retain(|e| e["role"] != "Text")
    }
    ensure!(
        items.len() == 1,
        "{}",
        tr!("computer.session_control_no_match", name = name)
    );
    Ok(items[0])
}
fn rect(obj: &Value) -> Result<Rect> {
    let [x, y, w, h] =
        ["x", "y", "width", "height"].map(|k| obj[k].as_f64().unwrap_or_default().round() as i32);
    ensure!(
        w > 0 && h > 0,
        "{}",
        tr!("computer.session_window_size_invalid")
    );
    Ok([x, y, w, h])
}
fn label_list(snapshot: &Value) -> Result<String> {
    let mut names = Vec::new();
    for el in nodes(snapshot)? {
        if el["enabled"] != true
            || el["is_password"] != false
            || el["offscreen"] != false
            || el["role"] == "Window"
        {
            continue;
        }
        if let Some(name) = el["name"].as_str()
            && !name.is_empty()
            && !names.contains(&name)
        {
            names.push(name);
            if names.len() == 18 {
                break;
            }
        }
    }
    ensure!(
        !names.is_empty(),
        "{}",
        tr!("computer.session_control_no_palette")
    );
    Ok(names.join(" · ").chars().take(460).collect())
}

fn source(s: &Value) -> Result<Rect> {
    let rect: Rect = serde_json::from_value(s["coordinate_space"]["source_rect"].clone())?;
    ensure!(
        s["coordinate_space"]["kind"] == "exact_window_image_pixels" && rect[2] > 0 && rect[3] > 0,
        "{}",
        tr!("computer.session_invalid_coords")
    );
    Ok(rect)
}
fn point(n: u8, s: &Value) -> Result<Value> {
    ensure!(
        (1..=81).contains(&n),
        "{}",
        tr!("computer.session_grid_range")
    );
    let dim = |k: &str, cell: u8| -> Result<u64> {
        let size = s["coordinate_space"][k]
            .as_u64()
            .filter(|n| *n >= 9 && *n < 100000)
            .context(tr!("computer.session_invalid_size"))?;
        Ok(size * (2 * cell as u64 + 1) / 18)
    };
    Ok(json!({"x":dim("width",(n-1)%9)?,"y":dim("height",(n-1)/9)?}))
}

fn preview(action: &Action, s: &Value, grid: Option<Grid>) -> Result<Value> {
    if let Action::Modified(_, inner) = action {
        return preview(inner, s, grid);
    }
    if let Action::Batch(steps) = action {
        ensure!(
            (2..=8).contains(&steps.len()) && steps.iter().all(|a| a.label().is_some()),
            "{}",
            tr!("computer.session_batch_missing_steps")
        );
        return steps
            .iter()
            .map(|a| preview(a, s, None))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array);
    }
    if let Some(name) = action.label() {
        let e = pick(s, name)?;
        ensure!(
            e["policy_tier"] == "task_grant" && e["process_id"].as_u64().is_some_and(|pid| pid > 0),
            "{}",
            tr!("computer.session_control_no_extra_perm")
        );
        ensure!(
            e["element_identity"].is_string() && e["element_token"].is_string(),
            "{}",
            tr!("computer.session_control_missing_id")
        );
        match action {
            Action::Fill(..) => ensure!(
                e["value_pattern_available"] == true && e["value"].is_string(),
                "{}",
                tr!("computer.session_control_no_background_fill")
            ),
            Action::Toggle(_) | Action::Check(..) => {
                ensure!(
                    e["checked"].is_boolean(),
                    "{}",
                    tr!("computer.session_control_no_background_check")
                )
            }
            Action::Click(_) => {
                ensure!(
                    e["invoke_pattern_available"] == true,
                    "{}",
                    tr!("computer.session_control_no_background_click")
                )
            }
            _ => unreachable!(),
        }
        Ok(json!([
            e["element_identity"],
            e["role"],
            e["name"],
            e["value"],
            e["checked"]
        ]))
    } else {
        let rect = source(s)?;
        if matches!(action, Action::Point(..) | Action::Drag(..)) {
            ensure!(
                grid.is_some_and(|g| g.valid(rect)),
                "{}",
                tr!("computer.input_no_grid")
            );
        }
        Ok(json!([rect, s["target"]["window_title"]]))
    }
}

fn params(action: &Action, s: &Value, grid: Option<Grid>) -> Result<Value> {
    if let Action::Modified(modifiers, inner) = action {
        let mut body = params(inner, s, grid)?;
        body["action"]["modifiers"] = json!(modifiers);
        return Ok(body);
    }
    let coord = |index| {
        grid.context(tr!("computer.session_grid_needed"))?
            .pixel(index, s)
    };
    let mut body = json!({"observation_id":s["observation_id"]});
    let mut a = json!({"action":action.name(),"intent":"DCC Buddy · user-confirmed voice command"});
    if let Some(label) = action.label() {
        let e = pick(s, label)?;
        body["accessibility_state_id"] = s["accessibility_state_id"].clone();
        a["input_kind"] = json!("semantic");
        a["delivery_mode"] = json!("background");
        a["element_token"] = e["element_token"].clone();
        if let Action::Fill(_, text) = action {
            a["text"] = json!(text)
        }
    } else {
        a["input_kind"] = json!("raw_input");
        a["delivery_mode"] = json!("foreground");
        match action {
            Action::Type(t) => a["text"] = json!(t),
            Action::Keys(k) if !cfg!(windows) => {
                a["action"] = json!("key_sequence");
                a["keys"] = json!([k.join("+")]);
            }
            Action::Keys(k) | Action::Sequence(k) => a["keys"] = json!(k),
            Action::Hold(keys, duration) => {
                let (key, mods) = keys.split_last().context(tr!("computer.input_no_key"))?;
                a["keys"] = json!([key]);
                a["modifiers"] = json!(mods);
                a["duration_ms"] = json!(duration);
            }
            Action::Scroll(n) | Action::Horizontal(n) => {
                let p = point(41, s)?;
                a["x"] = p["x"].clone();
                a["y"] = p["y"].clone();
                a[if matches!(action, Action::Horizontal(_)) {
                    "scroll_x"
                } else {
                    "scroll_y"
                }] = json!(n);
                a["scroll_by"] = json!("line");
            }
            Action::Point(kind, n) => {
                let p = coord(*n)?;
                a["x"] = p["x"].clone();
                a["y"] = p["y"].clone();
                match *kind {
                    "move" => (),
                    "right_click" => a["button"] = json!("right"),
                    "middle_click" => {
                        ensure!(
                            cfg!(windows),
                            "{}",
                            tr!("computer.input_middle_click_unsupported")
                        );
                        a["button"] = json!("middle");
                    }
                    _ => a["button"] = json!("left"),
                }
            }
            Action::Drag(f, t, button) => {
                a["path"] = json!([coord(*f)?, coord(*t)?]);
                a["duration_ms"] = json!(380);
                a["button"] = json!(button)
            }
            _ => unreachable!(),
        }
    }
    body["action"] = a;
    Ok(body)
}

fn is_mutating_action(action: &Action) -> bool {
    match action {
        Action::Modified(_, inner) => is_mutating_action(inner),
        Action::Point("move", _) | Action::Scroll(_) | Action::Horizontal(_) => false,
        Action::Batch(steps) => steps.iter().any(is_mutating_action),
        _ => true,
    }
}

fn satisfied(action: &Action, tree: &Value) -> Result<bool> {
    Ok(match action {
        Action::Fill(name, desired) => pick(tree, name)?["value"] == *desired,
        Action::Check(name, desired) => pick(tree, name)?["checked"] == *desired,
        _ => false,
    })
}

pub(crate) fn field_parameters(action: &Action, tree: &Value) -> Result<Value> {
    ensure!(
        matches!(action, Action::Fill(..)),
        "{}",
        tr!("computer.session_control_not_unique")
    );
    preview(action, tree, None)?;
    let mut body = params(action, tree, None)?;
    body["action"]["intent"] = json!("DCC Buddy · authorized single-window field edit");
    Ok(body)
}

pub(crate) fn verify(action: &Action, before: &Value, after: &Value) -> Result<(bool, String)> {
    if let Action::Fill(name, _) | Action::Toggle(name) | Action::Check(name, _) = action {
        let a = pick(before, name)?;
        let b = pick(after, name)?;
        ensure!(
            a["element_identity"] == b["element_identity"],
            "{}",
            tr!("computer.session_control_changed")
        );
        let valid = match action {
            Action::Fill(_, expected) => b["value"] == *expected,
            Action::Check(_, expected) => b["checked"] == *expected,
            Action::Toggle(_) => b["checked"].is_boolean() && b["checked"] != a["checked"],
            _ => false,
        };
        if valid {
            return Ok((true, tr!("computer.session_control_verified", name = name)));
        }
    }
    if let Action::Click(_) = action {
        let prior = nodes(before)?;
        if let Some(name) = nodes(after)?
            .iter()
            .filter(|n| n["role"] == "Text" && n["is_password"] == false && n["offscreen"] == false)
            .filter_map(|n| n["name"].as_str())
            .find(|name| !name.is_empty() && !prior.iter().any(|n| n["name"] == *name))
        {
            return Ok((
                false,
                tr!(
                    "computer.session_click_note",
                    text = name.chars().take(96).collect::<String>()
                ),
            ));
        }
    }
    Ok((false, tr!("computer.session_control_uncertain")))
}

impl Machine {
    async fn document(
        &mut self,
        lease: &mut Lease,
        op: &crate::actions::Operation,
        plan: Option<&Pending>,
    ) -> Result<Value> {
        ensure!(
            self.scope == Scope::Document,
            "{}",
            tr!("computer.session_doc_need_grant")
        );
        let at = Instant::now();
        let generation = self.gate.lock().unwrap().generation();
        let state = lease
            .call("get_window_state", json!({}))
            .await
            .context(TransportError)?;
        ensure!(
            state["state"]["exists"] == true && state["state"]["minimized"] != true,
            "{}",
            tr!("computer.session_doc_minimized")
        );
        let evidence = match (op, plan) {
            // The document helper checks the same fingerprint inside the edit.
            // Avoid a second COM process between confirmation and dispatch.
            (crate::actions::Operation::Font { .. }, Some(p)) => p.before.clone(),
            _ => op.observe(&lease.target).await?,
        };
        self.seq += 1;
        let obs = Observation {
            generation,
            sequence: self.seq,
        };
        ensure!(
            self.gate.lock().unwrap().observe(obs),
            "{}",
            tr!("computer.stopped")
        );
        if let Some(plan) = plan {
            ensure!(
                plan.at.elapsed() < Duration::from_secs(20) && evidence == plan.before,
                "{}",
                tr!("computer.session_doc_changed")
            );
            let observed = at.elapsed();
            ensure!(
                self.gate.lock().unwrap().admit(obs),
                "{}",
                tr!("computer.stopped")
            );
            let fence = Fence(self.gate.clone(), generation);
            let mut result = op.execute(&lease.target, &evidence, &fence).await?;
            result["timing"] = json!([observed.as_millis(), result["dispatch"], result["verify"]]);
            return Ok(result);
        }
        let caption = op.caption();
        self.pending = Some(Pending {
            action: Action::Document(op.clone()),
            verifier: None,
            before: evidence,
            at: Instant::now(),
            caption: caption.clone(),
        });
        Ok(json!({"pending":true,"mutated":false,"message":caption}))
    }
    async fn observe(&mut self, lease: &mut Lease) -> Result<(Value, Observation)> {
        let generation = self.gate.lock().unwrap().generation();
        let v = if self.scope == Scope::Pointer {
            lease.call("snapshot", json!({})).await
        } else {
            lease
                .call("accessibility_snapshot", json!({"disable_diff":true}))
                .await
        }
        .context(TransportError)?;
        self.seq += 1;
        let obs = Observation {
            generation,
            sequence: self.seq,
        };
        ensure!(
            v["observation_id"].is_string() && self.gate.lock().unwrap().observe(obs),
            "{}",
            tr!("computer.session_obs_expired")
        );
        Ok((v, obs))
    }
    async fn run(&mut self, lease: &mut Lease, cmd: Intent, caption: &str) -> Result<Value> {
        let pending = self.pending.take();
        if let Some(read) = self.read.take() {
            // A pre-read is only the comparison baseline. Confirmation below
            // must still observe a new control token and admit it at the gate.
            self.pending = Some(read.admit(cmd, caption)?);
            crate::timing::mark("field_baseline_matched");
            return Ok(json!({"pending":true,"mutated":false,"message":caption}));
        }
        if matches!(cmd, Intent::Clear | Intent::Cancel) {
            self.grid = None;
            return Ok(json!({"mutated":false,"message":tr!("computer.session_cleared")}));
        }
        if cmd == Intent::Confirm {
            let mut plan = pending.context(tr!("computer.session_confirm_missing"))?;
            let fence = Fence(self.gate.clone(), self.gate.lock().unwrap().generation());
            fence.check()?;
            if let Action::Document(op) = &plan.action {
                return self.document(lease, op, Some(&plan)).await;
            }
            ensure!(
                plan.at.elapsed() < Duration::from_secs(20),
                "{}",
                tr!("computer.session_confirm_expired")
            );
            if self.scope == Scope::Pointer && cfg!(windows) {
                let fresh = lease
                    .call("get_window_state", json!({}))
                    .await
                    .context(TransportError)?;
                ensure!(
                    fresh["state"]["exists"] == true && fresh["state"]["minimized"] != true,
                    "{}",
                    tr!("computer.focus_window_minimized")
                );
                if fresh["state"]["foreground"] != true {
                    fence.check()?;
                    lease
                        .call("change_window_state", json!({"operation":"activate"}))
                        .await
                        .context(TransportError)?;
                }
            }
            let now = Instant::now();
            let (s, obs) = self.observe(lease).await?;
            let observed = now.elapsed();
            if matches!(self.scope, Scope::Field | Scope::Form) {
                field_read::validate(&plan.action, &s, lease.target.pid)?;
            }
            ensure!(
                plan.at.elapsed() < Duration::from_secs(20)
                    && preview(&plan.action, &s, self.grid)? == plan.before,
                "{}",
                tr!("computer.session_confirm_expired_or_changed")
            );
            if let Action::Batch(ref steps) = plan.action {
                return self.batch(lease, steps, &plan.before, s, obs).await;
            }
            if satisfied(&plan.action, &s)? {
                return Ok(
                    json!({"verified":true,"mutated":false,"message":tr!("computer.session_already_satisfied")}),
                );
            }
            let body = params(&plan.action, &s, self.grid)?;
            let verifier = match plan.verifier.take() {
                Some(verifier) => verifier.claim(&plan.before)?,
                None => None,
            };
            self.grid = None;
            ensure!(
                self.gate.lock().unwrap().admit(obs),
                "{}",
                tr!("computer.session_stopped")
            );
            let start = Instant::now();
            crate::timing::mark("dispatch_requested");
            let receipt = lease
                .call("execute_action", body)
                .await
                .context(TransportError)?;
            ensure!(
                receipt["success"] == true && receipt["status"] == "succeeded",
                "{}",
                tr!("computer.session_result_uncertain")
            );
            let mutated = is_mutating_action(&plan.action);
            crate::timing::mark("dispatch_ack");
            let dispatch = start.elapsed();
            let read = Instant::now();
            let after = match verifier {
                Some(ready) => ready.observe().await,
                None => self.observe(lease).await.map(|(tree, _)| tree),
            }
            .context(tr!("computer.session_read_failed"))?;
            fence.check()?;
            if self.scope == Scope::Field {
                field_read::validate(&plan.action, &after, lease.target.pid)?;
            }
            let (verified, message) = verify(&plan.action, &s, &after)?;
            if verified {
                crate::timing::mark("control_readback_verified");
            }
            return Ok(
                json!({"message":message,"verified":verified,"mutated":mutated,"warning":!verified,"action":plan.caption,
                "timing":[observed.as_millis(),dispatch.as_millis(),read.elapsed().as_millis()]}),
            );
        }
        match &cmd {
            Intent::Act(Action::Document(op)) => return self.document(lease, op, None).await,
            Intent::Act(a) if matches!(self.scope, Scope::Field | Scope::Form) => {
                ensure!(
                    FieldRead::scope(a)? == self.scope,
                    "{}",
                    tr!("computer.session_control_restricted")
                );
            }
            Intent::Act(a) => {
                ensure!(
                    self.scope != Scope::Guide,
                    "{}",
                    tr!("computer.session_guide_mode")
                );
                ensure!(
                    (self.scope == Scope::Controls) == a.semantic(),
                    "{}",
                    tr!("computer.session_control_wrong_mode")
                );
            }
            Intent::List | Intent::Locate(_) => {
                ensure!(
                    self.scope != Scope::Pointer,
                    "{}",
                    tr!("computer.session_mode_controls_needed")
                )
            }
            Intent::Grid | Intent::Zoom(_) => ensure!(
                self.scope == Scope::Pointer,
                "{}",
                tr!("computer.session_grid_needed")
            ),
            _ => bail!("{}", tr!("computer.session_invalid_action")),
        }
        let (s, _) = self.observe(lease).await?;
        if matches!(self.scope, Scope::Field | Scope::Form)
            && let Intent::Act(ref action) = cmd
        {
            field_read::validate(action, &s, lease.target.pid)?;
        }
        match cmd {
            Intent::Grid => {
                let area = source(&s)?;
                self.grid = Some(Grid::new(area));
                Ok(
                    json!({"mutated":false,"message":tr!("computer.session_grid_hint"),"overlay":{"rect":area,"grid":true}}),
                )
            }
            Intent::Zoom(n) => {
                let grid = self.grid.context(tr!("computer.session_grid_zoom_first"))?;
                ensure!(
                    grid.valid(source(&s)?),
                    "{}",
                    tr!("computer.session_grid_expired")
                );
                let zoomed = grid.zoom(n)?;
                self.grid = Some(zoomed);
                Ok(
                    json!({"mutated":false,"message":tr!("computer.session_grid_zoom_hint"),"overlay":{"rect":zoomed.visible,"grid":true}}),
                )
            }
            Intent::List => Ok(json!({"mutated":false,"message":label_list(&s)?})),
            Intent::Locate(name) => {
                let el = pick(&s, &name)?;
                ensure!(
                    el["bounds_coordinate_mismatch"] == false,
                    "{}",
                    tr!("computer.session_locate_unreliable")
                );
                let area = rect(&el["bounds"])?;
                Ok(
                    json!({"mutated":false,"message":tr!("computer.session_locate_marked", name = name),"overlay":{"rect":area,"grid":false}}),
                )
            }
            Intent::Act(action) => {
                let before = preview(&action, &s, self.grid)?;
                self.pending = Some(Pending {
                    action,
                    before,
                    at: Instant::now(),
                    caption: caption.to_owned(),
                    verifier: None,
                });
                Ok(
                    json!({"pending":true,"mutated":false,"message":tr!("computer.session_confirm_prompt", caption = caption)}),
                )
            }
            _ => unreachable!(),
        }
    }

    async fn batch(
        &mut self,
        host: &mut Lease,
        steps: &[Action],
        before: &Value,
        mut tree: Value,
        mut obs: Observation,
    ) -> Result<Value> {
        let started = Instant::now();
        let mut results = Vec::new();
        let mut mutated = false;
        for (i, step) in steps.iter().enumerate() {
            if self.scope == Scope::Form {
                field_read::validate(step, &tree, host.target.pid)?;
            }
            ensure!(
                preview(step, &tree, None)? == before[i],
                "{}",
                tr!("computer.session_batch_changed", step = i + 1)
            );
            if satisfied(step, &tree)? {
                results.push(tr!(
                    "computer.session_batch_saved",
                    label = step.label().unwrap_or_default()
                ));
                continue;
            }
            let body = params(step, &tree, None)?;
            ensure!(
                self.gate.lock().unwrap().admit(obs),
                "{}",
                tr!("computer.stopped")
            );
            crate::timing::mark("dispatch_requested");
            let response = host
                .call("execute_action", body)
                .await
                .context(TransportError)?;
            ensure!(
                response["success"] == true && response["status"] == "succeeded",
                "{}",
                tr!("computer.session_batch_result_uncertain", step = i + 1)
            );
            if is_mutating_action(step) {
                mutated = true;
            }
            crate::timing::mark("dispatch_ack");
            let (after, next) = self.observe(host).await?;
            if self.scope == Scope::Form {
                field_read::validate(step, &after, host.target.pid)?;
            }
            let (ok, message) = verify(step, &tree, &after)?;
            if ok {
                crate::timing::mark("step_verified")
            }
            results.push(message);
            if !ok {
                return Ok(
                    json!({"message":tr!("computer.session_batch_stopped", results = results.join(" / ")),"warning":true,"mutated":mutated,"verified":false}),
                );
            }
            (tree, obs) = (after, next);
        }
        // A later control can reset an earlier edit. Verify the entire requested
        // state once more in the last independent observation.
        for (index, step) in steps.iter().enumerate() {
            if self.scope == Scope::Form {
                field_read::validate(step, &tree, host.target.pid)?;
                ensure!(
                    preview(step, &tree, None)?[0] == before[index][0],
                    "{}",
                    tr!("computer.session_batch_unknown_id")
                );
            }
            if matches!(step, Action::Fill(..) | Action::Check(..)) {
                ensure!(
                    satisfied(step, &tree)?,
                    "{}",
                    tr!("computer.session_batch_changed_final")
                );
            }
        }
        crate::timing::mark("form_readback_verified");
        Ok(
            json!({"message":results.join(" / "),"verified":true,"mutated":mutated,"batch_ms":started.elapsed().as_millis()}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn withdrawing_a_batch_rejects_delayed_receipts_and_requires_new_authority() {
        // Exercise the production Session drop path at the boundary between a
        // committed title edit and a pending checkbox step. No native input.
        let gate = Arc::new(Mutex::new(SessionGate::default()));
        gate.lock().unwrap().enter_control();
        let generation = gate.lock().unwrap().generation();
        let obs = |sequence| Observation {
            generation,
            sequence,
        };
        let (tx, _rx) = mpsc::channel(1);
        let lease = Session {
            gate: gate.clone(),
            tx,
        };
        let fence = Fence(gate.clone(), generation);
        assert!(gate.lock().unwrap().observe(obs(1)));
        assert!(gate.lock().unwrap().admit(obs(1)));
        let mut title = "蓝天".to_owned();
        let mut grid = false;
        let correction = "OK，我不需要了，改成把标题填成白云";
        assert!(crate::interruption::early("OK 我不需要了"));
        drop(lease);
        assert!(fence.check().is_err());
        let mut guard = gate.lock().unwrap();
        assert!(!guard.observe(obs(2)));
        if guard.admit(obs(2)) {
            grid = true
        }
        assert!(!grid);
        let Some(crate::interruption::Request::Replace(next)) =
            crate::interruption::parse(correction)
        else {
            panic!("no replacement")
        };
        let (_, Intent::Act(Action::Fill(label, value)), _) =
            crate::mandarin::controls(next).unwrap()
        else {
            panic!("unexpected plan")
        };
        assert_eq!(label, "标题");
        assert_eq!(title, "蓝天");
        guard.resume_guidance();
        assert!(!guard.admit(obs(1)));
        guard.enter_control();
        assert!(!guard.admit(obs(2)));
        let fresh = Observation {
            generation: guard.generation(),
            sequence: 1,
        };
        assert!(guard.observe(fresh));
        assert!(guard.admit(fresh));
        title = value;
        assert_eq!(title, "白云");
        assert!(!grid);
        assert!(!guard.admit(fresh));
    }
    #[test]
    fn explicit_check_never_inverts_an_already_enabled_control() {
        let tree = |checked| json!({"root":{"accessibility_available":true,"elements":[{"role":"CheckBox","name":"网格","checked":checked,"enabled":true,"offscreen":false,"is_password":false,"element_identity":"control"}]}});
        let step = Action::Check("网格".into(), true);
        assert!(satisfied(&step, &tree(true)).unwrap());
        assert!(!satisfied(&step, &tree(false)).unwrap());
        assert!(!satisfied(&Action::Toggle("网格".into()), &tree(true)).unwrap());
        assert!(verify(&step, &tree(false), &tree(true)).unwrap().0);
        assert!(!verify(&step, &tree(true), &tree(false)).unwrap().0);
    }
    #[test]
    fn pointer_uses_observation_pixels() {
        let s = json!({"coordinate_space":{"width":900,"height":450,"dpi_scale":2.0}});
        assert_eq!(point(41, &s).unwrap(), json!({"x":450,"y":225}));
        assert!(point(0, &s).is_err());
    }
    #[test]
    fn zoom_uses_live_physical_rect_and_scaled_observation() {
        let rect = [-1800, 40, 1800, 900];
        let s = json!({"coordinate_space":{"width":900,"height":450,"kind":"exact_window_image_pixels","source_rect":rect}});
        let g = Grid::new(rect).zoom(1).unwrap();
        assert_eq!(g.visible, [-1800, 40, 200, 100]);
        assert_eq!(g.pixel(41, &s).unwrap(), json!({"x":50,"y":25}));
        assert!(g.zoom(3).is_err());
        assert!(!g.valid([0, 0, 1800, 900]));
    }
    #[test]
    fn hidden_secret_or_non_unique_never_resolves() {
        let node = json!({"name":"OK","role":"Button","enabled":true,"is_password":false,"offscreen":false});
        let mut s = json!({"root":{"accessibility_available":true,"elements":[node,node]}});
        assert!(pick(&s, "ok").is_err());
        s["root"]["elements"][1]["role"] = json!("Text");
        assert_eq!(pick(&s, "ok").unwrap()["role"], "Button");
        s["root"]["elements"][0]["is_password"] = json!(true);
        s["root"]["elements"][1]["offscreen"] = json!(true);
        assert!(pick(&s, "ok").is_err());
        s["root"]["truncated"] = json!(true);
        assert!(pick(&s, "ok").is_err());
    }
    #[test]
    fn non_mutating_actions_are_classified_separately_from_edits() {
        assert!(!is_mutating_action(&Action::Point("move", 10)));
        assert!(!is_mutating_action(&Action::Scroll(-3)));
        assert!(!is_mutating_action(&Action::Horizontal(2)));
        assert!(!is_mutating_action(&Action::Modified(
            vec!["Shift".into()],
            Box::new(Action::Scroll(1))
        )));
        assert!(is_mutating_action(&Action::Fill(
            "Title".into(),
            "A".into()
        )));
        assert!(is_mutating_action(&Action::Check("Grid".into(), true)));
        assert!(is_mutating_action(&Action::Click("OK".into())));
        assert!(is_mutating_action(&Action::Point("click", 10)));
    }
}
