//! Multi-task scheduling: lets the user line up additional independent tasks
//! while one is running instead of cancelling it. Physical keyboard/mouse
//! input stays exclusive, so queued tasks start back-to-back.

use serde_json::Value;
use std::collections::VecDeque;

pub const MAX_QUEUED: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedTask {
    pub goal: String,
    pub app: Option<String>,
    pub launch: bool,
    pub observe_only: bool,
}

/// Returns the 1-based position of the newly queued task, or `None` when the
/// queue is full or the same goal is already waiting.
pub fn push_task(queue: &mut VecDeque<QueuedTask>, task: QueuedTask) -> Option<usize> {
    let key = normalize(&task.goal);
    if key.is_empty()
        || queue.len() >= MAX_QUEUED
        || queue.iter().any(|g| normalize(&g.goal) == key)
    {
        return None;
    }
    queue.push_back(task);
    Some(queue.len())
}

/// Returns the 1-based position of the newly queued goal, or `None` when the
/// queue is full or the same goal is already waiting.
#[cfg(test)]
pub fn push(queue: &mut VecDeque<String>, goal: String) -> Option<usize> {
    let key = normalize(&goal);
    if key.is_empty() || queue.len() >= MAX_QUEUED || queue.iter().any(|g| normalize(g) == key) {
        return None;
    }
    queue.push_back(goal);
    Some(queue.len())
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation() && !"，。！？、".contains(*c)) // i18n-allow
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a lane update marks the end of the running task, so the next
/// queued task may start.
pub fn is_completion(value: &Value) -> bool {
    match value["op"].as_str() {
        Some("result") => value["pending"] != true,
        Some("undo_done" | "lost" | "ignored") => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queues_in_order_rejects_duplicates_and_caps_length() {
        let mut q = VecDeque::new();
        assert_eq!(push(&mut q, "打开浏览器搜索 DCC-MCP".into()), Some(1));
        assert_eq!(push(&mut q, "打开浏览器搜索 dcc-mcp。".into()), None);
        assert_eq!(push(&mut q, "打开 Windows 沙箱".into()), Some(2));
        for i in 3..=MAX_QUEUED {
            assert_eq!(push(&mut q, format!("task-{i}")), Some(i));
        }
        assert_eq!(push(&mut q, "overflow".into()), None);
        assert_eq!(push(&mut q, "  ".into()), None);
        assert_eq!(q.pop_front().as_deref(), Some("打开浏览器搜索 DCC-MCP"));
    }

    #[test]
    fn only_final_outcomes_release_the_next_task() {
        assert!(is_completion(&json!({"op":"result","message":"ok"})));
        assert!(!is_completion(&json!({"op":"result","pending":true})));
        assert!(is_completion(&json!({"op":"undo_done"})));
        assert!(!is_completion(&json!({"op":"computer_status"})));
        assert!(!is_completion(&json!({"op":"bound"})));
    }

    #[test]
    fn push_task_preserves_route_metadata_and_deduplicates() {
        let mut q = VecDeque::new();
        assert_eq!(
            push_task(
                &mut q,
                QueuedTask {
                    goal: "给微信的仙女宝宝发一条消息".into(),
                    app: Some("Weixin.exe".into()),
                    launch: false,
                    observe_only: false,
                }
            ),
            Some(1)
        );
        assert_eq!(
            push_task(
                &mut q,
                QueuedTask {
                    goal: "给微信的仙女宝宝发一条消息。".into(),
                    app: Some("Weixin.exe".into()),
                    launch: false,
                    observe_only: false,
                }
            ),
            None
        );
        let item = q.pop_front().unwrap();
        assert_eq!(item.app.as_deref(), Some("Weixin.exe"));
        assert!(!item.launch);
    }
}
