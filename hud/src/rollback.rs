//! Deterministic `< 80 ms` local rollback journal (`ActionJournal`) and spoken
//! undo parser. Allows the user to say "撤回" / "撤销上一步" / "不对，撤回，改成..."
//! or click `[↶ 撤回]` in the HUD without waiting for an LLM round-trip.

use crate::cua::{self, Lease, Scope, Target};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_JOURNAL_ENTRIES: usize = 16;
const MAX_UNDO_AGE: Duration = Duration::from_secs(600);

#[derive(Clone, Debug)]
pub struct ActionEntry {
    pub target: Target,
    pub summary: String,
    pub actions: usize,
    pub recorded_at: Instant,
}

#[derive(Default)]
pub struct ActionJournal {
    entries: VecDeque<ActionEntry>,
}

impl ActionJournal {
    pub fn record(&mut self, target: Target, summary: impl Into<String>, actions: usize) {
        if actions == 0 {
            return;
        }
        self.prune_expired();
        if self.entries.len() >= MAX_JOURNAL_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(ActionEntry {
            target,
            summary: summary.into(),
            actions,
            recorded_at: Instant::now(),
        });
    }

    pub fn can_undo(&self) -> bool {
        self.entries
            .iter()
            .any(|e| e.recorded_at.elapsed() <= MAX_UNDO_AGE)
    }

    pub fn pop_latest(&mut self) -> Option<ActionEntry> {
        self.prune_expired();
        self.entries.pop_back()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn prune_expired(&mut self) {
        while self
            .entries
            .front()
            .is_some_and(|e| e.recorded_at.elapsed() > MAX_UNDO_AGE)
        {
            self.entries.pop_front();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoCommand {
    Pure { steps: usize },
    WithFollowup { steps: usize, followup: String },
}

fn parse_step_count(fragment: &str) -> usize {
    if fragment.contains('三') || fragment.contains('3') || fragment.contains("three") {
        3
    } else if fragment.contains('两')
        || fragment.contains('二')
        || fragment.contains('2')
        || fragment.contains("two")
    {
        2
    } else {
        1
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if let Some(rest) = s.strip_prefix(prefix) {
        return Some(rest);
    }
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .and_then(|_| s.get(prefix.len()..))
}

/// Parse natural Chinese or English rollback utterances without false-triggering
/// on questions ("怎么撤回？"). Supports compound corrections like
/// "不对，撤回，改成五个红色小球".
pub fn parse_undo_command(raw: &str) -> Option<UndoCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if trimmed.ends_with(['?', '？']) {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if [
        "怎么",
        "如何",
        "能不能",
        "可以吗",
        "为什么",
        "how to",
        "can you undo if",
    ]
    .iter()
    .any(|q| lower.contains(q))
    {
        return None;
    }

    // Strip leading conversational interjections ("不对，", "错了，", "等一下，")
    let mut body = trimmed;
    for lead in [
        "不对，",
        "不对,",
        "不对 ",
        "错了，",
        "错了,",
        "错了 ",
        "哎不对，",
        "等下，",
        "等一下，",
        "no, ",
        "oops, ",
        "wait, ",
    ] {
        if let Some(rest) = strip_prefix_ci(body, lead) {
            body = rest.trim_start();
            break;
        }
    }

    let prefixes = [
        "撤回刚才那一步",
        "撤回刚才那步",
        "撤销刚才那一步",
        "撤销刚才那步",
        "撤回上一步",
        "撤销上一步",
        "撤回两步",
        "撤销两步",
        "回退两步",
        "回退三步",
        "撤回三步",
        "回退一步",
        "回退上一步",
        "退回去",
        "退回上一步",
        "帮我撤回",
        "帮我撤销",
        "撤回",
        "撤销",
        "undo last step",
        "undo two steps",
        "undo three steps",
        "undo that",
        "undo last",
        "undo",
    ];

    let (matched_prefix, raw_after) = prefixes
        .iter()
        .find_map(|&p| strip_prefix_ci(body, p).map(|rest| (p, rest)))?;
    let steps = parse_step_count(matched_prefix);
    let after = raw_after.trim_start();

    // Check optional trailing step count ("一步" / "两步" / "一下")
    let mut extra_steps = 1usize;
    let after = [
        ("刚才的操作", 1usize),
        ("刚才那步", 1),
        ("上一步", 1),
        ("两步", 2),
        ("三步", 3),
        ("一步", 1),
        ("一下", 1),
    ]
    .iter()
    .find_map(|&(suffix, n)| {
        after.strip_prefix(suffix).map(|rest| {
            extra_steps = n;
            rest.trim_start()
        })
    })
    .unwrap_or(after);
    let total_steps = steps.max(extra_steps);

    let cleaned_tail = after
        .trim_start_matches(['，', ',', '。', '.', '；', ';', '！', '!', ' '])
        .trim();
    if cleaned_tail.is_empty() {
        return Some(UndoCommand::Pure { steps: total_steps });
    }

    // Compound correction: "撤回，改成五个小球" / "撤回，然后换成黑体"
    let followup = cleaned_tail
        .strip_prefix("然后")
        .or_else(|| cleaned_tail.strip_prefix("再"))
        .or_else(|| cleaned_tail.strip_prefix("重新"))
        .unwrap_or(cleaned_tail)
        .trim();
    if followup.chars().count() >= 2 {
        return Some(UndoCommand::WithFollowup {
            steps: total_steps,
            followup: followup.to_owned(),
        });
    }
    None
}

/// Dispatch deterministic guarded Undo (`Ctrl+Z` / `Cmd+Z`) directly to the
/// recorded target window via `dcc-cua` without invoking any LLM.
pub async fn execute_undo(entry: &ActionEntry, requested_steps: usize) -> Result<String> {
    let binding = (entry.target.pid, entry.target.window_id);
    let mut windows = cua::matching_windows(Some(binding))
        .await
        .context("目标窗口已关闭，无法自动撤回")?;
    let live = windows
        .pop()
        .context("目标窗口已不在桌面上，无法自动撤回")?;
    ensure!(
        !live.minimized,
        "目标窗口「{}」当前处于最小化状态，请先还原窗口再撤回",
        live.app_name
    );

    let count = requested_steps.clamp(1, 5);
    let mut lease = Lease::start(live.clone(), Scope::Pointer).await?;
    let undo_result = async {
        let state = lease.call("get_window_state", json!({})).await?;
        if state["state"]["foreground"] != true && !cfg!(target_os = "linux") {
            lease
                .call("change_window_state", json!({"operation": "activate"}))
                .await?;
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        let keys = dcc_skydive::keyboard::chord(if cfg!(target_os = "macos") {
            "Cmd+Z"
        } else {
            "Ctrl+Z"
        })
        .context("缺少撤回快捷键定义")?;
        let action_payload = if cfg!(windows) {
            json!({
                "action": "keyboard_shortcut",
                "intent": "DCC Buddy · deterministic rollback",
                "input_kind": "raw_input",
                "delivery_mode": "foreground",
                "keys": keys,
            })
        } else {
            json!({
                "action": "key_sequence",
                "intent": "DCC Buddy · deterministic rollback",
                "input_kind": "raw_input",
                "delivery_mode": "foreground",
                "keys": [keys.join("+")],
            })
        };
        for idx in 0..count {
            let obs = lease.call("snapshot", json!({})).await?;
            let obs_id = obs["observation_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("撤回前未取得窗口画面回执")?;
            let receipt = lease
                .call(
                    "execute_action",
                    json!({
                        "observation_id": obs_id,
                        "action": action_payload,
                    }),
                )
                .await?;
            if receipt["success"] != true {
                bail!("第 {} 次撤回未获窗口确认", idx + 1);
            }
            if idx + 1 < count {
                tokio::time::sleep(Duration::from_millis(75)).await;
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let _ = lease.stop().await;
    undo_result?;

    crate::diag::record(
        "rollback.executed",
        json!({
            "app": live.app_name,
            "pid": live.pid,
            "steps": count,
            "recorded_actions": entry.actions,
            "summary": crate::diag::preview(&entry.summary, 80),
        }),
    );
    Ok(if count == 1 {
        format!("已撤回刚才在 {} 的上一步操作", live.app_name)
    } else {
        format!("已在 {} 连续撤回 {} 步操作", live.app_name, count)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pure_and_compound_undo_without_matching_questions() {
        assert_eq!(
            parse_undo_command("撤回"),
            Some(UndoCommand::Pure { steps: 1 })
        );
        assert_eq!(
            parse_undo_command("不对，撤销上一步！"),
            Some(UndoCommand::Pure { steps: 1 })
        );
        assert_eq!(
            parse_undo_command("回退两步"),
            Some(UndoCommand::Pure { steps: 2 })
        );
        assert_eq!(
            parse_undo_command("undo that"),
            Some(UndoCommand::Pure { steps: 1 })
        );
        assert_eq!(
            parse_undo_command("不对，撤回，改成五个红色小球"),
            Some(UndoCommand::WithFollowup {
                steps: 1,
                followup: "改成五个红色小球".into(),
            })
        );
        assert_eq!(
            parse_undo_command("撤销两步，然后把标题换成黑体"),
            Some(UndoCommand::WithFollowup {
                steps: 2,
                followup: "把标题换成黑体".into(),
            })
        );

        // Questions and ordinary tasks must never trigger undo
        assert_eq!(parse_undo_command("如果做错了怎么撤回？"), None);
        assert_eq!(parse_undo_command("能不能撤回刚才的操作"), None);
        assert_eq!(parse_undo_command("打开 Blender 创建三个小球"), None);
    }

    #[test]
    fn action_journal_caps_capacity_and_pops_lifo() {
        let mut journal = ActionJournal::default();
        assert!(!journal.can_undo());
        let mk = |id: u64| Target {
            pid: 10,
            window_id: id,
            title: format!("Win {id}"),
            app_name: "blender.exe".into(),
            class_name: String::new(),
            owner_window_id: None,
            bounds: None,
            is_foreground: true,
            minimized: false,
        };
        // Zero-action read-only turns are not recorded as undoable mutations
        journal.record(mk(1), "当前画面观察", 0);
        assert!(!journal.can_undo());

        for i in 1..=20 {
            journal.record(mk(i), format!("Step {i}"), 1);
        }
        assert!(journal.can_undo());
        let top = journal.pop_latest().unwrap();
        assert_eq!(top.target.window_id, 20);
    }
}
