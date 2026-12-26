//! A model may plan placements together after its first successful creation.
//! Only the host can refer back to the one observed tool. The wire format
//! cannot select another button, window, key, script or path.
use super::{
    Fields, Frame, InputWindow, Lease, Number, Probe, Turn, open, read_for, running, send, timing,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::computer) struct Series {
    first: String,
    labels: Vec<String>,
    before: Vec<f64>,
    rows: Vec<Vec<f64>>,
}

pub(in crate::computer) struct Origin {
    point: [u32; 2],
    patch: Vec<u8>,
    rect: [i32; 4],
    prior_title: String,
    goal: String,
    count: usize,
}

/// The planner supplies meaning. This check only restricts repetition to an
/// unambiguous, explicit quantity in the original user instruction.
fn quantity(goal: &str) -> Option<usize> {
    let flat = crate::intent::normalize(goal);
    if goal.contains(['\n', '?', '？'])
        || [
            "不要",
            "不用",
            "别再",
            "改为",
            "改成",
            "或者",
            "取消",
            "停止",
            "再创建",
            "再做",
            "最多",
            "至少",
            "大约",
            "左右",
            "don't",
            "donot",
            "about",
            "instead",
        ]
        .iter()
        .any(|s| flat.contains(s))
    {
        return None;
    }
    let mut count = None;
    let mut accept = |n: u8| -> Option<()> {
        let n = usize::from(n);
        if !(2..=12).contains(&n) || count.is_some_and(|v| v != n) {
            return None;
        }
        count = Some(n);
        Some(())
    };
    for (i, _) in flat.match_indices(['个', '件', '颗', '只', '组', '座', '根']) {
        let raw = &flat[..i];
        let prefix = raw.trim_end_matches(|c: char| {
            c.is_ascii_digit() || "零一二两三四五六七八九十百千万".contains(c)
        });
        let number = &raw[prefix.len()..];
        if !number.is_empty() {
            if prefix.ends_with(['.', '-', '第']) {
                return None;
            }
            accept(if number == "两" {
                2
            } else {
                crate::intent::cell(number)?
            })?;
        }
    }
    if goal.is_ascii() {
        for word in goal.split_whitespace().map(|w| w.to_ascii_lowercase()) {
            let word = word.trim_matches([',', ';', '.']);
            if !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) {
                accept(word.parse().ok()?)?;
            } else if let Some(n) = crate::intent::cell(word) {
                accept(n)?;
            }
        }
    }
    count
}

impl Origin {
    pub(in crate::computer) fn after_first_click(
        before: &Frame,
        action: &Value,
        goal: &str,
    ) -> Option<Self> {
        if action["action"] != "click"
            || action["button"] != "left"
            || action.get("modifiers").is_some()
        {
            return None;
        }
        let count = quantity(goal)?;
        let point = [
            u32::try_from(action["x"].as_u64()?).ok()?,
            u32::try_from(action["y"].as_u64()?).ok()?,
        ];
        Some(Self {
            point,
            patch: before.patch(point)?,
            rect: before.rect,
            prior_title: before.title.clone(),
            goal: goal.into(),
            count,
        })
    }
    pub(in crate::computer) fn instruct(&self, prompt: &mut String, frame: &Frame, goal: &str) {
        if self.goal == goal && frame.rect == self.rect && frame.title != self.prior_title {
            prompt.push_str(&format!(r#"
After your FIRST creation click: if the requested first item now exists, has a numbered name ending in 1, and the same creation button should be used for all remaining items, prefer ONE numeric_series plan. Include exactly {} rows INCLUDING the item you just created. Use its visible name, the exact 2-4 adjacent numeric field labels in Tab order, and the current initial values. Plan all different placements yourself from the user's entire request. The host rechecks the button and inspects every new item after each click. Example shape for two items: {{"action":"numeric_series","first":"Item1","labels":["Position X","Position Y"],"before":[0,0],"rows":[[-4,2],[3,6]]}}. Never propose this after a selection, destructive action or if unsure. Otherwise continue one inspected step at a time."#,self.count));
        }
    }
}

#[derive(PartialEq, Debug)]
struct Tool {
    name: String,
    automation_id: String,
    bounds: Value,
}

fn visible(item: &Value, pid: u32) -> bool {
    item["process_id"] == pid
        && item["enabled"] == true
        && item["offscreen"] == false
        && item["is_password"] == false
        && item["bounds_coordinate_mismatch"] == false
}
fn tool(state: &Value, origin: &Origin, pid: u32, item_name: &str) -> Result<Tool> {
    let root = &state["root"];
    ensure!(
        root["accessibility_available"] == true
            && root["truncated"] == false
            && root["degraded"] != true,
        "工具栏信息不完整"
    );
    let items = root["elements"].as_array().context("缺少工具栏信息")?;
    ensure!(
        items
            .iter()
            .any(|e| visible(e, pid) && e["role"] == "Edit" && e["name"] == item_name),
        "未核实当前对象名称，停止批量操作"
    );
    let x = f64::from(origin.rect[0]) + f64::from(origin.point[0]);
    let y = f64::from(origin.rect[1]) + f64::from(origin.point[1]);
    let mut buttons = items.iter().filter(|e| {
        e["role"] == "Button" && visible(e, pid) && {
            let b = &e["bounds"];
            let within = |p: f64, k: &str, d: &str| {
                b[k].as_f64().zip(b[d].as_f64()).is_some_and(|(a, n)| {
                    (20.0..=120.0).contains(&n) && (p - (a + n / 2.)).abs() <= n * 0.35
                })
            };
            within(x, "x", "width") && within(y, "y", "height")
        }
    });
    let button = buttons
        .next()
        .context("原点击位置没有唯一可核实的工具按钮")?;
    ensure!(
        buttons.next().is_none()
            && button["policy_tier"] == "task_grant"
            && button["invoke_pattern_available"] == true,
        "原工具按钮不唯一或不可用"
    );
    let name = button["name"].as_str().context("工具按钮没有名称")?;
    let id = button["automation_id"]
        .as_str()
        .context("工具按钮没有标识")?;
    ensure!(
        !name.trim().is_empty()
            && !id.trim().is_empty()
            && name.len() <= 192
            && ![
                "delete", "remove", "close", "save", "export", "script", "command", "send", "删除",
                "清空", "关闭", "保存", "导出", "执行", "脚本", "命令", "发送"
            ]
            .iter()
            .any(|bad| name.to_lowercase().contains(bad)),
        "不是可批量使用的创建工具"
    );
    Ok(Tool {
        name: name.into(),
        automation_id: id.into(),
        bounds: button["bounds"].clone(),
    })
}

struct Plan {
    stem: String,
    title: String,
    groups: Vec<Fields>,
}

impl Series {
    fn plan(&self, origin: &Origin, title: &str) -> Result<Plan> {
        let axes = self.labels.len();
        ensure!(
            (2..=4).contains(&axes) && self.before.len() == axes && self.rows.len() == origin.count,
            "语音数量或数值列与计划不一致"
        );
        let stem = self
            .first
            .strip_suffix('1')
            .context("需要从第一个对象开始")?;
        let doc = title
            .strip_suffix(&self.first)
            .context("窗口标题与第一个对象不符")?;
        ensure!(
            title != origin.prior_title
                && !doc.is_empty()
                && doc.ends_with(char::is_whitespace)
                && !stem.is_empty()
                && stem.len() <= 96
                && !stem.ends_with(|c: char| c.is_ascii_digit())
                && stem.chars().all(|c| c.is_alphanumeric() || c == '_'),
            "创建序列的对象名称不明确"
        );
        let mut groups = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            ensure!(
                row.len() == axes && !self.rows[..i].contains(row),
                "批量数值有缺失或位置重复"
            );
            let group = Fields {
                fields: self
                    .labels
                    .iter()
                    .enumerate()
                    .map(|(j, label)| Number {
                        label: label.clone(),
                        before: self.before[j],
                        value: row[j],
                    })
                    .collect(),
            };
            group.validate()?;
            groups.push(group);
        }
        Ok(Plan {
            stem: stem.into(),
            title: doc.into(),
            groups,
        })
    }

    pub(in crate::computer) async fn apply(
        &self,
        turn: &mut Turn<'_>,
        visual: &mut Lease,
        frame: Frame,
        actions: &mut usize,
        probe: Option<Probe>,
        origin: Origin,
    ) -> Result<Frame> {
        ensure!(
            *actions == 1 && turn.goal == origin.goal && frame.rect == origin.rect,
            "首个动作或目标已改变"
        );
        let plan = self.plan(&origin, &frame.title)?;
        let (mut reader, tree) = open(turn, visual, &frame, probe).await?;
        let mut batch = Batch {
            turn,
            visual,
            reader: &mut reader,
            actions,
            origin: &origin,
        };
        let result = batch.execute(&plan, frame, tree).await;
        reader.stop().await?;
        result
    }
}

struct Batch<'a, 'turn> {
    turn: &'a mut Turn<'turn>,
    visual: &'a mut Lease,
    reader: &'a mut Lease,
    actions: &'a mut usize,
    origin: &'a Origin,
}

impl Batch<'_, '_> {
    async fn execute(&mut self, plan: &Plan, mut frame: Frame, mut tree: Value) -> Result<Frame> {
        let pid = self.visual.target.pid;
        let original = tool(&tree, self.origin, pid, &format!("{}1", plan.stem))?;
        timing::mark("numeric_series_started");
        for (i, group) in plan.groups.iter().enumerate() {
            let name = format!("{}{}", plan.stem, i + 1);
            let title = format!("{}{name}", plan.title);
            if i > 0 {
                self.turn.budget.step()?;
                timing::mark("numeric_series_next");
                frame = self.create(&frame, &title).await?;
                tree = read_for(self.reader, self.turn.mode, Some(&tree), &title).await?;
            }
            ensure!(
                tree["target"]["window_title"] == title
                    && tool(&tree, self.origin, pid, &name)? == original,
                "当前对象或创建工具已经改变"
            );
            super::super::status(
                self.turn.emit,
                &format!("正在核对 {name} · {}/{}", i + 1, plan.groups.len()),
            );
            tree = group
                .edit(
                    self.turn,
                    self.visual,
                    &frame,
                    self.actions,
                    self.reader,
                    tree,
                )
                .await?;
            ensure!(
                tool(&tree, self.origin, pid, &name)? == original,
                "对象或工具栏在输入期间改变"
            );
        }
        timing::mark("numeric_series_verified");
        Ok(frame)
    }

    async fn create(&mut self, last: &Frame, title: &str) -> Result<Frame> {
        let _clear = InputWindow::acquire(self.turn.emit);
        let current = Frame::settled(self.visual, Some(last)).await?;
        ensure!(
            last.same_window(&current)
                && current.rect == self.origin.rect
                && current.patch(self.origin.point).as_ref() == Some(&self.origin.patch),
            "原工具图标或窗口位置已改变"
        );
        let fresh = current.refresh(self.visual).await?;
        ensure!(current.same_surface(&fresh), "工具栏发生变化，未继续创建");
        let [x, y] = self.origin.point;
        send(
            self.turn,
            self.visual,
            &fresh,
            self.actions,
            json!({"action":"click","button":"left","x":x,"y":y}),
        )
        .await?;
        // Wait for the *next* selected object. Never send this click again.
        let start = Instant::now();
        loop {
            running(self.turn.mode)?;
            let next = Frame::read(self.visual).await?;
            ensure!(
                next.rect == self.origin.rect && next.size == last.size,
                "窗口位置已改变"
            );
            if next.title == title {
                let ready = Frame::settled(self.visual, None).await?;
                ensure!(
                    ready.same_window(&next) && ready.changed(&current),
                    "没有核实下一项"
                );
                return Ok(ready);
            }
            ensure!(
                next.title == current.title && start.elapsed() < Duration::from_secs(3),
                "未能核实下一对象，未重复创建"
            );
            tokio::time::sleep(Duration::from_millis(45)).await;
        }
    }
}

#[cfg(test)]
mod tests;
