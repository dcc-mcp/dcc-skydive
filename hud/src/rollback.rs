//! Deterministic `< 80 ms` local rollback journal (`ActionJournal`) and spoken
//! undo parser. Allows the user to say "撤回" / "撤销上一步" / "不对，撤回，改成..."
//! or click `[↶ 撤回]` in the HUD without waiting for an LLM round-trip.

use crate::cua::{self, Binding, Lease, Scope, Target};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const MAX_JOURNAL_ENTRIES: usize = 16;
const MAX_UNDO_AGE: Duration = Duration::from_secs(600);
const MAX_UNDO_STEPS: usize = 5;

/// Lightweight window-state fingerprint captured when an undoable action is
/// recorded.
///
/// Guard contract & limitation: desktop applications do not expose a universal
/// cross-app undo-stack revision counter over Win32/UIA. This guard verifies
/// exact window title (which reflects document switches and dirty markers such
/// as `*`/`•`), application name, window class, and frame dimensions before
/// dispatching `Ctrl+Z` / `Cmd+Z`. In-place manual edits that leave title,
/// class, and window dimensions unchanged cannot be detected without an
/// application-specific undo revision API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowFingerprint {
    pub title: String,
    pub app_name: String,
    pub class_name: String,
    pub frame_size: Option<(u32, u32)>,
}

impl WindowFingerprint {
    pub fn from_target(target: &Target) -> Self {
        Self {
            title: target.title.clone(),
            app_name: target.app_name.clone(),
            class_name: target.class_name.clone(),
            frame_size: target.bounds.as_ref().map(|b| (b.width, b.height)),
        }
    }

    /// Returns a localized reason if the live window state diverged from the
    /// recorded fingerprint.
    pub fn mismatch_reason(&self, live: &Target) -> Option<String> {
        if self.app_name != live.app_name {
            return Some(tr!("app.rollback.reason_app"));
        }
        if !self.class_name.is_empty()
            && !live.class_name.is_empty()
            && self.class_name != live.class_name
        {
            return Some(tr!("app.rollback.reason_class"));
        }
        if self.title != live.title {
            return Some(tr!("app.rollback.reason_title"));
        }
        if let (Some(prev), Some(curr)) = (
            self.frame_size,
            live.bounds.as_ref().map(|b| (b.width, b.height)),
        ) && prev != curr
        {
            return Some(tr!("app.rollback.reason_size"));
        }
        None
    }
}

#[derive(Clone, Debug)]
pub struct ActionEntry {
    pub id: u64,
    pub target: Target,
    pub fingerprint: WindowFingerprint,
    pub summary: String,
    pub actions: usize,
    pub recorded_at: Instant,
}

#[derive(Clone, Debug)]
pub struct UndoPlan {
    pub entry: ActionEntry,
    /// Total contiguous recorded actions at the tail of the journal on the
    /// same target window (clamped to `MAX_UNDO_STEPS`).
    pub max_steps: usize,
}

#[derive(Clone, Debug)]
pub struct UndoOutcome {
    pub ok: bool,
    pub cancelled: bool,
    pub applied_steps: usize,
    pub message: String,
}

#[derive(Default)]
pub struct ActionJournal {
    next_id: u64,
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
        self.next_id += 1;
        let fingerprint = WindowFingerprint::from_target(&target);
        self.entries.push_back(ActionEntry {
            id: self.next_id,
            target,
            fingerprint,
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

    pub fn can_undo_for(&self, only: Option<Binding>) -> bool {
        self.entries.iter().rev().any(|e| {
            e.recorded_at.elapsed() <= MAX_UNDO_AGE
                && only.is_none_or(|b| b == (e.target.pid, e.target.window_id))
        })
    }

    /// Exclude entries belonging to windows outside `binding` when the
    /// authorized scope is restricted.
    pub fn retain_target(&mut self, binding: Binding) {
        self.entries
            .retain(|e| (e.target.pid, e.target.window_id) == binding);
    }

    /// Peek the latest eligible entry without removing it so pre-dispatch
    /// failures leave the journal intact for retry.
    pub fn plan_undo(&mut self, only: Option<Binding>) -> Option<UndoPlan> {
        self.prune_expired();
        let entry = self.entries.back()?;
        let binding = (entry.target.pid, entry.target.window_id);
        if only.is_some_and(|b| b != binding) {
            return None;
        }
        let mut max_steps = 0usize;
        for item in self.entries.iter().rev() {
            if (item.target.pid, item.target.window_id) != binding {
                break;
            }
            max_steps = max_steps.saturating_add(item.actions);
            if max_steps >= MAX_UNDO_STEPS {
                max_steps = MAX_UNDO_STEPS;
                break;
            }
        }
        Some(UndoPlan {
            entry: entry.clone(),
            max_steps: max_steps.max(1),
        })
    }

    /// Consume exactly `applied_steps` worth of recorded actions from the
    /// contiguous tail matching `target` (up to `up_to_entry_id`).
    pub fn consume_applied(&mut self, target: Binding, up_to_entry_id: u64, applied_steps: usize) {
        let mut remaining = applied_steps;
        while remaining > 0 {
            let Some(pos) = self.entries.iter().rposition(|e| e.id <= up_to_entry_id) else {
                break;
            };
            if (
                self.entries[pos].target.pid,
                self.entries[pos].target.window_id,
            ) != target
            {
                break;
            }
            if self.entries[pos].actions <= remaining {
                remaining -= self.entries[pos].actions;
                self.entries.remove(pos);
            } else {
                self.entries[pos].actions -= remaining;
                remaining = 0;
            }
        }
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
    let three = fragment.contains('三') || fragment.contains('3') || fragment.contains("three"); // i18n-allow
    if three {
        3
    } else if fragment.contains('两') // i18n-allow
        || fragment.contains('二') // i18n-allow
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

fn strip_undo_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = strip_prefix_ci(s, prefix)?;
    if prefix.is_ascii()
        && prefix
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(rest)
}

/// Parse natural Chinese or English rollback utterances without false-triggering
/// on questions ("怎么撤回？"). Supports compound corrections like
/// "不对，撤回，改成五个红色小球".
pub fn parse_undo_command(raw: &str) -> Option<UndoCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    let is_question = trimmed.ends_with(['?', '？']); // i18n-allow
    if is_question {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if [
        "怎么",   // i18n-allow
        "如何",   // i18n-allow
        "能不能", // i18n-allow
        "可以吗", // i18n-allow
        "为什么", // i18n-allow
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
        "不对，",   // i18n-allow
        "不对,",    // i18n-allow
        "不对 ",    // i18n-allow
        "错了，",   // i18n-allow
        "错了,",    // i18n-allow
        "错了 ",    // i18n-allow
        "哎不对，", // i18n-allow
        "等下，",   // i18n-allow
        "等一下，", // i18n-allow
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
        "撤回刚才那一步", // i18n-allow
        "撤回刚才那步",   // i18n-allow
        "撤销刚才那一步", // i18n-allow
        "撤销刚才那步",   // i18n-allow
        "撤回上一步",     // i18n-allow
        "撤销上一步",     // i18n-allow
        "撤回两步",       // i18n-allow
        "撤销两步",       // i18n-allow
        "回退两步",       // i18n-allow
        "回退三步",       // i18n-allow
        "撤回三步",       // i18n-allow
        "回退一步",       // i18n-allow
        "回退上一步",     // i18n-allow
        "退回去",         // i18n-allow
        "退回上一步",     // i18n-allow
        "帮我撤回",       // i18n-allow
        "帮我撤销",       // i18n-allow
        "撤回",           // i18n-allow
        "撤销",           // i18n-allow
        "undo last step",
        "undo two steps",
        "undo three steps",
        "undo that",
        "undo last",
        "undo",
    ];

    let (matched_prefix, raw_after) = prefixes
        .iter()
        .find_map(|&p| strip_undo_prefix(body, p).map(|rest| (p, rest)))?;
    let steps = parse_step_count(matched_prefix);
    let after = raw_after.trim_start();

    // Check optional trailing step count ("一步" / "两步" / "一下")
    let mut extra_steps = 1usize;
    let after = [
        ("刚才的操作", 1usize), // i18n-allow
        ("刚才那步", 1),        // i18n-allow
        ("上一步", 1),          // i18n-allow
        ("两步", 2),            // i18n-allow
        ("三步", 3),            // i18n-allow
        ("一步", 1),            // i18n-allow
        ("一下", 1),            // i18n-allow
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
        .trim_start_matches(['，', ',', '。', '.', '；', ';', '！', '!', ' ']) // i18n-allow
        .trim();
    if cleaned_tail.is_empty() {
        return Some(UndoCommand::Pure { steps: total_steps });
    }

    // Compound correction: "撤回，改成五个小球" / "撤回，然后换成黑体" / "undo, then resize"
    let followup = cleaned_tail
        .strip_prefix("然后") // i18n-allow
        .or_else(|| cleaned_tail.strip_prefix("再")) // i18n-allow
        .or_else(|| cleaned_tail.strip_prefix("重新")) // i18n-allow
        .or_else(|| strip_prefix_ci(cleaned_tail, "then "))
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

fn is_cancelled(cancel: &watch::Receiver<bool>) -> bool {
    *cancel.borrow() || cancel.has_changed().unwrap_or(true)
}

/// Dispatch deterministic guarded Undo (`Ctrl+Z` / `Cmd+Z`) directly to the
/// recorded target window via `dcc-cua` without invoking any LLM.
///
/// Tracks `applied_steps` separately so callers keep the journal entry intact
/// on pre-dispatch failures (minimized/closed/diverged/cancelled before input)
/// and consume only the steps that actually succeeded on partial failure.
pub async fn execute_undo(
    entry: &ActionEntry,
    requested_steps: usize,
    cancel: &mut watch::Receiver<bool>,
) -> UndoOutcome {
    let mut applied_steps = 0usize;
    let count = requested_steps.clamp(1, MAX_UNDO_STEPS);
    if is_cancelled(cancel) {
        return UndoOutcome {
            ok: false,
            cancelled: true,
            applied_steps: 0,
            message: tr!("app.rollback.cancelled"),
        };
    }

    let result = async {
        let binding = (entry.target.pid, entry.target.window_id);
        let mut windows = cua::matching_windows(Some(binding))
            .await
            .context(tr!("app.rollback.target_closed"))?;
        let live = windows.pop().context(tr!("app.rollback.target_missing"))?;
        ensure!(
            !live.minimized,
            "{}",
            tr!("app.rollback.target_minimized", app = live.app_name)
        );
        if let Some(reason) = entry.fingerprint.mismatch_reason(&live) {
            crate::diag::record(
                "rollback.skipped_diverged",
                json!({
                    "app": live.app_name,
                    "pid": live.pid,
                    "reason": reason,
                    "recorded_title": crate::diag::preview(&entry.fingerprint.title, 72),
                    "live_title": crate::diag::preview(&live.title, 72),
                }),
            );
            bail!(
                "{}",
                tr!(
                    "app.rollback.window_diverged",
                    app = live.app_name,
                    reason = reason
                )
            );
        }
        if is_cancelled(cancel) {
            return Ok(None);
        }

        let mut lease = Lease::start(live.clone(), Scope::Pointer).await?;
        let undo_result = async {
            let state = lease.call("get_window_state", json!({})).await?;
            if let Some(live_title) = state["state"]["title"].as_str()
                && !live_title.is_empty()
                && live_title != entry.fingerprint.title
            {
                let reason = tr!("app.rollback.reason_title");
                crate::diag::record(
                    "rollback.skipped_diverged",
                    json!({
                        "app": live.app_name,
                        "pid": live.pid,
                        "reason": "state_title_changed",
                        "recorded_title": crate::diag::preview(&entry.fingerprint.title, 72),
                        "live_title": crate::diag::preview(live_title, 72),
                    }),
                );
                bail!(
                    "{}",
                    tr!(
                        "app.rollback.window_diverged",
                        app = live.app_name,
                        reason = reason
                    )
                );
            }
            if is_cancelled(cancel) {
                return Ok::<bool, anyhow::Error>(true);
            }
            if state["state"]["foreground"] != true && !cfg!(target_os = "linux") {
                lease
                    .call("change_window_state", json!({"operation": "activate"}))
                    .await?;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(120)) => {}
                    _ = cancel.changed() => return Ok(true),
                }
            }
            let keys = dcc_skydive::keyboard::chord(if cfg!(target_os = "macos") {
                "Cmd+Z"
            } else {
                "Ctrl+Z"
            })
            .context(tr!("app.rollback.missing_shortcut"))?;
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
                if is_cancelled(cancel) {
                    return Ok(true);
                }
                let obs = lease.call("snapshot", json!({})).await?;
                if is_cancelled(cancel) {
                    return Ok(true);
                }
                let obs_id = obs["observation_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context(tr!("app.rollback.no_observation"))?;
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
                    bail!("{}", tr!("app.rollback.not_confirmed", step = idx + 1));
                }
                applied_steps += 1;
                if idx + 1 < count {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(75)) => {}
                        _ = cancel.changed() => return Ok(true),
                    }
                }
            }
            Ok(false)
        }
        .await;
        let _ = lease.stop().await;
        let cancelled = undo_result?;
        if cancelled {
            return Ok(None);
        }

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
        Ok(Some(if count == 1 {
            tr!("app.rollback.done_one", app = live.app_name)
        } else {
            tr!("app.rollback.done_many", app = live.app_name, count = count)
        }))
    }
    .await;

    match result {
        Ok(Some(message)) => UndoOutcome {
            ok: true,
            cancelled: false,
            applied_steps,
            message,
        },
        Ok(None) => UndoOutcome {
            ok: false,
            cancelled: true,
            applied_steps,
            message: tr!("app.rollback.cancelled"),
        },
        Err(err) => {
            let message = if applied_steps > 0 {
                tr!(
                    "app.rollback.partial_failure",
                    applied = applied_steps,
                    total = count,
                    err = err
                )
            } else {
                tr!("app.rollback.failed", err = err)
            };
            UndoOutcome {
                ok: false,
                cancelled: false,
                applied_steps,
                message,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cua::WindowBounds;

    fn mk_target(pid: u32, id: u64, title: &str, size: (u32, u32)) -> Target {
        Target {
            pid,
            window_id: id,
            title: title.into(),
            app_name: "blender.exe".into(),
            class_name: "GHOST_WindowClass".into(),
            owner_window_id: None,
            bounds: Some(WindowBounds {
                x: Some(0),
                y: Some(0),
                width: size.0,
                height: size.1,
            }),
            is_foreground: true,
            minimized: false,
        }
    }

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
            parse_undo_command("undo"),
            Some(UndoCommand::Pure { steps: 1 })
        );
        assert_eq!(
            parse_undo_command("undo, then resize"),
            Some(UndoCommand::WithFollowup {
                steps: 1,
                followup: "resize".into(),
            })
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

        // English prefixes must respect word boundaries so "undock" never triggers undo.
        assert_eq!(parse_undo_command("undock the panel"), None);
        assert_eq!(parse_undo_command("undoing changes"), None);
        assert_eq!(parse_undo_command("undo_action"), None);

        // Questions and ordinary tasks must never trigger undo.
        assert_eq!(parse_undo_command("如果做错了怎么撤回？"), None);
        assert_eq!(parse_undo_command("能不能撤回刚才的操作"), None);
        assert_eq!(parse_undo_command("打开 Blender 创建三个小球"), None);
    }

    #[test]
    fn action_journal_consumes_multi_step_and_respects_scope() {
        let mut journal = ActionJournal::default();
        assert!(!journal.can_undo());
        // Zero-action read-only turns are not recorded as undoable mutations.
        journal.record(mk_target(10, 1, "Scene", (1280, 720)), "read", 0);
        assert!(!journal.can_undo());

        journal.record(mk_target(10, 1, "Scene A", (1280, 720)), "A1", 1);
        journal.record(mk_target(10, 2, "Scene B", (1280, 720)), "B1", 1);
        journal.record(mk_target(10, 2, "Scene B", (1280, 720)), "B2", 2);

        // Restriction excludes A and limits undo to B.
        assert!(journal.plan_undo(Some((10, 1))).is_none());
        let plan = journal.plan_undo(Some((10, 2))).unwrap();
        assert_eq!(plan.entry.summary, "B2");
        assert_eq!(plan.max_steps, 3);

        // Zero applied steps (pre-dispatch failure) preserves the entire entry.
        journal.consume_applied((10, 2), plan.entry.id, 0);
        assert_eq!(journal.plan_undo(Some((10, 2))).unwrap().max_steps, 3);

        // Consuming 2 steps removes B2 and leaves B1.
        journal.consume_applied((10, 2), plan.entry.id, 2);
        let next = journal.plan_undo(Some((10, 2))).unwrap();
        assert_eq!(next.entry.summary, "B1");
        assert_eq!(next.max_steps, 1);

        // Partial consume on a multi-action entry decrements remaining actions.
        journal.record(mk_target(10, 2, "Scene B", (1280, 720)), "B3", 3);
        let p3 = journal.plan_undo(Some((10, 2))).unwrap();
        journal.consume_applied((10, 2), p3.entry.id, 2);
        let after_partial = journal.plan_undo(Some((10, 2))).unwrap();
        assert_eq!(after_partial.entry.summary, "B3");
        assert_eq!(after_partial.entry.actions, 1);

        // Restricting scope clears incompatible entries (A1).
        journal.retain_target((10, 2));
        assert!(journal.plan_undo(Some((10, 1))).is_none());
        assert_eq!(journal.entries.len(), 2);
    }

    #[test]
    fn action_journal_caps_capacity() {
        let mut journal = ActionJournal::default();
        for i in 1..=20 {
            journal.record(
                mk_target(10, i, &format!("Win {i}"), (800, 600)),
                format!("Step {i}"),
                1,
            );
        }
        assert_eq!(journal.entries.len(), MAX_JOURNAL_ENTRIES);
        assert_eq!(journal.plan_undo(None).unwrap().entry.target.window_id, 20);
    }

    #[test]
    fn fingerprint_detects_title_class_app_and_size_divergence() {
        let base = mk_target(10, 1, "scene.blend", (1280, 720));
        let fp = WindowFingerprint::from_target(&base);
        assert_eq!(fp.mismatch_reason(&base), None);

        let mut moved = base.clone();
        moved.bounds.as_mut().unwrap().x = Some(40);
        assert_eq!(fp.mismatch_reason(&moved), None);

        let mut dirty = base.clone();
        dirty.title = "scene.blend *".into();
        assert_eq!(
            fp.mismatch_reason(&dirty),
            Some(tr!("app.rollback.reason_title"))
        );

        let mut resized = base.clone();
        resized.bounds.as_mut().unwrap().width = 1600;
        assert_eq!(
            fp.mismatch_reason(&resized),
            Some(tr!("app.rollback.reason_size"))
        );

        let mut reclassed = base.clone();
        reclassed.class_name = "OtherClass".into();
        assert_eq!(
            fp.mismatch_reason(&reclassed),
            Some(tr!("app.rollback.reason_class"))
        );

        let mut wrong_app = base;
        wrong_app.app_name = "maya.exe".into();
        assert_eq!(
            fp.mismatch_reason(&wrong_app),
            Some(tr!("app.rollback.reason_app"))
        );
    }
}
