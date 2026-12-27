//! A worker owns the exact-window lease. No screen contents leave this module.
use crate::{
    Emit,
    computer::envelope,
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
pub(crate) use verifier::{Standby, warm};

pub(crate) enum Prepared {
    Field(Box<FieldRead>),
    Controls(Box<Lease>, Standby),
}
impl Prepared {
    pub(crate) fn lease(&mut self) -> &mut Lease {
        match self {
            Self::Field(read) => &mut read.lease,
            Self::Controls(lease, _) => lease,
        }
    }
}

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
            "已停止，未发送后续操作"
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
        prepared: Option<Prepared>,
        live_envelope_id: Option<String>,
    ) -> Self {
        let (tx, mut rx) = mpsc::channel::<(Intent, String)>(1);
        let gate = Arc::new(Mutex::new(SessionGate::default()));
        let local = gate.clone();
        tokio::spawn(async move {
            let mut reader = None;
            let opened = match prepared {
                Some(Prepared::Field(field)) => field.bind(&target, scope).await,
                Some(Prepared::Controls(mut lease, standby)) => {
                    if scope == Scope::Controls && lease.target.same_window(&target) {
                        crate::timing::mark("controls_lease_reused");
                        reader = Some(standby);
                        Ok((*lease, None))
                    } else {
                        let _ = lease.stop().await;
                        Err(anyhow::anyhow!("预备控件窗口与当前授权不符，未执行"))
                    }
                }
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
                emit(
                    json!({"op":"bound","binding":label,"message":"已绑定窗口，请说出或输入指令"}),
                );
            }
            let mut machine = Machine {
                emit: emit.clone(),
                scope,
                gate: local,
                reader,
                read,
                seq: 0,
                pending: None,
                grid: None,
                live_envelope_id,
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
                        result["elapsed"] = json!(start.elapsed().as_millis());
                        emit(result)
                    }
                    Err(e) => {
                        machine.pending = None;
                        machine.grid = None;
                        let failed = e.is::<TransportError>();
                        emit(
                            json!({"op":if failed{"lost"}else{"result"},"warning":true,"message":format!("{e:#}")}),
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
            .map_err(|_| anyhow::anyhow!("窗口忙或已断开，请重新选择目标"))
    }
}

#[derive(Debug)]
struct TransportError;
impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "窗口连接已关闭，请先核对结果")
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
    emit: Emit,
    gate: Arc<Mutex<SessionGate>>,
    scope: Scope,
    reader: Option<Standby>,
    read: Option<field_read::Evidence>,
    seq: u64,
    pending: Option<Pending>,
    grid: Option<Grid>,
    live_envelope_id: Option<String>,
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
            "请重新显示完整网格"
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
            "网格已经很小，请直接说出编号"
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
            "网格过期或窗口尺寸已改变"
        );
        let axis = |key: &str, i: usize, cell: u8| -> Result<u64> {
            let pixels = s["coordinate_space"][key]
                .as_u64()
                .filter(|v| (9..100000).contains(v))
                .context("尺寸无效")?;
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
        "此窗口未提供控件，需手动切换至键鼠模式"
    );
    Ok(tree["root"]["elements"]
        .as_array()
        .context("未找到控件列表")?)
}
pub(crate) fn pick<'a>(tree: &'a Value, name: &str) -> Result<&'a Value> {
    let key = normalize(name);
    ensure!(
        !key.is_empty() && tree["root"]["truncated"] != true,
        "控件名称为空或列表不完整"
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
        "没有唯一匹配的可用控件「{name}」，可先说“显示控件”"
    );
    Ok(items[0])
}
fn rect(obj: &Value) -> Result<Rect> {
    let [x, y, w, h] =
        ["x", "y", "width", "height"].map(|k| obj[k].as_f64().unwrap_or_default().round() as i32);
    ensure!(w > 0 && h > 0, "窗口尺寸无效");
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
    ensure!(!names.is_empty(), "没有可用的命名控件");
    Ok(names.join(" · ").chars().take(460).collect())
}

fn source(s: &Value) -> Result<Rect> {
    let rect: Rect = serde_json::from_value(s["coordinate_space"]["source_rect"].clone())?;
    ensure!(
        s["coordinate_space"]["kind"] == "exact_window_image_pixels" && rect[2] > 0 && rect[3] > 0,
        "没有目标窗口的有效坐标"
    );
    Ok(rect)
}
fn point(n: u8, s: &Value) -> Result<Value> {
    ensure!((1..=81).contains(&n), "网格编号范围为 1–81");
    let dim = |k: &str, cell: u8| -> Result<u64> {
        let size = s["coordinate_space"][k]
            .as_u64()
            .filter(|n| *n >= 9 && *n < 100000)
            .context("无法使用此窗口尺寸")?;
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
            "无效的多步操作"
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
            "该控件需要额外权限，请手动处理"
        );
        ensure!(
            e["element_identity"].is_string() && e["element_token"].is_string(),
            "缺少目标控件身份"
        );
        match action {
            Action::Fill(..) => ensure!(
                e["value_pattern_available"] == true && e["value"].is_string(),
                "此字段不支持可靠的内容回读"
            ),
            Action::Toggle(_) | Action::Check(..) => {
                ensure!(e["checked"].is_boolean(), "此控件不支持勾选回读")
            }
            Action::Click(_) => {
                ensure!(e["invoke_pattern_available"] == true, "控件不支持后台点击")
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
                "请先说“显示网格”，再按编号操作"
            );
        }
        Ok(json!([rect, s["target"]["window_title"]]))
    }
}

fn params(action: &Action, s: &Value, grid: Option<Grid>) -> Result<Value> {
    if let Action::Modified(modifiers, inner) = action {
        let mut body = params(inner, s, grid)?;
        body["action"]["modifiers"] = json!(modifiers);
        crate::cua::NATIVE.validate_raw(&body["action"])?;
        return Ok(body);
    }
    let coord = |index| grid.context("请先显示网格")?.pixel(index, s);
    let mut body = json!({"observation_id":s["observation_id"]});
    let mut a =
        json!({"action":action.name(),"intent":"DCC SkyDive · user-confirmed voice command"});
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
                a["keys"] = json!([crate::cua::NATIVE.wire_chord(k)?]);
            }
            Action::Sequence(sequence) if !cfg!(windows) => {
                let keys = sequence
                    .iter()
                    .map(|chord| {
                        let keys = chord.split('+').map(str::to_owned).collect::<Vec<_>>();
                        crate::cua::NATIVE.wire_chord(&keys)
                    })
                    .collect::<Result<Vec<_>>>()?;
                a["keys"] = json!(keys);
            }
            Action::Keys(k) | Action::Sequence(k) => a["keys"] = json!(k),
            Action::Hold(keys, duration) => {
                let (key, mods) = keys.split_last().context("按键为空")?;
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
                        ensure!(cfg!(windows), "当前平台无法核实中键点击");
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
        crate::cua::NATIVE.validate_raw(&a)?;
    }
    body["action"] = a;
    Ok(body)
}

fn satisfied(action: &Action, tree: &Value) -> Result<bool> {
    Ok(match action {
        Action::Fill(name, desired) => pick(tree, name)?["value"] == *desired,
        Action::Check(name, desired) => pick(tree, name)?["checked"] == *desired,
        _ => false,
    })
}

pub(crate) fn field_parameters(action: &Action, tree: &Value) -> Result<Value> {
    ensure!(matches!(action, Action::Fill(..)), "需要唯一的文字字段");
    preview(action, tree, None)?;
    let mut body = params(action, tree, None)?;
    body["action"]["intent"] = json!("DCC SkyDive · authorized single-window field edit");
    Ok(body)
}

pub(crate) fn verify(action: &Action, before: &Value, after: &Value) -> Result<(bool, String)> {
    if let Action::Fill(name, _) | Action::Toggle(name) | Action::Check(name, _) = action {
        let a = pick(before, name)?;
        let b = pick(after, name)?;
        ensure!(
            a["element_identity"] == b["element_identity"],
            "目标控件已更换，请手动核对"
        );
        let valid = match action {
            Action::Fill(_, expected) => b["value"] == *expected,
            Action::Check(_, expected) => b["checked"] == *expected,
            Action::Toggle(_) => b["checked"].is_boolean() && b["checked"] != a["checked"],
            _ => false,
        };
        if valid {
            return Ok((true, format!("已回读确认 · {name}")));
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
                format!(
                    "已点击，窗口显示「{}」",
                    name.chars().take(96).collect::<String>()
                ),
            ));
        }
    }
    Ok((
        false,
        "已发送，尚未确认实际效果。请核对窗口，勿重复执行".into(),
    ))
}

impl Machine {
    async fn document(
        &mut self,
        lease: &mut Lease,
        op: &crate::actions::Operation,
        plan: Option<&Pending>,
    ) -> Result<Value> {
        ensure!(self.scope == Scope::Document, "文稿操作需要独立授权");
        let at = Instant::now();
        let generation = self.gate.lock().unwrap().generation();
        let state = lease
            .call("get_window_state", json!({}))
            .await
            .context(TransportError)?;
        ensure!(
            state["state"]["exists"] == true && state["state"]["minimized"] != true,
            "窗口已关闭或最小化"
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
        ensure!(self.gate.lock().unwrap().observe(obs), "已停止");
        if let Some(plan) = plan {
            ensure!(
                plan.at.elapsed() < Duration::from_secs(20) && evidence == plan.before,
                "确认过期或目标已变化，未发送"
            );
            let observed = at.elapsed();
            ensure!(self.gate.lock().unwrap().admit(obs), "已停止");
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
        Ok(json!({"pending":true,"message":caption}))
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
            "窗口观察已过期"
        );
        Ok((v, obs))
    }
    fn receipt_post_snapshot(
        &mut self,
        receipt: &Value,
        before: &Value,
        target: &Target,
    ) -> Result<Option<Value>> {
        let Some(post) = receipt.get("post_snapshot") else {
            return Ok(None);
        };
        if !post.is_object() {
            return Ok(None);
        }
        let observation = post
            .get("observation")
            .filter(|value| value.is_object())
            .unwrap_or(post);
        let observation_id = post
            .get("observation_id")
            .filter(|value| value.is_string())
            .or_else(|| {
                observation
                    .get("observation_id")
                    .filter(|value| value.is_string())
            });
        if observation_id.is_none() {
            return Ok(None);
        }
        if !target.matches(&observation["target"])
            || observation["target"]["window_title"] != target.title
        {
            crate::timing::mark("post_snapshot_rejected");
            return Ok(None);
        }
        if observation_id == before.get("observation_id") {
            crate::timing::mark("post_snapshot_rejected");
            return Ok(None);
        }
        // A structured post snapshot is useful only when it contains the
        // same semantic surface that the verifier would read independently.
        // Missing roots fall back to a fresh DCC-CUA observation.
        if !observation["root"].is_object() {
            return Ok(None);
        }
        let generation = self.gate.lock().unwrap().generation();
        self.seq += 1;
        let obs = Observation {
            generation,
            sequence: self.seq,
        };
        ensure!(self.gate.lock().unwrap().observe(obs), "已停止");
        crate::timing::mark("post_snapshot_readback");
        Ok(Some(observation.clone()))
    }
    async fn run(&mut self, lease: &mut Lease, cmd: Intent, caption: &str) -> Result<Value> {
        let pending = self.pending.take();
        if let Some(read) = self.read.take() {
            // A pre-read is only the comparison baseline. Confirmation below
            // must still observe a new control token and admit it at the gate.
            self.pending = Some(read.admit(cmd, caption)?);
            crate::timing::mark("field_baseline_matched");
            return Ok(json!({"pending":true,"message":caption}));
        }
        if matches!(cmd, Intent::Clear | Intent::Cancel) {
            self.grid = None;
            return Ok(json!({"message":"已清除提示和待确认操作"}));
        }
        if cmd == Intent::Confirm {
            let mut plan = pending.context("没有等待确认的操作")?;
            let fence = Fence(self.gate.clone(), self.gate.lock().unwrap().generation());
            fence.check()?;
            if let Action::Document(op) = &plan.action {
                return self.document(lease, op, Some(&plan)).await;
            }
            ensure!(
                plan.at.elapsed() < Duration::from_secs(20),
                "确认已过期，未发送"
            );
            if self.scope == Scope::Pointer {
                let fresh = lease
                    .call("get_window_state", json!({}))
                    .await
                    .context(TransportError)?;
                ensure!(
                    fresh["state"]["exists"] == true && fresh["state"]["minimized"] != true,
                    "请还原目标窗口"
                );
                if fresh["state"]["foreground"] != true {
                    ensure!(
                        crate::cua::NATIVE.can_activate(),
                        "请先将授权窗口置于前台，再发出指令"
                    );
                    fence.check()?;
                    lease
                        .call("change_window_state", json!({"operation":"activate"}))
                        .await
                        .context(TransportError)?;
                }
            }
            let now = Instant::now();
            let prepared = lease.has_speech_identity();
            if prepared {
                // Keep the native instance check on the bound driver. Do it
                // before minting the one-use accessibility token for this edit.
                lease.revalidate_prepared().await.context(TransportError)?;
                crate::timing::mark("window_instance_verified");
                crate::timing::mark("discovery_complete");
            }
            let (s, obs) = self.observe(lease).await?;
            if prepared {
                ensure!(
                    lease.target.matches(&s["target"])
                        && s["target"]["window_title"] == lease.target.title,
                    "控件与原始窗口不符，未执行"
                );
            }
            let observed = now.elapsed();
            if matches!(self.scope, Scope::Field | Scope::Form) {
                field_read::validate(&plan.action, &s, lease.target.pid)?;
            }
            ensure!(
                plan.at.elapsed() < Duration::from_secs(20)
                    && preview(&plan.action, &s, self.grid)? == plan.before,
                "确认已过期或窗口已变化，操作未发送"
            );
            if let Action::Batch(ref steps) = plan.action {
                return self.batch(lease, steps, &plan.before, s, obs).await;
            }
            if satisfied(&plan.action, &s)? {
                return Ok(
                    json!({"verified":true,"message":"已回读确认，当前状态已符合要求，未重复操作"}),
                );
            }
            let body = params(&plan.action, &s, self.grid)?;
            let verifier = match plan.verifier.take() {
                Some(verifier) => verifier.claim(&plan.before)?,
                None => None,
            };
            self.grid = None;
            ensure!(self.gate.lock().unwrap().admit(obs), "已停止，操作未发送");
            let start = Instant::now();
            crate::timing::mark("dispatch_requested");
            let envelope_id = envelope::dispatch(
                &self.emit,
                &lease.target,
                &s,
                &body["action"],
                self.live_envelope_id.as_deref(),
            );
            let receipt = lease
                .execute_action_with_post_snapshot(body)
                .await
                .context(TransportError)?;
            ensure!(
                receipt["success"] == true && receipt["status"] == "succeeded",
                "执行结果不确定，请手动核对"
            );
            crate::timing::mark("dispatch_ack");
            envelope::receipt(&self.emit, &envelope_id, &receipt);
            let dispatch = start.elapsed();
            let read = Instant::now();
            let after = match verifier {
                Some(ready) => ready.observe().await,
                None => match self.receipt_post_snapshot(&receipt, &s, &lease.target)? {
                    Some(tree) => Ok(tree),
                    None => self.observe(lease).await.map(|(tree, _)| tree),
                },
            }
            .context("已发出操作，回读失败。请手动核对")?;
            fence.check()?;
            if self.scope == Scope::Field {
                field_read::validate(&plan.action, &after, lease.target.pid)?;
            }
            let (verified, message) = verify(&plan.action, &s, &after)?;
            if verified {
                crate::timing::mark("control_readback_verified");
            }
            envelope::terminal(&self.emit, &envelope_id, verified);
            return Ok(
                json!({"message":message,"verified":verified,"warning":!verified,"action":plan.caption,
                "timing":[observed.as_millis(),dispatch.as_millis(),read.elapsed().as_millis()]}),
            );
        }
        match &cmd {
            Intent::Act(Action::Document(op)) => return self.document(lease, op, None).await,
            Intent::Act(a) if matches!(self.scope, Scope::Field | Scope::Form) => {
                ensure!(
                    FieldRead::scope(a)? == self.scope,
                    "本次请求与控件授权不一致"
                );
            }
            Intent::Act(a) => {
                ensure!(
                    self.scope != Scope::Guide,
                    "当前为指导模式，请先明确授权控制"
                );
                ensure!(
                    (self.scope == Scope::Controls) == a.semantic(),
                    "请为此指令选择匹配的模式（控件或键鼠）"
                );
            }
            Intent::List | Intent::Locate(_) => {
                ensure!(self.scope != Scope::Pointer, "查找控件需使用指导或控件模式")
            }
            Intent::Grid | Intent::Zoom(_) => ensure!(self.scope == Scope::Pointer, "请先显示网格"),
            _ => bail!("无效指令"),
        }
        let verifier = match (self.reader.take(), &cmd) {
            (Some(reader), Intent::Act(Action::Fill(name, _))) => reader.select(name.clone()),
            _ => None,
        };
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
                    json!({"message":"请说“点击四十五”或“拖动一到九”","overlay":{"rect":area,"grid":true}}),
                )
            }
            Intent::Zoom(n) => {
                let grid = self.grid.context("请先说“显示网格”")?;
                ensure!(grid.valid(source(&s)?), "窗口已变化，请重新显示网格");
                let zoomed = grid.zoom(n)?;
                self.grid = Some(zoomed);
                Ok(
                    json!({"message":"已细分网格，请说要点击的新编号","overlay":{"rect":zoomed.visible,"grid":true}}),
                )
            }
            Intent::List => Ok(json!({"message":label_list(&s)?})),
            Intent::Locate(name) => {
                let el = pick(&s, &name)?;
                ensure!(
                    el["bounds_coordinate_mismatch"] == false,
                    "控件坐标不可靠，已取消指引"
                );
                let area = rect(&el["bounds"])?;
                Ok(
                    json!({"message":format!("已标出「{name}」"),"overlay":{"rect":area,"grid":false}}),
                )
            }
            Intent::Act(action) => {
                let before = preview(&action, &s, self.grid)?;
                self.pending = Some(Pending {
                    action,
                    before,
                    at: Instant::now(),
                    caption: caption.to_owned(),
                    verifier,
                });
                Ok(
                    json!({"pending":true,"message":format!("「{caption}」 · 请在 20 秒内说“确认”或“取消”")}),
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
        for (i, step) in steps.iter().enumerate() {
            if self.scope == Scope::Form {
                field_read::validate(step, &tree, host.target.pid)?;
            }
            ensure!(
                preview(step, &tree, None)? == before[i],
                "第 {} 步前控件已变化，后续步骤已取消",
                i + 1
            );
            if satisfied(step, &tree)? {
                results.push(format!(
                    "已回读确认 · {} 已符合要求，未重复操作",
                    step.label().unwrap_or_default()
                ));
                continue;
            }
            let body = params(step, &tree, None)?;
            ensure!(self.gate.lock().unwrap().admit(obs), "已停止");
            crate::timing::mark("dispatch_requested");
            let response = host
                .call("execute_action", body)
                .await
                .context(TransportError)?;
            ensure!(
                response["success"] == true && response["status"] == "succeeded",
                "第 {} 步结果不明，已停止",
                i + 1
            );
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
                    json!({"message":format!("{} · 后续操作已停止",results.join(" / ")),"warning":true,"verified":false}),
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
                    "最终控件身份已变化，请核对窗口"
                );
            }
            if matches!(step, Action::Fill(..) | Action::Check(..)) {
                ensure!(
                    satisfied(step, &tree)?,
                    "最终状态有变化，未验证全部步骤，请核对窗口"
                );
            }
        }
        crate::timing::mark("form_readback_verified");
        Ok(
            json!({"message":results.join(" / "),"verified":true,"batch_ms":started.elapsed().as_millis()}),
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
}
