//! Bind a short model-selected numeric edit to visible controls in a newly
//! launched source window. Accessibility is used only as a read channel.
//! Keyboard input still passes through the normal foreground pixel task.
use super::{Frame, InputWindow, Lease, Scope, Turn, running, timing};
use crate::{cua::Target, voice::Mode};
use crate::{
    intent::{Action, Intent, normalize},
    preferences, session,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

/// While the planner looks at a selected object, collect a local, read-only
/// view of the exact same editor. This cannot authorize input or reveal the
/// control tree to the model. Drop the unused lease when it is not claimed.
pub(super) struct Probe(oneshot::Sender<oneshot::Sender<(Lease, Value)>>);

impl Probe {
    pub(super) fn start(target: &Target, frame: &Frame, mut mode: watch::Receiver<Mode>) -> Self {
        let mut target = target.clone();
        target.title = frame.title.clone();
        let (request, claim) = oneshot::channel::<oneshot::Sender<(Lease, Value)>>();
        tokio::spawn(async move {
            if running(&mode).is_err() {
                return;
            }
            timing::mark("numeric_probe_started");
            let Ok(mut reader) = Lease::start(target, Scope::Guide).await else {
                return;
            };
            let started = Instant::now();
            if let Ok(tree) = read(&mut reader, &mode, None).await {
                timing::mark("numeric_probe_ready");
                let response = tokio::select! {
                    biased;
                    _=mode.changed()=>None,
                    grant=claim=>grant.ok(),
                    _=tokio::time::sleep(Duration::from_secs(12))=>None,
                };
                if let Some(send) = response
                    && started.elapsed() < Duration::from_secs(12)
                    && running(&mode).is_ok()
                {
                    match send.send((reader, tree)) {
                        Ok(()) => return,
                        Err((released, _)) => reader = released,
                    }
                }
            }
            let _ = reader.stop().await;
            timing::mark("numeric_probe_released");
        });
        Self(request)
    }
    async fn claim(self) -> Option<(Lease, Value)> {
        let (tx, rx) = oneshot::channel();
        self.0.send(tx).ok()?;
        rx.await.ok()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fields {
    fields: Vec<Number>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Number {
    label: String,
    before: f64,
    value: f64,
}

impl Number {
    fn keys(&self, advance: bool) -> Vec<Value> {
        let mut inputs = Vec::with_capacity(2);
        if self.before != self.value {
            // Never inject Select All here. In some desktop editors Ctrl+A
            // toggles a dock even while accessibility reports an edit focus.
            inputs.push(json!({"action":"type","text":self.value.to_string()}));
        }
        if advance || !inputs.is_empty() {
            inputs.push(json!({"action":"keypress","keys":[if advance{"Tab"}else{"Enter"}]}));
        }
        inputs
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Control {
    identity: String,
    point: [u32; 2],
}

fn decimal(number: f64) -> bool {
    number.is_finite()
        && number.abs() <= 1_000_000.
        && number
            .to_string()
            .split_once('.')
            .is_none_or(|(_, frac)| frac.len() <= 6)
}

fn center(bounds: &Value, rect: [i32; 4]) -> Result<[u32; 2]> {
    let [x, y, width, height] = rect.map(f64::from);
    let get = |k: &str| {
        bounds[k]
            .as_f64()
            .context(tr!("computer.numbers_geometry_missing"))
    };
    let (left, top) = (get("x")? - x, get("y")? - y);
    let (w, h) = (get("width")?, get("height")?);
    ensure!(
        w >= 6. && h >= 6. && left >= 0. && top >= 0. && left + w <= width && top + h <= height,
        "{}",
        tr!("computer.numbers_field_outside")
    );
    Ok([
        (left + w * 0.5).floor() as u32,
        (top + h * 0.5).floor() as u32,
    ])
}

impl Fields {
    pub(super) fn from_items(items: Vec<(String, f64, f64)>) -> Result<Self> {
        let fields = Self {
            fields: items
                .into_iter()
                .map(|(label, before, value)| Number {
                    label,
                    before,
                    value,
                })
                .collect(),
        };
        fields.validate()?;
        Ok(fields)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            (2..=4).contains(&self.fields.len()),
            "{}",
            tr!("computer.numbers_group_only")
        );
        let mut seen = HashSet::new();
        for f in &self.fields {
            let label = normalize(&f.label);
            ensure!(
                !label.is_empty()
                    && f.label.chars().count() <= 64
                    && f.label
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -_".contains(c))
                    && !["mel", "console", "python", "powershell", "控制台", "代码"] // i18n-allow
                        .iter()
                        .any(|v| label.contains(v))
                    && seen.insert(label)
                    && decimal(f.value)
                    && decimal(f.before)
                    && preferences::direct(
                        &Intent::Act(Action::Fill(f.label.clone(), f.value.to_string())),
                        true,
                        false,
                        false
                    ),
                "{}",
                tr!("computer.numbers_group_unverified")
            );
        }
        ensure!(
            self.fields.iter().any(|f| f.before != f.value),
            "{}",
            tr!("computer.numbers_already_satisfied")
        );
        Ok(())
    }

    /// After each commit check *all* controls, including later siblings.
    /// A provider may mirror a write to a selected neighbor.
    fn inspect(
        &self,
        state: &Value,
        pid: u32,
        rect: [i32; 4],
        completed: usize,
        focus: Option<usize>,
    ) -> Result<Vec<Control>> {
        let mut ids = HashSet::new();
        let mut points = HashSet::new();
        let mut result = Vec::new();
        for (i, field) in self.fields.iter().enumerate() {
            let item = session::pick(state, &field.label)?;
            ensure!(
                item["role"] == "Edit"
                    && item["process_id"] == pid
                    && item["policy_tier"] == "task_grant"
                    && item["bounds_coordinate_mismatch"] == false
                    && item["value_pattern_available"] == true
                    && item["is_password"] == false,
                "{}",
                tr!("computer.numbers_field_unverified")
            );
            let identity = item["element_identity"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context(tr!("computer.numbers_field_missing"))?;
            let point = center(&item["bounds"], rect)?;
            ensure!(
                ids.insert(identity) && points.insert(point),
                "{}",
                tr!("computer.numbers_field_dup")
            );
            if let Some(selected) = focus {
                ensure!(
                    (item["focused"] == true) == (i == selected),
                    "{}",
                    tr!("computer.numbers_focus_changed")
                );
            }
            let actual = item["value"]
                .as_str()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .context(tr!("computer.numbers_field_read_failed"))?;
            let expected = if i < completed {
                field.value
            } else {
                field.before
            };
            ensure!(
                actual == expected,
                "{}",
                tr!("computer.numbers_readback_mismatch", label = field.label)
            );
            result.push(Control {
                identity: identity.into(),
                point,
            });
        }
        let vertical = result.windows(2).all(|pair| {
            pair[0].point[0].abs_diff(pair[1].point[0]) <= 4
                && (6..=100).contains(&pair[1].point[1].saturating_sub(pair[0].point[1]))
        });
        let horizontal = result.windows(2).all(|pair| {
            pair[0].point[1].abs_diff(pair[1].point[1]) <= 4
                && (6..=360).contains(&pair[1].point[0].saturating_sub(pair[0].point[0]))
        });
        ensure!(
            vertical || horizontal,
            "{}",
            tr!("computer.numbers_order_required")
        );
        Ok(result)
    }

    pub(super) async fn apply(
        &self,
        turn: &mut Turn<'_>,
        visual: &mut Lease,
        frame: &Frame,
        actions: &mut usize,
        probe: Option<Probe>,
    ) -> Result<()> {
        self.validate()?;
        ensure!(
            cfg!(windows)
                && turn
                    .exchange
                    .as_ref()
                    .is_some_and(|stage| stage.source_editor(&visual.target)),
            "{}",
            tr!("computer.numbers_group_target")
        );
        let mut target = visual.target.clone();
        target.title = frame.title.clone();
        running(turn.mode)?;
        let prepared = if let Some(probe) = probe {
            probe.claim().await
        } else {
            None
        };
        running(turn.mode)?;
        let (mut reader, state) = if let Some((reader, state)) = prepared {
            timing::mark("numeric_probe_claimed");
            (reader, Some(state))
        } else {
            (Lease::start(target.clone(), Scope::Guide).await?, None)
        };
        let result = async {
            ensure!(
                reader.target.same_window(&target),
                "{}",
                tr!("computer.numbers_preread_window_changed")
            );
            let baseline = match state {
                Some(tree) => tree,
                None => read(&mut reader, turn.mode, None).await?,
            };
            self.edit(turn, visual, frame, actions, &mut reader, baseline)
                .await
        }
        .await;
        let cleanup = reader.stop().await;
        result?;
        cleanup
    }

    async fn edit(
        &self,
        turn: &mut Turn<'_>,
        visual: &mut Lease,
        frame: &Frame,
        actions: &mut usize,
        reader: &mut Lease,
        mut state: Value,
    ) -> Result<()> {
        let fields = self.inspect(&state, visual.target.pid, frame.rect, 0, None)?;
        timing::mark("numeric_controls_resolved");
        let mut focus = None;
        for (i, field) in self.fields.iter().enumerate() {
            if field.before == field.value && focus.is_none() {
                continue;
            }
            if focus != Some(i) {
                let [x, y] = fields[i].point;
                let input = InputWindow::acquire(
                    turn.emit,
                    &turn.updates,
                    Some(frame.rect),
                    None,
                    visual.guide_overlay().is_some(),
                )
                .await?;
                let current = frame.refresh(visual).await?;
                ensure!(
                    frame.same_surface(&current),
                    "{}",
                    tr!("computer.numbers_window_changed")
                );
                send(
                    turn,
                    visual,
                    &current,
                    actions,
                    json!({"action":"click","x":x,"y":y,"button":"left"}),
                )
                .await?;
                drop(input);
                state = read(reader, turn.mode, Some(&state)).await?;
                ensure!(
                    self.inspect(&state, visual.target.pid, frame.rect, i, Some(i))? == fields,
                    "{}",
                    tr!("computer.numbers_changed")
                );
            }
            let following = self.fields[i + 1..].iter().any(|f| f.value != f.before);
            focus = following.then_some(i + 1);
            {
                let _clear = InputWindow::acquire(
                    turn.emit,
                    &turn.updates,
                    Some(frame.rect),
                    None,
                    visual.guide_overlay().is_some(),
                )
                .await?;
                for action in field.keys(following) {
                    let current = Frame::read(visual).await?;
                    ensure!(
                        frame.same_window(&current),
                        "{}",
                        tr!("computer.numbers_window_moved")
                    );
                    send(turn, visual, &current, actions, action).await?;
                }
            }
            state = read(reader, turn.mode, Some(&state)).await?;
            ensure!(
                self.inspect(&state, visual.target.pid, frame.rect, i + 1, focus)? == fields,
                "{}",
                tr!("computer.numbers_field_changed")
            );
            timing::mark("numeric_step_verified");
        }
        timing::mark("numeric_group_verified");
        Ok(())
    }
}

async fn read(
    reader: &mut Lease,
    mode: &watch::Receiver<Mode>,
    previous: Option<&Value>,
) -> Result<Value> {
    running(mode)?;
    let tree = reader
        .call(
            "accessibility_snapshot",
            json!({"disable_diff":true,"max_nodes":1700,"max_depth":34}),
        )
        .await?;
    running(mode)?;
    ensure!(
        reader.target.matches(&tree["target"])
            && tree["target"]["window_title"] == reader.target.title
            && tree["observation_id"].is_string()
            && previous.is_none_or(|old| old["observation_id"] != tree["observation_id"]),
        "{}",
        tr!("computer.numbers_new_observation")
    );
    Ok(tree)
}

async fn send(
    turn: &mut Turn<'_>,
    visual: &mut Lease,
    frame: &Frame,
    actions: &mut usize,
    mut action: Value,
) -> Result<()> {
    action["input_kind"] = json!("raw_input");
    action["delivery_mode"] = json!("foreground");
    action["intent"] = json!("Edit one verified numeric field in a temporary document");
    running(turn.mode)?;
    if turn.updates.merge(&mut turn.goal) {
        bail!("{}", tr!("computer.numbers_interrupted"));
    }
    turn.input_attempted = true;
    (turn.emit)(json!({"op":"computer_dispatch"}));
    timing::mark("dispatch_requested");
    let receipt = visual
        .call(
            "execute_action",
            json!({"observation_id":frame.id,"action":action}),
        )
        .await?;
    ensure!(
        receipt["success"] == true && receipt["status"] == "succeeded",
        "{}",
        tr!("computer.numbers_group_warning")
    );
    timing::mark("dispatch_ack");
    *actions += 1;
    running(turn.mode)
}

#[cfg(test)]
mod tests;
