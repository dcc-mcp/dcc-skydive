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
    /// Draw/handwrite text directly onto the desktop screen via GuideKit GPU ink.
    ScreenWrite,
    /// Erase/clear active on-screen GuideKit ink or screen notes.
    ClearScreen,
    /// Gracefully close/quit an external desktop application window (including minimized apps).
    CloseApp,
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

/// Compact, general-purpose semantic turn-router schema sent ONCE per bounded
/// `router_session` window (never repeated on turns 2..N). Domain terminology
/// and personal preferences belong in the user's Custom Instructions layer
/// (`custom_instructions()`), not hardcoded case-by-case patches here.
const DUPLEX_PROMPT: &str = concat!(
    "DUPLEX_ROUTER. Reply ONLY one single-line JSON (no markdown/tools/shell):\n",
    "{\"kind\":\"execute\"|\"amend\"|\"enqueue\"|\"switch_task\"|\"reply\"|\"ignore\"|\"undo\"|\"stop\"|\"hangup\"|\"screen_write\"|\"clear_screen\"|\"close_app\"|\"schedule\",\"app\":\"\",\"launch\":false,\"observe_only\":false,\"goal\":\"\",\"reply\":\"\",\"tasks\":[],\"undo_steps\":1,\"schedule\":null}\n",
    "Act-first (no trivial questions), keep literal values/numbers, match requested apps (including spoken ASR homophones) dynamically against `open_windows`, `installed_apps`, and `live_dcc_mcp` (browser for web; set `launch:true` whenever the target app is not in `open_windows`, including apps closed or hidden in the system tray).\n",
    "- `ignore`: hesitation, side-talk, or 1-word fragment.\n",
    "- `screen_write`/`clear_screen`: overlay text (reuse `last_screen_note` on rewrite).\n",
    "- `close_app`: close any external app (`hangup` ends voice call only).\n",
    "- Busy (`active_task!=null`): `amend` corrects/refines active task in-place (never enqueue corrections); `enqueue` queues another task/app; `switch_task` replaces; `undo`/`stop` control.\n",
    "- Multi-app: split per-app strings in `tasks`.\n",
    "- `schedule`: `{\"op\":\"create\"|\"list\"|\"cancel\",\"kind\":\"remind\"|\"execute\",\"delay_seconds\":N,\"cron\":null,\"title\":\"\",\"prompt\":\"\",\"target_app\":\"\",\"requires_confirm\":true,\"cancel_query\":\"\"}`.\n",
    "- `reply`: pure Q&A (1-2 sentences); `observe_only:true`: read-only coaching.",
);

#[cfg(test)]
fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    personal_agent_core::voice::truncate_utf8_bytes(text, max_bytes)
}

/// Load optional user Custom Instructions (runtime-universal across Codex,
/// Claude, Antigravity, Gemini) via `personal-agent-core::voice`.
pub fn custom_instructions() -> Option<String> {
    personal_agent_core::voice::load_custom_instructions()
}

/// Format user Custom Instructions once for session Opening (never per-turn).
pub fn format_custom_instructions_block() -> Option<String> {
    personal_agent_core::voice::format_custom_instructions_block()
}

static LAST_SCREEN_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn remember_screen_note(text: &str) {
    let clean = text.trim();
    if !clean.is_empty()
        && let Ok(mut guard) = LAST_SCREEN_NOTE.lock()
    {
        *guard = Some(clean.to_owned());
    }
}

pub fn last_screen_note() -> Option<String> {
    LAST_SCREEN_NOTE.lock().ok().and_then(|g| g.clone())
}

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
/// syllables ("呃", "嗯", "啊") via `personal-agent-core::voice`.
pub fn is_pure_breath_filler(text: &str) -> bool {
    personal_agent_core::voice::is_breath_filler(text)
}

pub(crate) mod jev;

const FAST_APPS: &[(&str, &str)] = &[
    ("blender", "blender"),
    ("布兰德", "blender"), // i18n-allow
    ("布伦德", "blender"), // i18n-allow
    ("maya", "maya"),
    ("玛雅", "maya"), // i18n-allow
    ("houdini", "houdini"),
    ("胡迪尼", "houdini"), // i18n-allow
    ("3ds max", "3dsmax"),
    ("3dsmax", "3dsmax"),
    ("3dmax", "3dsmax"),
    ("unreal engine", "unrealengine"),
    ("unreal", "unrealengine"),
    ("虚幻引擎", "unrealengine"), // i18n-allow
    ("虚幻", "unrealengine"),     // i18n-allow
    ("photoshop", "photoshop"),
    ("premiere", "premiere"),
    ("after effects", "aftereffects"),
    ("cinema 4d", "cinema4d"),
    ("c4d", "cinema4d"),
    ("zbrush", "zbrush"),
    ("nuke", "nuke"),
    ("unity", "unity"),
    ("godot", "godot"),
    ("vscode", "visualstudiocode"),
    ("visual studio code", "visualstudiocode"),
    ("google chrome", "chrome"),
    ("chrome", "chrome"),
    ("谷歌浏览器", "chrome"), // i18n-allow
    ("浏览器", "chrome"),     // i18n-allow
    ("browser", "chrome"),
    ("microsoft edge", "msedge"),
    ("edge", "msedge"),
    ("firefox", "firefox"),
    ("火狐浏览器", "firefox"), // i18n-allow
    ("火狐", "firefox"),       // i18n-allow
    ("powerpoint", "powerpoint"),
    ("ppt", "powerpoint"),
    ("notepad", "notepad"),
    ("记事本", "notepad"), // i18n-allow
    ("calculator", "calculator"),
    ("计算器", "calculator"), // i18n-allow
    ("paint", "mspaint"),
    ("画图", "mspaint"), // i18n-allow
    ("word", "word"),
    ("excel", "excel"),
    ("obs", "obsstudio"),
    ("wechat", "wechat"),
    ("weixin", "wechat"),
    ("微信", "wechat"), // i18n-allow
    ("qidian", "qidian"),
    ("腾讯企点", "qidian"), // i18n-allow
    ("企点客服", "qidian"), // i18n-allow
    ("企点", "qidian"),     // i18n-allow
    ("qq", "qq"),
    ("腾讯qq", "qq"), // i18n-allow
    ("feishu", "feishu"),
    ("lark", "feishu"),
    ("飞书", "feishu"), // i18n-allow
    ("dingtalk", "dingtalk"),
    ("钉钉", "dingtalk"), // i18n-allow
    ("telegram", "telegram"),
    ("电报", "telegram"), // i18n-allow
    ("discord", "discord"),
    ("slack", "slack"),
    ("系统设置", "systemsettings"),    // i18n-allow
    ("windows设置", "systemsettings"), // i18n-allow
];

fn fast_catalog_label(canonical: &str) -> &str {
    match canonical {
        "3dsmax" => "3ds Max",
        "unrealengine" => "Unreal Engine",
        "visualstudiocode" => "Visual Studio Code",
        "obsstudio" => "OBS Studio",
        "wechat" => "微信",   // i18n-allow
        "qidian" => "企点",   // i18n-allow
        "feishu" => "飞书",   // i18n-allow
        "dingtalk" => "钉钉", // i18n-allow
        other => other,
    }
}

/// Dynamically match an utterance prefix against the live cached OS installed
/// applications catalog (`0 ms`), so newly installed apps work on the `< 1 ms`
/// fast route without needing an entry in `FAST_APPS`.
fn match_installed_catalog_prefix(rest: &str) -> Option<String> {
    let lower = rest.trim_start().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut best: Option<String> = None;
    for app_name in cua::cached_installed_app_names(96) {
        let cand_lower = app_name.to_lowercase();
        if cand_lower.chars().count() < 2 {
            continue;
        }
        if let Some(after) = lower.strip_prefix(&cand_lower) {
            let boundary_ok = after.is_empty()
                || !cand_lower.is_ascii()
                || !after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            if boundary_ok && best.as_ref().is_none_or(|prev| app_name.len() > prev.len()) {
                best = Some(app_name);
            }
        }
    }
    best
}

fn match_fast_app_prefix(rest: &str) -> Option<&'static str> {
    let lower = rest.trim_start().to_lowercase();
    for &(alias, canonical) in FAST_APPS {
        if let Some(after) = lower.strip_prefix(alias) {
            let boundary_ok = after.is_empty()
                || !alias.is_ascii()
                || !after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            if boundary_ok {
                return Some(canonical);
            }
        }
    }
    // Also tolerate ASR-inserted spaces inside ASCII app names (e.g. "bl ender" -> "blender").
    let collapsed: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    for &(alias, canonical) in FAST_APPS {
        if alias.is_ascii() && alias.len() >= 4 {
            let alias_nospace: String = alias.chars().filter(|c| !c.is_whitespace()).collect();
            if collapsed.starts_with(&alias_nospace) {
                return Some(canonical);
            }
        }
    }
    None
}

/// Normalize high-frequency bilingual ASR mishearings in DCC/Skydive voice
/// transcripts via the shared `personal-agent-core::voice` kernel.
pub fn normalize_asr_transcript(raw: &str) -> String {
    personal_agent_core::voice::normalize_asr_transcript(raw)
}

/// Detect isolated short VAD-chopped fragments via `personal-agent-core::voice`.
pub fn is_isolated_fragment(text: &str) -> bool {
    personal_agent_core::voice::is_isolated_fragment(text)
}

/// Detect mid-turn user corrections via `personal-agent-core::voice`.
pub fn is_correction_utterance(text: &str) -> bool {
    personal_agent_core::voice::is_correction_utterance(text)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenWriteRequest {
    pub text: String,
    pub handwrite: bool,
}

/// Detect follow-up handwriting/rewrite requests right after an on-screen write
/// (e.g. `"呃,手写的那种"`, `"用手写的方式"`, `"改成手写"`, `"再重新写一次"`,
/// `"直接写在屏幕"`, `"写在屏幕上吧"`).
pub fn is_handwrite_followup(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '\u{3002}' | '\u{FF01}' | '!' | '\u{FF0C}' | ',' | '.' | '\u{FF1F}' | '?'
            )
    });
    if trimmed.is_empty() || trimmed.chars().count() > 36 {
        return false;
    }
    let lower = trimmed.to_lowercase();
    if ["吗", "什么", "为什么", "能不能", "可以吗"] // i18n-allow
        .iter()
        .any(|q| lower.contains(q))
    {
        return false;
    }
    if [
        "重新写",       // i18n-allow
        "再写一次",     // i18n-allow
        "再写一遍",     // i18n-allow
        "重写一次",     // i18n-allow
        "直接写在屏幕", // i18n-allow
        "写在屏幕",     // i18n-allow
        "写到屏幕",     // i18n-allow
    ]
    .iter()
    .any(|k| lower.contains(k))
        && parse_screen_write_request(raw).is_none()
    {
        return true;
    }
    matches!(
        lower.as_str(),
        "手写" // i18n-allow
            | "手写吧" // i18n-allow
            | "用手写" // i18n-allow
            | "手写的" // i18n-allow
            | "手写的那种" // i18n-allow
            | "呃,手写的那种" // i18n-allow
            | "呃，手写的那种" // i18n-allow
            | "呃手写的那种" // i18n-allow
            | "我要手写的" // i18n-allow
            | "要手写的" // i18n-allow
            | "要手写的那种" // i18n-allow
            | "改成手写" // i18n-allow
            | "换成手写" // i18n-allow
            | "用手写的方式" // i18n-allow
            | "手写方式" // i18n-allow
            | "手写体" // i18n-allow
            | "手写一下" // i18n-allow
            | "handwrite"
            | "handwritten"
            | "handwrite it"
    ) || ((lower.contains("手写") || lower.contains("handwrit")) // i18n-allow
        && ["那种", "方式", "改成", "换成", "手写体", "一下"] // i18n-allow
            .iter()
            .any(|k| lower.contains(k))
        && !lower.contains("mcp")
        && lower.chars().count() <= 16)
}

/// Detect explicit requests to erase/clear on-screen GuideKit ink or notes.
pub fn is_clear_screen_ink(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{3002}' | '\u{FF01}' | '!' | '\u{FF0C}' | ',' | '.')
    });
    if trimmed.is_empty() || trimmed.chars().count() > 28 {
        return false;
    }
    let lower = trimmed.to_lowercase();
    [
        "擦掉",       // i18n-allow
        "擦除",       // i18n-allow
        "清屏",       // i18n-allow
        "清除屏幕",   // i18n-allow
        "清除字迹",   // i18n-allow
        "擦掉字",     // i18n-allow
        "擦掉屏幕",   // i18n-allow
        "把字擦掉",   // i18n-allow
        "把屏幕擦掉", // i18n-allow
        "clear screen",
        "erase screen",
        "clear ink",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

/// Detect explicit on-screen writing or handwriting requests
/// (e.g. `"手写 DCC MCP"`, `"帮我手写 dcc mcp"`, `"把 DCC MCP 写在屏幕上"`,
/// `"在屏幕上写 Hello"`, `"handwrite DCC MCP"`), so GuideKit renders real
/// 60fps physical-nib GPU ink strokes directly on the desktop overlay in `< 10 ms`
/// without hijacking Edge, Blender, or any active window.
pub fn parse_screen_write_request(raw: &str) -> Option<ScreenWriteRequest> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 200 {
        return None;
    }
    if trimmed.ends_with(['?', '\u{FF1F}']) {
        // i18n-allow
        return None;
    }
    let lower = trimmed.to_lowercase();
    if ["吗", "能不能", "可以吗", "为什么"] // i18n-allow
        .iter()
        .any(|q| lower.contains(q))
    {
        return None;
    }
    // Never hijack multi-step research, web search, browser, or summarization
    // goals (e.g. "帮我打开浏览器搜索 DCC-MCP 并总结特点写到屏幕上") as literal
    // handwriting of the user's own prompt! Those go to the unified brain so it
    // searches/summarizes first and then calls `answer` / `handwrite`.
    if [
        "搜索",   // i18n-allow
        "搜一下", // i18n-allow
        "查一下", // i18n-allow
        "查找",   // i18n-allow
        "查询",   // i18n-allow
        "总结",   // i18n-allow
        "归纳",   // i18n-allow
        "概括",   // i18n-allow
        "整理",   // i18n-allow
        "分析",   // i18n-allow
        "特点",   // i18n-allow
        "打开",   // i18n-allow
        "启动",   // i18n-allow
        "浏览器", // i18n-allow
        "访问",   // i18n-allow
        "网页",   // i18n-allow
        "天气",   // i18n-allow
        "然后",   // i18n-allow
        "最后",   // i18n-allow
        "search",
        "summarize",
        "summary",
        "open ",
        "browse",
        "weather",
        " and then ",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return None;
    }
    // Never hijack in-app text tasks when the user named a concrete app
    // (e.g. "在 Blender 里写字", "在记事本写...", "在画图里手写...").
    for &(alias, _) in FAST_APPS {
        if alias.is_ascii() {
            let bytes = lower.as_bytes();
            let ab = alias.as_bytes();
            let mut start = 0;
            while let Some(pos) = lower[start..].find(alias) {
                let abs = start + pos;
                let end = abs + ab.len();
                let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
                let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
                if left_ok && right_ok {
                    return None;
                }
                start = abs + 1;
            }
        } else if lower.contains(alias) {
            return None;
        }
    }

    let clean_content = |s: &str| -> Option<String> {
        let mut out = s.trim();
        for _ in 0..4 {
            let prev = out;
            out = out
                .trim_matches(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '"' | '\''
                                | '\u{201C}'
                                | '\u{201D}'
                                | '\u{300C}'
                                | '\u{300D}'
                                | '\u{FF0C}'
                                | ','
                                | '\u{3002}'
                                | '.'
                                | '\u{FF01}'
                                | '!'
                                | ':'
                                | '\u{FF1A}'
                        )
                })
                .trim();
            for suffix in [
                "在屏幕上",   // i18n-allow
                "到屏幕上",   // i18n-allow
                "在桌面上",   // i18n-allow
                "到桌面上",   // i18n-allow
                "一下",       // i18n-allow
                "吧",         // i18n-allow
                "呀",         // i18n-allow
                "啊",         // i18n-allow
                "这几个字",   // i18n-allow
                "几个字",     // i18n-allow
                "这几个字母", // i18n-allow
                "几个字母",   // i18n-allow
                "文字",       // i18n-allow
                "字样",       // i18n-allow
                " on the screen",
                " on screen",
            ] {
                if let Some(stripped) = out
                    .get(..out.len().saturating_sub(suffix.len()))
                    .filter(|_| out.to_lowercase().ends_with(suffix))
                {
                    out = stripped.trim();
                }
            }
            for prefix in [
                "一个", // i18n-allow
                "个",   // i18n-allow
                "上",   // i18n-allow
                "下",   // i18n-allow
                "出来", // i18n-allow
                "出",   // i18n-allow
            ] {
                if let Some(stripped) = out.strip_prefix(prefix) {
                    out = stripped.trim();
                }
            }
            if out == prev {
                break;
            }
        }
        // Reject style-only words ("的那种", "方式") so they hit `is_handwrite_followup`.
        let out_lower = out.to_lowercase();
        if matches!(
            out_lower.as_str(),
            "" | "的" | "那种" | "的那种" | "方式" | "的方式" | "体" | "字" | "一下" // i18n-allow
        ) {
            return None;
        }
        (!out.is_empty() && out.chars().count() <= 140).then(|| out.to_owned())
    };

    // Pattern 0: Direct handwriting commands ("手写 DCC MCP", "帮我手写 dcc mcp",
    // "把 DCC MCP 手写在屏幕上", "handwrite DCC MCP").
    for tail_marker in [
        "手写在屏幕上",   // i18n-allow
        "手写在屏幕上面", // i18n-allow
        "手写到屏幕上",   // i18n-allow
        "手写在桌面上",   // i18n-allow
        "手写出来",       // i18n-allow
    ] {
        if let Some(idx) = trimmed.find(tail_marker) {
            let before = trimmed[..idx].trim();
            let candidate = before
                .rfind("把") // i18n-allow
                .map(|p| &before[p + "把".len()..]) // i18n-allow
                .unwrap_or(before);
            if let Some(content) = clean_content(candidate) {
                return Some(ScreenWriteRequest {
                    text: content,
                    handwrite: true,
                });
            }
        }
    }
    for lead_marker in [
        "在屏幕上面手写", // i18n-allow
        "在屏幕上手写",   // i18n-allow
        "在桌面上手写",   // i18n-allow
        "屏幕上手写",     // i18n-allow
        "桌面上手写",     // i18n-allow
        "手写一下",       // i18n-allow
        "帮我手写",       // i18n-allow
        "给我手写",       // i18n-allow
        "请手写",         // i18n-allow
        "手写",           // i18n-allow
    ] {
        if let Some(idx) = trimmed.find(lead_marker) {
            let after = &trimmed[idx + lead_marker.len()..];
            if let Some(content) = clean_content(after) {
                return Some(ScreenWriteRequest {
                    text: content,
                    handwrite: true,
                });
            }
        }
    }
    for lead in ["handwrite ", "hand write "] {
        if let Some(pos) = lower.find(lead) {
            let rest = &trimmed[pos + lead.len()..];
            if let Some(content) = clean_content(rest) {
                return Some(ScreenWriteRequest {
                    text: content,
                    handwrite: true,
                });
            }
        }
    }

    // Pattern 1 (Chinese): "...把 <TEXT> 写在屏幕上 / 写在屏幕 / 写到屏幕 / 显示在屏幕上 / 标在屏幕上"
    let has_screen_surface = [
        "屏幕上",     // i18n-allow
        "屏幕上面",   // i18n-allow
        "桌面上",     // i18n-allow
        "桌面上面",   // i18n-allow
        "在屏幕",     // i18n-allow
        "在桌面",     // i18n-allow
        "在当前屏幕", // i18n-allow
        "屏幕写",     // i18n-allow
        "写在屏幕",   // i18n-allow
        "写到屏幕",   // i18n-allow
    ]
    .iter()
    .any(|kw| trimmed.contains(kw));
    if has_screen_surface {
        for tail_marker in [
            "写在屏幕上",   // i18n-allow
            "写在屏幕上面", // i18n-allow
            "写到屏幕上",   // i18n-allow
            "写到屏幕上面", // i18n-allow
            "写在屏幕",     // i18n-allow
            "写到屏幕",     // i18n-allow
            "写在桌面上",   // i18n-allow
            "写到桌面上",   // i18n-allow
            "显示在屏幕上", // i18n-allow
            "显示在桌面上", // i18n-allow
            "标在屏幕上",   // i18n-allow
        ] {
            if let Some(idx) = trimmed.find(tail_marker) {
                let before = trimmed[..idx].trim();
                let candidate = before
                    .rfind("把") // i18n-allow
                    .map(|p| &before[p + "把".len()..]) // i18n-allow
                    .unwrap_or(before);
                const NON_CONTENT: &[&str] = &[
                    "直接", // i18n-allow
                    "帮我", // i18n-allow
                    "请",   // i18n-allow
                    "给我", // i18n-allow
                ];
                if let Some(content) = clean_content(candidate)
                    && !NON_CONTENT.contains(&content.as_str())
                {
                    return Some(ScreenWriteRequest {
                        text: content,
                        handwrite: true,
                    });
                }
            }
        }
        // Pattern 2 (Chinese): "...在屏幕上写(下) <TEXT>" / "...在屏幕写 <TEXT>" / "...屏幕写 <TEXT>"
        for lead_marker in [
            "在当前屏幕上写下", // i18n-allow
            "在当前屏幕上写",   // i18n-allow
            "在屏幕上面写下",   // i18n-allow
            "在屏幕上面写",     // i18n-allow
            "在屏幕上写下",     // i18n-allow
            "在屏幕上写",       // i18n-allow
            "在屏幕写下",       // i18n-allow
            "在屏幕写",         // i18n-allow
            "在桌面上写下",     // i18n-allow
            "在桌面上写",       // i18n-allow
            "屏幕上写下",       // i18n-allow
            "屏幕上写",         // i18n-allow
            "屏幕写",           // i18n-allow
            "桌面上写",         // i18n-allow
            "在屏幕上显示",     // i18n-allow
            "在桌面上显示",     // i18n-allow
            "在屏幕上标出",     // i18n-allow
        ] {
            if let Some(idx) = trimmed.find(lead_marker) {
                let after = &trimmed[idx + lead_marker.len()..];
                if let Some(content) = clean_content(after) {
                    return Some(ScreenWriteRequest {
                        text: content,
                        handwrite: true,
                    });
                }
            }
        }
    }

    // Pattern 3 (English): "write <TEXT> on screen" / "write <TEXT> on the screen"
    for lead in ["write ", "draw text ", "show "] {
        if let Some(pos) = lower.find(lead) {
            let rest = &trimmed[pos + lead.len()..];
            let rest_lower = rest.to_lowercase();
            for end in [
                " on the screen",
                " on screen",
                " on my screen",
                " on the desktop",
                " on desktop",
            ] {
                if let Some(end_pos) = rest_lower.find(end)
                    && let Some(content) = clean_content(&rest[..end_pos])
                {
                    return Some(ScreenWriteRequest {
                        text: content,
                        handwrite: true,
                    });
                }
            }
        }
    }
    None
}

#[allow(dead_code)]
pub fn parse_screen_write(raw: &str) -> Option<String> {
    parse_screen_write_request(raw).map(|r| r.text)
}

/// Detect explicit close/quit requests for ANY desktop application
/// (e.g. `"关闭Blender"`, `"帮我关闭我桌面上的Discord"`,
/// `"呃,帮我关闭我桌面上的那个 飞书"`, `"帮我关闭Slack"`, `"quit blender"`).
/// Returns the cleaned application query string for dynamic native `WM_CLOSE`
/// window resolution (including minimized windows), while rejecting UI sub-elements
/// (modals/tabs/popups/settings), sub-features (`"Blender 的阴影"`), and hangup asks.
pub fn parse_close_app(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{3002}' | '\u{FF01}' | '!' | '\u{FF0C}' | ',' | '.')
    });
    if trimmed.is_empty() || trimmed.chars().count() > 96 {
        return None;
    }
    if trimmed.ends_with(['?', '\u{FF1F}']) {
        // i18n-allow
        return None;
    }
    let lower = trimmed.to_lowercase();
    if ["吗", "什么", "怎么", "为什么", "能不能", "可以吗"] // i18n-allow
        .iter()
        .any(|q| lower.contains(q))
    {
        return None;
    }
    // Strip leading hesitation fillers and polite prefixes.
    let mut rest = trimmed;
    for _ in 0..6 {
        let prev = rest;
        rest = rest.trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | '\u{FF0C}' | '\u{3001}' | '.' | '\u{3002}')
        });
        for p in [
            "是的",   // i18n-allow
            "对的",   // i18n-allow
            "嗯对",   // i18n-allow
            "没错",   // i18n-allow
            "对",     // i18n-allow
            "呃",     // i18n-allow
            "嗯",     // i18n-allow
            "啊",     // i18n-allow
            "哦",     // i18n-allow
            "好的",   // i18n-allow
            "好",     // i18n-allow
            "行",     // i18n-allow
            "可以",   // i18n-allow
            "那",     // i18n-allow
            "现在",   // i18n-allow
            "先",     // i18n-allow
            "请",     // i18n-allow
            "麻烦你", // i18n-allow
            "帮我",   // i18n-allow
            "你帮我", // i18n-allow
            "你给我", // i18n-allow
            "给我",   // i18n-allow
            "直接",   // i18n-allow
            "yes ",
            "yeah ",
            "ok ",
            "okay ",
            "please ",
            "now ",
        ] {
            if let Some(after) = rest
                .get(..p.len())
                .filter(|head| head.eq_ignore_ascii_case(p))
                .map(|_| rest[p.len()..].trim_start())
            {
                rest = after;
                break;
            }
        }
        if rest == prev {
            break;
        }
    }

    // Form A: "把 <APP> 关掉 / 关闭 / 退出 / 退掉"
    let ba_prefix = "把"; // i18n-allow
    let mut candidate = if let Some(after_ba) = rest.strip_prefix(ba_prefix) {
        let after_ba = after_ba.trim();
        [
            "关闭吧", // i18n-allow
            "关掉吧", // i18n-allow
            "退出吧", // i18n-allow
            "退掉吧", // i18n-allow
            "关闭了", // i18n-allow
            "关掉了", // i18n-allow
            "退出了", // i18n-allow
            "关一下", // i18n-allow
            "关闭",   // i18n-allow
            "关掉",   // i18n-allow
            "退出",   // i18n-allow
            "退掉",   // i18n-allow
            "关了",   // i18n-allow
        ]
        .iter()
        .find_map(|suf| after_ba.strip_suffix(suf).map(str::trim))?
    } else {
        // Form B: "关闭 / 退出 / 关掉 / 退掉 / close / quit / exit <APP>"
        let lower_rest = rest.to_lowercase();
        [
            "关闭一下", // i18n-allow
            "关掉一下", // i18n-allow
            "退出一下", // i18n-allow
            "关闭",     // i18n-allow
            "关掉",     // i18n-allow
            "退出",     // i18n-allow
            "退掉",     // i18n-allow
            "关了",     // i18n-allow
            "close ",
            "quit ",
            "exit ",
        ]
        .iter()
        .find_map(|v| {
            lower_rest
                .strip_prefix(v)
                .map(|rem| rest[rest.len() - rem.len()..].trim())
        })?
    };

    // Strip desktop/location determiners ("我桌面上的", "桌面上的", "那个", "这个", "the ", "my ").
    for _ in 0..5 {
        let prev = candidate;
        candidate = candidate.trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '\u{201C}' | '\u{201D}' | '\u{300C}' | '\u{300D}'
                )
        });
        for p in [
            "我桌面上的", // i18n-allow
            "我桌面上",   // i18n-allow
            "桌面上的",   // i18n-allow
            "桌面上",     // i18n-allow
            "我屏幕上的", // i18n-allow
            "屏幕上的",   // i18n-allow
            "打开的",     // i18n-allow
            "当前的",     // i18n-allow
            "当前",       // i18n-allow
            "那个",       // i18n-allow
            "这个",       // i18n-allow
            "一下",       // i18n-allow
            "the ",
            "my ",
        ] {
            if let Some(after) = candidate
                .get(..p.len())
                .filter(|head| head.eq_ignore_ascii_case(p))
                .map(|_| candidate[p.len()..].trim_start())
            {
                candidate = after;
                break;
            }
        }
        for s in [
            "吧",     // i18n-allow
            "了",     // i18n-allow
            "一下",   // i18n-allow
            "软件",   // i18n-allow
            "应用",   // i18n-allow
            "客户端", // i18n-allow
            "程序",   // i18n-allow
            " app",
            " now",
            " please",
        ] {
            if candidate.to_lowercase().ends_with(s) {
                candidate = candidate[..candidate.len() - s.len()].trim();
            }
        }
        if candidate == prev {
            break;
        }
    }

    let clean = candidate.trim();
    if clean.is_empty() || clean.chars().count() > 48 {
        return None;
    }
    // Reject sub-feature requests ("Blender 的阴影") and compound multi-clauses.
    if clean.contains('\u{7684}')
        || clean.contains(['\u{FF0C}', ',', '\u{FF1B}', ';', '\u{548C}', '\u{4E0E}'])
    {
        return None;
    }
    // Reject standalone UI sub-elements, system actions, and assistant hangup phrases.
    let cl = clean.to_lowercase();
    if [
        "你",     // i18n-allow
        "自己",   // i18n-allow
        "弹窗",   // i18n-allow
        "对话框", // i18n-allow
        "页面",   // i18n-allow
        "网页",   // i18n-allow
        "标签",   // i18n-allow
        "广告",   // i18n-allow
        "提示",   // i18n-allow
        "权限",   // i18n-allow
        "登录",   // i18n-allow
        "菜单",   // i18n-allow
        "设置",   // i18n-allow
        "选项",   // i18n-allow
        "阴影",   // i18n-allow
        "通知",   // i18n-allow
        "声音",   // i18n-allow
        "音频",   // i18n-allow
        "麦克风", // i18n-allow
        "扬声器", // i18n-allow
        "通话",   // i18n-allow
        "语音",   // i18n-allow
        "字幕",   // i18n-allow
        "窗口",   // i18n-allow
        "电脑",   // i18n-allow
        "系统",   // i18n-allow
        "popup",
        "modal",
        "dialog",
        "tab",
        "page",
        "banner",
        "notification",
        "menu",
        "settings",
        "window",
        "call",
        "voice",
        "mic",
        "speaker",
        "yourself",
    ]
    .iter()
    .any(|bad| cl == *bad || (!bad.is_ascii() && cl.contains(bad)))
    {
        return None;
    }
    if decision::allowed_application(clean).is_err() {
        return None;
    }
    Some(clean.to_owned())
}

/// Fast `< 1 ms` action-first gate for live voice transcripts when idle:
/// returns `true` for direct desktop UI commands (clicking, accepting popups,
/// deleting UI elements, typing, scrolling, modifying controls, drawing) so they
/// jump straight to visual CUA at `t = 0 ms` instead of waiting 3–5s on a blind
/// text router that has no screenshot and refuses with `{"ask":...}`.
/// Pure questions, schedules, undo, hangup, and conversational chitchat return `false`.
pub fn is_direct_visual_action(raw: &str) -> bool {
    let trimmed = raw.trim();
    let chars = trimmed.chars().count();
    if !(2..=220).contains(&chars) {
        return false;
    }
    if is_pure_breath_filler(trimmed) || trimmed.ends_with(['?', '\u{FF1F}']) {
        // i18n-allow
        return false;
    }
    let lower = trimmed.to_lowercase();
    if [
        "吗",       // i18n-allow
        "什么",     // i18n-allow
        "为什么",   // i18n-allow
        "怎么",     // i18n-allow
        "能不能",   // i18n-allow
        "可以吗",   // i18n-allow
        "几点",     // i18n-allow
        "是谁",     // i18n-allow
        "多少",     // i18n-allow
        "提醒",     // i18n-allow
        "定时",     // i18n-allow
        "分钟后",   // i18n-allow
        "秒后",     // i18n-allow
        "小时后",   // i18n-allow
        "闹钟",     // i18n-allow
        "每天",     // i18n-allow
        "撤销",     // i18n-allow
        "撤回",     // i18n-allow
        "回退",     // i18n-allow
        "挂断",     // i18n-allow
        "结束通话", // i18n-allow
        "remind ",
        "schedule ",
        "undo",
        "hang up",
        "what ",
        "why ",
        "how ",
        "who ",
        "when ",
    ]
    .iter()
    .any(|q| lower.contains(q))
    {
        return false;
    }
    if matches!(
        lower.as_str(),
        "你好" | "你好呀" | "谢谢" | "再见" | "拜拜" | "好的" | "好" | "行" | "可以" // i18n-allow
            | "hello"
            | "hi"
            | "thanks"
            | "thank you"
            | "bye"
            | "ok"
            | "okay"
    ) {
        return false;
    }
    [
        "点击",   // i18n-allow
        "点一下", // i18n-allow
        "点那个", // i18n-allow
        "点这个", // i18n-allow
        "双击",   // i18n-allow
        "右键",   // i18n-allow
        "打开",   // i18n-allow
        "启动",   // i18n-allow
        "关闭",   // i18n-allow
        "关掉",   // i18n-allow
        "退出",   // i18n-allow
        "最小化", // i18n-allow
        "最大化", // i18n-allow
        "切换",   // i18n-allow
        "切到",   // i18n-allow
        "接受",   // i18n-allow
        "允许",   // i18n-allow
        "同意",   // i18n-allow
        "拒绝",   // i18n-allow
        "取消",   // i18n-allow
        "确认",   // i18n-allow
        "提交",   // i18n-allow
        "删除",   // i18n-allow
        "删掉",   // i18n-allow
        "清空",   // i18n-allow
        "创建",   // i18n-allow
        "新建",   // i18n-allow
        "添加",   // i18n-allow
        "生成",   // i18n-allow
        "画",     // i18n-allow
        "写",     // i18n-allow
        "输入",   // i18n-allow
        "打字",   // i18n-allow
        "搜索",   // i18n-allow
        "查找",   // i18n-allow
        "访问",   // i18n-allow
        "滚动",   // i18n-allow
        "往下滚", // i18n-allow
        "往上滚", // i18n-allow
        "拖",     // i18n-allow
        "移动",   // i18n-allow
        "放大",   // i18n-allow
        "缩小",   // i18n-allow
        "改成",   // i18n-allow
        "改为",   // i18n-allow
        "换成",   // i18n-allow
        "勾选",   // i18n-allow
        "保存",   // i18n-allow
        "导出",   // i18n-allow
        "导入",   // i18n-allow
        "刷新",   // i18n-allow
        "返回",   // i18n-allow
        "播放",   // i18n-allow
        "暂停",   // i18n-allow
        "click ",
        "double click",
        "right click",
        "open ",
        "launch ",
        "close ",
        "quit ",
        "accept ",
        "allow ",
        "delete ",
        "remove ",
        "create ",
        "add ",
        "draw ",
        "write ",
        "type ",
        "search ",
        "scroll ",
        "drag ",
        "move ",
        "press ",
        "select ",
        "save ",
        "refresh ",
        "go to ",
        "navigate ",
    ]
    .iter()
    .any(|verb| lower.contains(verb))
}

/// Returns `true` when the entire goal is ONLY opening/launching/activating
/// the target app (e.g. `"打开blender"`, `"打开Maya"`, `"从开始菜单启动blender"`),
/// with no follow-up action clauses — so once the OS confirms the window is
/// open & active, the task completes immediately without a wasted screenshot turn.
pub fn is_pure_launch_goal(goal: &str, app_name: &str) -> bool {
    let trimmed = goal.trim().trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{3002}' | '\u{FF01}' | '!' | '.')
    });
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return false;
    }
    // Any multi-clause separator or action verb means there is follow-up work.
    if ['\u{FF0C}', ',', '\u{FF1B}', ';', '\n']
        .iter()
        .any(|c| trimmed.contains(*c))
    {
        return false;
    }
    let lower = trimmed.to_lowercase();
    if [
        "然后", // i18n-allow
        "并且", // i18n-allow
        "并",   // i18n-allow
        "创建", // i18n-allow
        "新建", // i18n-allow
        "添加", // i18n-allow
        "画",   // i18n-allow
        "写",   // i18n-allow
        "做",   // i18n-allow
        "改",   // i18n-allow
        "删",   // i18n-allow
        "搜索", // i18n-allow
        "查找", // i18n-allow
        "点击", // i18n-allow
        "输入", // i18n-allow
        " and ", " then ", " create ", " draw ", " write ", " add ",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return false;
    }
    let Some(after_launch) = decision::launch_name(trimmed) else {
        return false;
    };
    let Some(canonical) = match_fast_app_prefix(&after_launch) else {
        return false;
    };
    let target_proc = decision::process(app_name);
    if !target_proc.is_empty() && target_proc != canonical {
        return false;
    }
    // Check nothing substantive trails the matched app name (allow version
    // numbers like "2026" or polite suffixes like "吧" / "一下").
    let lower_after = after_launch.trim_start().to_lowercase();
    for &(alias, alias_canonical) in FAST_APPS {
        if alias_canonical == canonical
            && let Some(tail) = lower_after.strip_prefix(alias)
        {
            let tail = tail.trim();
            const LAUNCH_TRAIL_WORDS: &[&str] = &[
                "吧",   // i18n-allow
                "一下", // i18n-allow
                "软件", // i18n-allow
                "应用", // i18n-allow
                "窗口", // i18n-allow
                "app",
            ];
            if tail.is_empty()
                || tail
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '.' | ' '))
                || LAUNCH_TRAIL_WORDS.contains(&tail)
            {
                return true;
            }
        }
    }
    false
}

/// Deterministic `< 1 ms` fast-path for unambiguous app-launch or explicit-app
/// commands (e.g. `"打开Blender"`, `"从开始菜单启动 blender 创建十个小球"`),
/// avoiding an 8–10s LLM router round-trip while still sending questions,
/// schedules, multi-app queues, and ASR homophones (like `"打开本"`) to the LLM.
pub fn fast_local_execute(raw_utterance: &str, windows: &[Target]) -> Option<TurnDecision> {
    let trimmed = raw_utterance.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 240 {
        return None;
    }
    if trimmed.ends_with(['?', '\u{FF1F}']) {
        // i18n-allow
        return None;
    }
    let lower = trimmed.to_lowercase();
    // Bail to the LLM router for questions, schedules, undo, or chained multi-app asks.
    if [
        "吗",           // i18n-allow
        "什么",         // i18n-allow
        "为什么",       // i18n-allow
        "怎么",         // i18n-allow
        "能不能",       // i18n-allow
        "可以吗",       // i18n-allow
        "提醒",         // i18n-allow
        "定时",         // i18n-allow
        "分钟后",       // i18n-allow
        "秒后",         // i18n-allow
        "小时后",       // i18n-allow
        "闹钟",         // i18n-allow
        "每天",         // i18n-allow
        "撤销",         // i18n-allow
        "撤回",         // i18n-allow
        "回退",         // i18n-allow
        "只看不操作",   // i18n-allow
        "只看不要操作", // i18n-allow
        "不要操作",     // i18n-allow
        "别操作",       // i18n-allow
        "给我建议",     // i18n-allow
        "remind ",
        "schedule ",
        "undo",
        "observe only",
        "don't click",
        "do not click",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
    {
        return None;
    }

    // Only bail to the multi-app LLM queue when a chained open/launch clause
    // actually names another desktop application (e.g. "打开 Blender 然后打开 Maya"),
    // NOT single-app tasks like "搜索 Rust rstest 并打开文档".
    if [
        "然后打开", // i18n-allow
        "再打开",   // i18n-allow
        "接着打开", // i18n-allow
        "并且打开", // i18n-allow
        "并打开",   // i18n-allow
        "并启动",   // i18n-allow
        "然后启动", // i18n-allow
        "再启动",   // i18n-allow
        "并且启动", // i18n-allow
        "and open ",
        "then open ",
        "and launch ",
        "then launch ",
    ]
    .iter()
    .any(|cue| {
        lower.find(cue).is_some_and(|idx| {
            let after = lower[idx + cue.len()..].trim();
            match_fast_app_prefix(after).is_some()
                || match_installed_catalog_prefix(after).is_some()
        })
    }) {
        return None;
    }

    if let Some(after_launch) = decision::launch_name(trimmed) {
        let resolved = match_fast_app_prefix(&after_launch)
            .map(|c| (c.to_owned(), fast_catalog_label(c).to_owned()))
            .or_else(|| {
                match_installed_catalog_prefix(&after_launch)
                    .map(|label| (decision::process(&label), label))
            });
        if let Some((canonical, label)) = resolved
            && decision::allowed_application(&label).is_ok()
        {
            let already_open = windows
                .iter()
                .any(|w| decision::process(&w.app_name) == canonical);
            return Some(TurnDecision {
                kind: DuplexKind::Execute,
                app: label,
                launch: !already_open,
                goal: trimmed.to_owned(),
                ..Default::default()
            });
        }
    }

    for prefix in [
        "帮我在",   // i18n-allow
        "请在",     // i18n-allow
        "在",       // i18n-allow
        "切换到",   // i18n-allow
        "切到",     // i18n-allow
        "回到",     // i18n-allow
        "帮我用",   // i18n-allow
        "请用",     // i18n-allow
        "用",       // i18n-allow
        "帮我设置", // i18n-allow
        "请设置",   // i18n-allow
        "设置一下", // i18n-allow
        "设置",     // i18n-allow
        "修改",     // i18n-allow
        "帮我给",   // i18n-allow
        "请给",     // i18n-allow
        "给",       // i18n-allow
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let resolved = match_fast_app_prefix(rest)
                .map(|c| (c.to_owned(), fast_catalog_label(c).to_owned()))
                .or_else(|| {
                    match_installed_catalog_prefix(rest)
                        .map(|label| (decision::process(&label), label))
                });
            if let Some((canonical, label)) = resolved
                && decision::allowed_application(&label).is_ok()
            {
                let already_open = windows
                    .iter()
                    .any(|w| decision::process(&w.app_name) == canonical)
                    || crate::dcc_ecosystem::find_live_instance(&canonical).is_some();
                return Some(TurnDecision {
                    kind: DuplexKind::Execute,
                    app: label,
                    launch: !already_open,
                    goal: trimmed.to_owned(),
                    ..Default::default()
                });
            }
        }
    }

    // Fast-path continuation ("继续", "继续 blender") using persistent session memory.
    let strip_punct = trimmed.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{3002}' | '\u{FF01}' | '!' | '\u{FF0C}' | ',' | '.')
    });
    if matches!(
        strip_punct.to_lowercase().as_str(),
        "\u{7EE7}\u{7EED}" | "\u{7EE7}\u{7EED}\u{5427}" | "continue" | "resume"
    ) && let Some(prev) = crate::memory::last_turn()
        && !prev.goal.is_empty()
    {
        return Some(TurnDecision {
            kind: DuplexKind::Execute,
            app: prev.app,
            launch: true,
            goal: prev.goal,
            ..Default::default()
        });
    }

    // Fast-path clear web/weather/research intents directly to Chrome/Edge
    // (0 ms router latency; the unified brain has `web_search`, `open_url`, and `answer`).
    let web_research_intent = [
        "\u{641C}\u{7D22}",                         // search
        "\u{641C}\u{4E00}\u{4E0B}",                 // search once
        "\u{67E5}\u{4E00}\u{4E0B}",                 // look up
        "\u{5929}\u{6C14}",                         // weather
        "\u{6253}\u{5F00}\u{6D4F}\u{89C8}\u{5668}", // open browser
        "\u{8BBF}\u{95EE}",                         // visit
        "search ",
        "weather",
        "google ",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    if web_research_intent {
        let browser = if windows
            .iter()
            .any(|w| decision::process(&w.app_name) == "chrome")
        {
            ("chrome", false)
        } else if windows
            .iter()
            .any(|w| decision::process(&w.app_name) == "msedge")
        {
            ("msedge", false)
        } else {
            ("chrome", true)
        };
        return Some(TurnDecision {
            kind: DuplexKind::Execute,
            app: browser.0.to_owned(),
            launch: browser.1,
            goal: trimmed.to_owned(),
            ..Default::default()
        });
    }

    // Fast-path requests targeting a live discovered DCC-MCP instance (e.g. Maya 2026 / Blender 5.2)
    // so they bypass the 5-8s blind router hop and invoke `dcc_search`/`dcc_call` immediately.
    for inst in crate::dcc_ecosystem::cached_instances() {
        let dcc_lower = inst.dcc_type.to_ascii_lowercase();
        let matched = lower.contains(&dcc_lower)
            || (dcc_lower == "maya" && lower.contains("\u{739B}\u{96C5}"))
            || (dcc_lower == "blender"
                && (lower.contains("\u{5E03}\u{5170}\u{5FB7}")
                    || lower.contains("\u{5E03}\u{4F26}\u{5FB7}")))
            || (dcc_lower == "houdini" && lower.contains("\u{80E1}\u{8FEA}\u{5C3C}"));
        if matched && decision::allowed_application(&inst.dcc_type).is_ok() {
            return Some(TurnDecision {
                kind: DuplexKind::Execute,
                app: inst.dcc_type,
                launch: false,
                goal: trimmed.to_owned(),
                ..Default::default()
            });
        }
    }

    None
}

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
    if active_task.is_none()
        && let Some(decision) = fast_local_execute(raw_utterance, windows)
    {
        crate::diag::record(
            "duplex.fast_routed",
            json!({
                "app": decision.app,
                "launch": decision.launch,
                "raw": crate::diag::preview(raw_utterance, 72),
            }),
        );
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
    let live_dcc: Vec<serde_json::Value> = crate::dcc_ecosystem::cached_instances()
        .into_iter()
        .map(|i| {
            json!({
                "dcc": i.dcc_type,
                "label": i.label(),
                "id": i.instance_short,
                "ready": i.is_ready(),
            })
        })
        .collect();
    let payload = json!({
        "transcript": raw_utterance,
        "active_task": active_task,
        "open_windows": summarize_windows(windows),
        "installed_apps": cua::cached_installed_app_names(48),
        "live_dcc_mcp": live_dcc,
        "recent_memory": crate::memory::format_prompt_block(),
        "last_screen_note": last_screen_note(),
    });
    let mut opening = DUPLEX_PROMPT.to_owned();
    if let Some(custom) = format_custom_instructions_block() {
        opening.push('\n');
        opening.push_str(&custom);
    }
    let turn_input = format!("Input: {payload}");
    let started = std::time::Instant::now();
    let raw = decision::ask_router(agent, &opening, &turn_input, mode, emit).await?;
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
    const WINDOW_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(350);
    type WindowCacheEntry = (std::time::Instant, Vec<Target>);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<WindowCacheEntry>>> =
        std::sync::OnceLock::new();
    let mutex = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = mutex.lock()
        && let Some((captured_at, cached)) = guard.as_ref()
        && captured_at.elapsed() < WINDOW_CACHE_TTL
    {
        return cached.clone();
    }
    let fresh = tokio::time::timeout(
        std::time::Duration::from_millis(900),
        cua::desktop_windows_for_router(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    if !fresh.is_empty()
        && let Ok(mut guard) = mutex.lock()
    {
        *guard = Some((std::time::Instant::now(), fresh.clone()));
    }
    fresh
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

        let sw = parse_router_json(r#"{"kind":"screen_write","goal":"DCC MCP"}"#).unwrap();
        assert_eq!(sw.kind, DuplexKind::ScreenWrite);
        assert_eq!(sw.goal, "DCC MCP");

        let close = parse_router_json(r#"{"kind":"close_app","app":"Discord"}"#).unwrap();
        assert_eq!(close.kind, DuplexKind::CloseApp);
        assert_eq!(close.app, "Discord");

        let clr = parse_router_json(r#"{"kind":"clear_screen"}"#).unwrap();
        assert_eq!(clr.kind, DuplexKind::ClearScreen);
    }

    #[test]
    fn fast_local_execute_routes_unambiguous_launches_without_llm_and_defers_homophones() {
        let fast = fast_local_execute("通过开始菜单启动 blender 然后创建十个小球", &[]) // i18n-allow
            .expect("explicit launch should fast-route");
        assert_eq!(fast.kind, DuplexKind::Execute);
        assert_eq!(fast.app, "blender");
        assert!(fast.launch);

        let open_only = fast_local_execute("打开Blender", &[]).expect("open blender"); // i18n-allow
        assert_eq!(open_only.app, "blender");
        assert!(open_only.launch);

        // Homophones, questions, schedules, and chained multi-app asks still go to the LLM.
        assert!(fast_local_execute("打开本创建十个小球", &[]).is_none()); // i18n-allow
        assert!(fast_local_execute("打开Blender然后打开Maya", &[]).is_none()); // i18n-allow
        assert!(fast_local_execute("打开Blender可以吗？", &[]).is_none()); // i18n-allow
        assert!(fast_local_execute("五分钟后提醒我打开Blender", &[]).is_none()); // i18n-allow
    }

    #[test]
    fn local_shortcut_handles_filler_and_stop_without_clarification() {
        assert_eq!(local_shortcut("呃。").unwrap().kind, DuplexKind::Ignore);
        assert_eq!(local_shortcut("停止").unwrap().kind, DuplexKind::Stop);
        assert_eq!(local_shortcut("stop").unwrap().kind, DuplexKind::Stop);
        assert!(local_shortcut("切到三维建模软件").is_none());
    }

    #[test]
    fn parse_screen_write_extracts_desktop_text_and_ignores_in_app_requests() {
        assert_eq!(
            parse_screen_write("你给我把dcc mcp写在屏幕上").as_deref(), // i18n-allow
            Some("dcc mcp")
        );
        assert_eq!(
            parse_screen_write("把 DCC MCP 写在屏幕上吧").as_deref(), // i18n-allow
            Some("DCC MCP")
        );
        assert_eq!(
            parse_screen_write("在屏幕上写 Hello World").as_deref(), // i18n-allow
            Some("Hello World")
        );
        assert_eq!(
            parse_screen_write("手写 dcc mcp").as_deref(), // i18n-allow
            Some("dcc mcp")
        );
        assert_eq!(
            parse_screen_write("帮我手写 DCC MCP 在屏幕上").as_deref(), // i18n-allow
            Some("DCC MCP")
        );
        assert_eq!(
            parse_screen_write("write \"DCC MCP\" on the screen").as_deref(),
            Some("DCC MCP")
        );
        assert_eq!(
            parse_screen_write("handwrite DCC MCP").as_deref(),
            Some("DCC MCP")
        );
        assert_eq!(
            parse_screen_write("在屏幕写 dcc mcp").as_deref(), // i18n-allow
            Some("dcc mcp")
        );
        assert_eq!(
            parse_screen_write("在当前屏幕上写下“DCC-MCP”").as_deref(), // i18n-allow
            Some("DCC-MCP")
        );
        assert!(parse_screen_write("直接写在屏幕").is_none()); // i18n-allow
        assert!(is_handwrite_followup("直接写在屏幕")); // i18n-allow
        assert!(is_handwrite_followup(
            "在这我没看到你写在哪里,你再重新写一次"
        )); // i18n-allow
        // Style follow-ups must route to `is_handwrite_followup`, not literal text.
        assert!(parse_screen_write("呃,手写的那种").is_none()); // i18n-allow
        assert!(is_handwrite_followup("呃,手写的那种")); // i18n-allow
        assert!(is_handwrite_followup("用手写的方式")); // i18n-allow
        assert!(is_clear_screen_ink("擦掉屏幕上的字")); // i18n-allow
        assert!(is_clear_screen_ink("清屏")); // i18n-allow
        // Never hijack app-targeted writing or multi-step research/summary requests.
        assert!(parse_screen_write("在 Blender 里把 DCC MCP 写在屏幕上").is_none()); // i18n-allow
        assert!(parse_screen_write("能在屏幕上写字吗？").is_none()); // i18n-allow
        assert!(
            parse_screen_write(
                "帮我打开浏览器,然后搜索DCMCP。 然后最后再总结DCCMCP的特点写到屏幕上" // i18n-allow
            )
            .is_none()
        );
        assert!(
            parse_screen_write(
                "呃,帮我搜索DCCMCP,然后就是给我总结一下DCCMCP的特点写到屏幕上" // i18n-allow
            )
            .is_none()
        );
        // Compound browser/weather intents route directly in <1ms without blind router hop.
        let weather = fast_local_execute("今天深圳天气", &[]).unwrap(); // i18n-allow
        assert_eq!(weather.app, "chrome");
        let search_cmd = fast_local_execute(
            "帮我打开浏览器,然后搜索DCMCP。 然后最后再总结DCCMCP的特点写到屏幕上", // i18n-allow
            &[],
        )
        .unwrap();
        assert_eq!(search_cmd.app, "chrome");
    }

    #[test]
    fn parse_close_app_matches_explicit_quits_and_rejects_subfeature_or_hangup() {
        assert_eq!(parse_close_app("关闭blender").as_deref(), Some("blender")); // i18n-allow
        assert_eq!(parse_close_app("退出 Maya 吧").as_deref(), Some("Maya")); // i18n-allow
        assert_eq!(parse_close_app("帮我把 Maya 关掉").as_deref(), Some("Maya")); // i18n-allow
        assert_eq!(
            parse_close_app("帮我关闭我桌面上的vs code").as_deref(), // i18n-allow
            Some("vs code")
        );
        assert_eq!(
            parse_close_app("是的 关闭vs code").as_deref(), // i18n-allow
            Some("vs code")
        );
        assert_eq!(
            parse_close_app("呃,帮我关闭我桌面上的那个 飞书").as_deref(), // i18n-allow
            Some("飞书")
        );
        assert_eq!(
            parse_close_app("帮我关闭Slack").as_deref(), // i18n-allow
            Some("Slack")
        );
        assert_eq!(parse_close_app("quit blender").as_deref(), Some("blender"));
        assert!(parse_close_app("关闭 Blender 的阴影").is_none()); // i18n-allow
        assert!(parse_close_app("你退出吧").is_none()); // i18n-allow
        assert!(parse_close_app("关闭登录弹窗").is_none()); // i18n-allow
        assert!(parse_close_app("关闭这个网页").is_none()); // i18n-allow
        assert!(parse_close_app("可以关闭 Blender 吗？").is_none()); // i18n-allow
    }

    #[test]
    fn direct_visual_action_fast_dispatches_desktop_commands_and_skips_questions() {
        assert!(is_direct_visual_action("帮我接受这个权限")); // i18n-allow
        assert!(is_direct_visual_action("点击网页右上角的删除")); // i18n-allow
        assert!(is_direct_visual_action("往下滚动一点")); // i18n-allow
        assert!(is_direct_visual_action("click the submit button"));
        assert!(!is_direct_visual_action("今天天气怎么样？")); // i18n-allow
        assert!(!is_direct_visual_action("你好")); // i18n-allow
        assert!(!is_direct_visual_action("十分钟后提醒我喝水")); // i18n-allow
        assert!(!is_direct_visual_action("撤销上一步")); // i18n-allow
    }

    #[test]
    fn is_pure_launch_goal_distinguishes_open_only_from_compound_tasks() {
        assert!(is_pure_launch_goal("打开blender", "blender.exe")); // i18n-allow
        assert!(is_pure_launch_goal("打开Maya", "maya.exe")); // i18n-allow
        assert!(is_pure_launch_goal("从开始菜单打开blender", "blender.exe")); // i18n-allow
        assert!(!is_pure_launch_goal(
            "打开blender然后创建10个小球", // i18n-allow
            "blender.exe"
        ));
        assert!(!is_pure_launch_goal("打开Maya", "blender.exe")); // i18n-allow
    }

    #[test]
    fn asr_normalizer_and_correction_detectors_handle_real_voice_drift() {
        assert_eq!(normalize_asr_transcript("打开bl ender"), "打开Blender"); // i18n-allow
        assert_eq!(normalize_asr_transcript("搜索ggg mcp"), "搜索DCC-MCP"); // i18n-allow
        assert_eq!(
            normalize_asr_transcript("把gcc mcp的核心概要写到屏幕上"), // i18n-allow
            "把DCC-MCP的核心概要写到屏幕上"                            // i18n-allow
        );
        assert_eq!(
            normalize_asr_transcript("创建10个水小球"), // i18n-allow
            "创建10个小球"                              // i18n-allow
        );
        let bl = fast_local_execute("打开bl ender", &[]).unwrap(); // i18n-allow
        assert_eq!(bl.app, "blender");
        assert!(is_isolated_fragment("不是")); // i18n-allow
        assert!(is_isolated_fragment("gcc"));
        assert!(is_correction_utterance("是DCC-MCP啊")); // i18n-allow
        assert!(!is_correction_utterance("gcc"));
    }

    #[test]
    fn duplex_prompt_is_compact_and_custom_instructions_truncate_utf8_safely() {
        assert!(
            DUPLEX_PROMPT.len() < 1500,
            "DUPLEX_PROMPT bloated to {} bytes",
            DUPLEX_PROMPT.len()
        );
        let sample = "你好世界abc"; // i18n-allow
        assert_eq!(truncate_utf8_bytes(sample, 6), "你好"); // i18n-allow
        assert_eq!(truncate_utf8_bytes(sample, 7), "你好"); // i18n-allow
        assert_eq!(truncate_utf8_bytes(sample, 100), sample);
    }

    use rstest::rstest;

    #[rstest]
    #[case::browser_search("帮我快速搜索 Rust rstest 参数化测试并打开文档", false, "chrome", true)]
    #[case::browser_reuse_open("在浏览器搜索今日科技新闻", true, "chrome", false)]
    #[case::wechat_message_from_tray("给微信的文件传输助手发消息说构建已通过", false, "微信", true)]
    #[case::wechat_settings_from_tray("设置微信开启深色模式", false, "微信", true)]
    #[case::wechat_settings_when_open("帮我设置微信的快捷键", true, "微信", false)]
    #[case::qidian_message_from_tray("给企点的客户发消息说方案已同步", false, "企点", true)]
    #[case::feishu_message("在飞书里给研发群发条通知", false, "飞书", true)]
    fn fast_local_execute_routes_real_world_browser_im_and_settings_tasks(
        #[case] utterance: &str,
        #[case] target_already_open: bool,
        #[case] expected_app: &str,
        #[case] expected_launch: bool,
    ) {
        let open_windows = if target_already_open {
            vec![
                Target {
                    pid: 10,
                    window_id: 100,
                    title: "Google Chrome".into(),
                    app_name: "chrome.exe".into(),
                    class_name: "Chrome_WidgetWin_1".into(),
                    owner_window_id: None,
                    bounds: None,
                    is_foreground: true,
                    minimized: false,
                },
                Target {
                    pid: 20,
                    window_id: 200,
                    title: "微信".into(), // i18n-allow
                    app_name: "Weixin.exe".into(),
                    class_name: "Qt673QWindowIcon".into(),
                    owner_window_id: None,
                    bounds: None,
                    is_foreground: false,
                    minimized: false,
                },
            ]
        } else {
            Vec::new()
        };
        let decision = fast_local_execute(utterance, &open_windows)
            .unwrap_or_else(|| panic!("expected fast route for `{utterance}`"));
        assert_eq!(decision.kind, DuplexKind::Execute);
        assert_eq!(decision.app, expected_app);
        assert_eq!(decision.launch, expected_launch);
        assert_eq!(decision.goal, utterance);
    }
}
