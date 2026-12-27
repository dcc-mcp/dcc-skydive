//! LLM-native Full-Duplex Semantic Turn Router (`duplex`).
//!
//! Replaces brittle hardcoded keyword/prefix routing and blind mid-turn string
//! concatenation with context-grounded LLM semantic classification. Given live
//! open desktop windows and any active in-flight task, the LLM corrects ASR
//! homophones, filters ambient side-talk/fragments ("所以我", "好我知道了"),
//! distinguishes same-app amendments from cross-app task switches ("帮我访问
//! GitHub 看今天热点项目"), and answers conversational questions directly.

use crate::{
    Emit,
    cua::{self, Target},
    decision,
    live_call::Conversation,
    voice::Mode,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::watch;

#[derive(Clone, Debug, Serialize)]
pub struct WindowBrief {
    pub app: String,
    pub title: String,
    pub foreground: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActiveTaskBrief {
    pub app: String,
    pub goal: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexKind {
    /// Incomplete ASR fragment ("所以我"), filler, or bystander side-talk ("好我知道了").
    Ignore,
    /// Pure question or conversational reply without hijacking any desktop window.
    Reply,
    /// Refine/amend the currently running task on the same target window.
    Amend,
    /// Explicitly abandon the running task and replace it with a new one.
    SwitchTask,
    /// Keep the running task and schedule an additional independent task
    /// (often on another application) to start as soon as the current one ends.
    Enqueue,
    /// Execute a desktop or browser UI task (idle -> active).
    #[default]
    Execute,
    /// Natural spoken rollback ("算了把刚才那步退回去").
    Undo,
    /// Natural spoken pause or stop ("先停一下别点了").
    Stop,
    /// End the voice call or dismiss the assistant itself (never closes an external app).
    Hangup,
    /// Create, list, or cancel a persistent reminder or delayed action in CueMesh.
    Schedule,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ScheduleIntent {
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub delay_seconds: Option<u64>,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub target_app: String,
    #[serde(default)]
    pub requires_confirm: Option<bool>,
    #[serde(default)]
    pub cancel_query: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TurnDecision {
    #[serde(default)]
    pub kind: DuplexKind,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub launch: bool,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub reply: String,
    #[serde(default)]
    pub tasks: Vec<String>,
    #[serde(default = "default_undo_steps")]
    pub undo_steps: usize,
    #[serde(default)]
    pub observe_only: bool,
    #[serde(default)]
    pub schedule: Option<ScheduleIntent>,
}

impl TurnDecision {
    pub fn has_mixed_reminder(&self) -> bool {
        matches!(self.kind, DuplexKind::Execute | DuplexKind::Enqueue)
            && (!self.goal.trim().is_empty() || !self.tasks.is_empty())
            && self.schedule.as_ref().is_some_and(|s| {
                s.op == "create"
                    && s.kind == "remind"
                    && matches!(s.delay_seconds, Some(1..=31_536_000))
                    && s.cron.is_none()
                    && s.target_app.is_empty()
                    && !s.requires_confirm.unwrap_or(false)
                    && !s.prompt.trim().is_empty()
            })
    }
}

fn default_undo_steps() -> usize {
    1
}

const DUPLEX_PROMPT: &str = concat!(
    "COMPUTER_USE_DUPLEX_ROUTER. You are DCC Buddy's full-duplex voice & desktop semantic scheduler. No tools, shell, code, or markdown commentary. Return ONLY one single-line JSON object:\n",
    "{\"kind\":\"execute\"|\"amend\"|\"enqueue\"|\"switch_task\"|\"reply\"|\"ignore\"|\"undo\"|\"stop\"|\"hangup\"|\"schedule\",\"app\":\"target application display name or empty for current foreground window\",\"launch\":false,\"observe_only\":false,\"goal\":\"ASR-corrected complete actionable goal in user's language\",\"reply\":\"short natural answer or clarification if kind is reply\",\"tasks\":[],\"undo_steps\":1,\"schedule\":null}\n\n",
    "Rules:\n",
    "1. ASR Homophone & App Correction: Speech transcripts often contain homophones or clipped English names (e.g. \"打开本\"/\"打开 BLEND\" -> \"Blender\", \"玛雅\" -> \"Maya\", \"胡迪尼\" -> \"Houdini\", \"沙箱\" -> \"Windows Sandbox\"). Cross-reference `open_windows` to infer the intended app and write the clean, corrected full instruction in `goal` while preserving ALL user numbers, literal text, and sub-steps.\n", // i18n-allow
    "2. Implicit Browser / App Selection: If the user asks to visit a website, search GitHub/web, or check online info (e.g. \"帮我访问 GitHub 看今天热点项目\") and a browser (`Google Chrome` / `Microsoft Edge`) appears in `open_windows` (or needs opening), set `app` to that browser (\"chrome\" or \"msedge\") and `launch: true` only if no browser is open—NEVER leave a web task bound to an unrelated 3D DCC window like Blender!\n", // i18n-allow
    "When an immediate task also includes an independent countdown reminder, use execute (idle) or enqueue (busy), keep only immediate work in goal/tasks, and also set schedule with op=create, kind=remind, delay_seconds and the separate reminder prompt. Never turn a delayed action into immediate work.\n",
    "3. Compound Multi-App Decomposition: If a single utterance contains multiple independent tasks across DIFFERENT applications (e.g. \"打开 Blender 创建 10 个随机小球，再打开 UE，再用 Chrome 搜索 dccm 视频\"), return \"kind\":\"enqueue\" (when `active_task` is non-null) or \"kind\":\"execute\" (when idle) and split them into `tasks`, one self-contained per-app task per element (e.g. [\"打开 Blender 并创建 10 个随机小球\", \"打开 Unreal Engine\", \"用 Chrome 搜索 dccm 视频\"]). When idle, also put the first task in `app`/`launch`/`goal`.\n", // i18n-allow
    "4. Side-Talk & Incomplete Fragment Filtering (`\"kind\":\"ignore\"`): If the transcript is an incomplete trailing conjunction/hesitation with no actionable intent (e.g. \"所以我\", \"然后呢\", \"呃那个\", \"主要区别\") OR ambient side-talk/backchannel clearly spoken to another person or acknowledging something (\"好我知道了我知道了\", \"嗯对我们后面再统一规划\"), return `\"kind\":\"ignore\"`.\n", // i18n-allow
    "5. Mid-Execution Full-Duplex Routing (when `active_task` is non-null):\n",
    "   - `\"ignore\"`: bystander chatter or backchannel; do NOT disturb `active_task`.\n",
    "   - `\"amend\"`: refines or adds parameters to `active_task` inside the SAME application (e.g. \"改成五个红色的\", \"半径调小一点\"). Put the concise amendment in `goal`.\n", // i18n-allow
    "   - `\"enqueue\"` (DEFAULT for any new request): a brand-new independent task, usually on a DIFFERENT application, that should run IN ADDITION to `active_task` (e.g. `active_task` is Maya, user says \"打开浏览器搜索 DCC-MCP\", \"再帮我打开 Windows 沙箱\", \"顺便访问 GitHub 看今天热点项目\"). The current task keeps running; put the new target app in `app`, `launch` bool, and full new goal in `goal` (or split into `tasks` if multiple apps).\n", // i18n-allow
    "   - `\"switch_task\"`: ONLY when the user explicitly abandons or replaces the current task (\"别弄 Maya 了，改成…\", \"算了，不做这个，先去…\", \"停下来换成…\"). Put the replacement app/goal as above.\n", // i18n-allow
    "   - `\"undo\"`: asks to undo/revert previous operation(s); set `undo_steps` (1..5) and optional replacement task in `goal`.\n",
    "   - `\"stop\"`: asks to stop, pause, or cancel the current execution.\n",
    "   - `\"hangup\"`: user asks to end the voice call, hang up, or dismiss the assistant itself (e.g. \"结束通话\", \"挂断\", \"你退出吧\", \"你自己退出，不是退出微信\", \"hang up\").\n", // i18n-allow
    "   - `\"schedule\"`: user creates, lists, or cancels a reminder or delayed/recurring task. Set `schedule` to `{\"op\":\"create\"|\"list\"|\"cancel\",\"kind\":\"remind\"|\"execute\",\"delay_seconds\":600,\"cron\":null,\"title\":\"short label\",\"prompt\":\"full text to remind or run\",\"target_app\":\"optional app\",\"requires_confirm\":true,\"cancel_query\":\"\"}`. For reminders (\"10分钟后提醒我喝水\") use `kind:\"remind\"`; for delayed actions (\"10分钟后给张三发微信说马上到\") use `kind:\"execute\",\"requires_confirm\":true`.\n", // i18n-allow
    "   - `observe_only`: set `true` ONLY when the user asks for live read-only coaching, advice, or analysis without clicking or typing (e.g. \"帮我看这局怎么出装\", \"当教练只看不操作\").\n", // i18n-allow
    "   - `\"reply\"`: asks a pure conversational question; put a brief spoken answer in `reply`.\n",
    "6. Idle Routing (when `active_task` is null): use `\"execute\"` for actionable UI/app tasks (set `launch: true` ONLY when user asked to open/start an app or when opening a browser for an explicit web visit and none is open), `\"reply\"` for pure questions or genuinely ambiguous requests, `\"undo\"`, `\"stop\"`, or `\"ignore\"` for meaningless 1-3 word filler fragments.",
);

pub fn summarize_windows(windows: &[Target]) -> Vec<WindowBrief> {
    windows
        .iter()
        .take(18)
        .map(|w| WindowBrief {
            app: w.app_name.clone(),
            title: w.title.chars().take(72).collect(),
            foreground: w.is_foreground,
        })
        .collect()
}

/// Strip optional `<think>...</think>` blocks and markdown code fences before JSON decode.
pub fn parse_router_json(raw: &str) -> Result<TurnDecision> {
    let cleaned = crate::computer::compact::strip_think_and_fence(raw)?;
    ensure!(
        cleaned.len() <= 16384,
        "{}",
        tr!("app.duplex.result_too_long")
    );
    // Locate outermost `{ ... }` in case a model emitted a leading label.
    let json_slice = match (cleaned.find('{'), cleaned.rfind('}')) {
        (Some(start), Some(end)) if end >= start => &cleaned[start..=end],
        _ => cleaned.as_str(),
    };
    let mut parsed: TurnDecision =
        serde_json::from_str(json_slice).context(tr!("app.duplex.invalid_json"))?;
    parsed.app = parsed.app.trim().to_owned();
    parsed.goal = parsed.goal.trim().to_owned();
    parsed.reply = parsed.reply.trim().to_owned();
    parsed.tasks = parsed
        .tasks
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    parsed.undo_steps = parsed.undo_steps.clamp(1, 5);
    Ok(parsed)
}

/// Fast local guard ONLY for obvious single-token acoustic noise / pure filler
/// syllables ("呃", "嗯", "啊") so pure mic breaths never cost an LLM call.
/// All real phrases ("所以我", "打开本", etc.) go to the LLM with full context.
pub fn is_pure_breath_filler(text: &str) -> bool {
    let trimmed = text
        .trim()
        .trim_matches(['。', '，', ',', '.', '！', '!', '？', '?', '…', ' ']); // i18n-allow
    matches!(
        trimmed,
        "" | "呃" | "嗯" | "啊" | "哦" | "额" | "唔" | "uh" | "um" // i18n-allow
    )
}

pub(crate) mod jev;

fn local_shortcut(raw_utterance: &str) -> Option<TurnDecision> {
    if is_pure_breath_filler(raw_utterance) {
        return Some(TurnDecision {
            kind: DuplexKind::Ignore,
            ..Default::default()
        });
    }
    if crate::intent::parse(raw_utterance) == Some(crate::intent::Intent::Stop) {
        return Some(TurnDecision {
            kind: DuplexKind::Stop,
            ..Default::default()
        });
    }
    None
}

pub async fn classify_turn(
    agent: &Conversation,
    raw_utterance: &str,
    windows: &[Target],
    active_task: Option<ActiveTaskBrief>,
    clarification: Option<jev::Config>,
    mode: &mut watch::Receiver<Mode>,
    emit: &Emit,
) -> Result<TurnDecision> {
    if let Some(decision) = local_shortcut(raw_utterance) {
        return Ok(decision);
    }
    if let Some(config) = clarification.filter(|_| active_task.is_none()) {
        tokio::select! {
            biased;
            _ = mode.changed() => anyhow::bail!("{}", tr!("planner.error.stopped_before_router")),
            reply = config.clarify(raw_utterance, windows) => {
                if let Some(decision) = reply { return Ok(decision); }
            }
        }
    }
    let payload = json!({
        "transcript": raw_utterance,
        "active_task": active_task,
        "open_windows": summarize_windows(windows),
    });
    let prompt = format!("{DUPLEX_PROMPT}\nInput: {payload}");
    let started = std::time::Instant::now();
    let raw = decision::ask_router(agent, &prompt, mode, emit).await?;
    let decision = parse_router_json(&raw)?;
    let classify_ms = started.elapsed().as_millis() as u64;
    crate::diag::record(
        "duplex.classified",
        json!({
            "kind": decision.kind,
            "app": decision.app,
            "launch": decision.launch,
            "classify_ms": classify_ms,
            "raw": crate::diag::preview(raw_utterance, 72),
            "normalized_goal": crate::diag::preview(&decision.goal, 96),
        }),
    );
    Ok(decision)
}

pub async fn snapshot_windows_fast() -> Vec<Target> {
    tokio::time::timeout(
        std::time::Duration::from_millis(900),
        cua::matching_windows(None),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

/// Owns the stop signal of every in-flight mid-turn classification.
///
/// The sender must outlive the request that started it: a dropped sender makes
/// `Receiver::changed()` resolve immediately, which the router treats as a
/// stop and aborts before asking the model.
#[derive(Default)]
pub struct Gate {
    next: u64,
    live: std::collections::HashMap<u64, watch::Sender<Mode>>,
}

impl Gate {
    /// Start a classification; several may run at once when the user speaks
    /// repeatedly, and none cancels another.
    pub fn begin(&mut self) -> (u64, watch::Receiver<Mode>) {
        self.next += 1;
        let (tx, rx) = watch::channel(Mode::Listen);
        self.live.insert(self.next, tx);
        (self.next, rx)
    }
    pub fn is_live(&self, id: u64) -> bool {
        self.live.contains_key(&id)
    }
    /// Mark a classification as delivered. Returns whether it was still live.
    pub fn finish(&mut self, id: u64) -> bool {
        self.live.remove(&id).is_some()
    }
    /// Explicit stop: abort every pending classification and drop its result.
    pub fn cancel_all(&mut self) {
        for (_, tx) in self.live.drain() {
            let _ = tx.send(Mode::Stop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_keeps_the_stop_signal_alive_until_finished_or_cancelled() {
        let mut gate = Gate::default();
        let (a, rx_a) = gate.begin();
        let (b, mut rx_b) = gate.begin();
        // The caller has returned; the receiver must not look stopped.
        assert_eq!(rx_a.has_changed().ok(), Some(false));
        assert!(gate.is_live(a) && gate.is_live(b));
        assert!(gate.finish(a));
        assert!(!gate.finish(a));
        assert!(gate.is_live(b));
        gate.cancel_all();
        assert!(!gate.is_live(b));
        // Cancelling delivers Stop and releases the sender, so any waiter on
        // `changed()` wakes and aborts.
        assert_eq!(*rx_b.borrow_and_update(), Mode::Stop);
    }

    #[test]
    fn parses_router_decisions_and_strips_think_blocks() {
        let raw = r#"<think>
The user said "呃帮我打开本创建十个随机的小球". In open_windows we see blender.exe.
"本" is an ASR homophone for Blender.
</think>
```json
{"kind":"execute","app":"Blender","launch":true,"goal":"打开 Blender 创建十个随机的小球","reply":""}
```"#;
        let d = parse_router_json(raw).unwrap();
        assert_eq!(d.kind, DuplexKind::Execute);
        assert_eq!(d.app, "Blender");
        assert!(d.launch);
        assert_eq!(d.goal, "打开 Blender 创建十个随机的小球");

        let side =
            parse_router_json(r#"{"kind":"ignore","app":"","launch":false,"goal":"","reply":""}"#)
                .unwrap();
        assert_eq!(side.kind, DuplexKind::Ignore);

        let hangup =
            parse_router_json(r#"{"kind":"hangup","app":"","launch":false,"goal":"","reply":""}"#)
                .unwrap();
        assert_eq!(hangup.kind, DuplexKind::Hangup);

        let switch = parse_router_json(
            r#"{"kind":"switch_task","app":"chrome","launch":false,"goal":"在 Chrome 中访问 GitHub 查看今日热点项目"}"#,
        )
        .unwrap();
        assert_eq!(switch.kind, DuplexKind::SwitchTask);
        assert_eq!(switch.app, "chrome");
        assert_eq!(switch.goal, "在 Chrome 中访问 GitHub 查看今日热点项目");

        let multi = parse_router_json(
            r#"{"kind":"enqueue","tasks":[" 打开 Blender 并创建 10 个随机小球 ","","打开 UE","用 Chrome 搜索 dccm 视频"]}"#,
        )
        .unwrap();
        assert_eq!(multi.kind, DuplexKind::Enqueue);
        assert_eq!(
            multi.tasks,
            vec![
                "打开 Blender 并创建 10 个随机小球",
                "打开 UE",
                "用 Chrome 搜索 dccm 视频",
            ]
        );
    }

    #[test]
    fn pure_breath_filler_only_matches_single_hesitation_syllables() {
        assert!(is_pure_breath_filler("呃。"));
        assert!(is_pure_breath_filler("嗯"));
        assert!(!is_pure_breath_filler("所以我"));
        assert!(!is_pure_breath_filler("打开本"));
    }

    #[test]
    fn immediate_work_only_accepts_an_independent_countdown() {
        let mut turn = parse_router_json(
            r#"{"kind":"execute","goal":"open editor","schedule":{"op":"create","kind":"remind","delay_seconds":300,"prompt":"fixture"}}"#,
        )
        .unwrap();
        assert!(turn.has_mixed_reminder());
        turn.kind = DuplexKind::Enqueue;
        assert!(turn.has_mixed_reminder());
        turn.schedule.as_mut().unwrap().kind = "execute".into();
        assert!(!turn.has_mixed_reminder());
    }

    #[test]
    fn parses_schedule_and_observe_only_decisions() {
        let remind = parse_router_json(
            r#"{"kind":"schedule","schedule":{"op":"create","kind":"remind","delay_seconds":600,"title":"喝水","prompt":"提醒我喝水"}}"#, // i18n-allow
        )
        .unwrap();
        assert_eq!(remind.kind, DuplexKind::Schedule);
        let s = remind.schedule.unwrap();
        assert_eq!(s.op, "create");
        assert_eq!(s.kind, "remind");
        assert_eq!(s.delay_seconds, Some(600));

        let coach = parse_router_json(
            r#"{"kind":"execute","app":"chrome","observe_only":true,"goal":"看当前棋盘给出最优策略"}"#, // i18n-allow
        )
        .unwrap();
        assert!(coach.observe_only);
        assert_eq!(coach.kind, DuplexKind::Execute);
    }

    #[test]
    fn local_shortcut_handles_filler_and_stop_without_clarification() {
        assert_eq!(local_shortcut("呃。").unwrap().kind, DuplexKind::Ignore);
        assert_eq!(local_shortcut("停止").unwrap().kind, DuplexKind::Stop);
        assert_eq!(local_shortcut("stop").unwrap().kind, DuplexKind::Stop);
        assert!(local_shortcut("切到三维建模软件").is_none());
    }
}
