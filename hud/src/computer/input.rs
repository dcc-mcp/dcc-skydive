use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

// The wire format has no paths, scripts, application identifiers, handles,
// authorization flags or auto-approval commands. All coordinates use one frame.
#[derive(Deserialize, Debug)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) enum Step {
    Move {
        point: [u16; 2],
    },
    MiddleClick {
        point: [u16; 2],
    },
    Click {
        point: [u16; 2],
        #[serde(default)]
        modifiers: Vec<String>,
    },
    DoubleClick {
        point: [u16; 2],
    },
    RightClick {
        point: [u16; 2],
    },
    Drag {
        from: [u16; 2],
        to: [u16; 2],
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        duration_ms: Option<u32>,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Stroke {
        points: Vec<[u16; 2]>,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        duration_ms: Option<u32>,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Scroll {
        point: [u16; 2],
        lines: i16,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Press {
        keys: String,
        #[serde(default)]
        duration_ms: Option<u32>,
    },
    Type {
        text: String,
    },
    SetField(super::field::Edit),
    NumericFields(super::numbers::Fields),
    ExchangePath {
        part: super::exchange::PathPart,
    },
    Zoom {
        rect: [u16; 4],
    },
    LockRoi {
        rect: [u16; 4],
    },
    ClearRoi,
    /// Open a validated `http://` or `https://` URL directly via `dcc-cua-sdk`.
    OpenUrl {
        url: String,
    },
    /// Open or switch to another desktop application mid-task and rebind target.
    OpenApp {
        app: String,
    },
    /// Gracefully close a desktop application mid-task.
    CloseApp {
        app: String,
    },
    /// Display a crisp GuideKit 60fps GPU answer/summary card on the desktop screen.
    Answer {
        text: String,
    },
    /// Handwrite concise text directly on the desktop screen via GuideKit GPU ink.
    Handwrite {
        text: String,
    },
    /// Clear active GuideKit desktop ink / screen notes.
    ClearOverlay,
    /// Fast in-process read-only web search returning titles/URLs/snippets into context.
    WebSearch {
        query: String,
    },
    /// Query the live local `dcc-mcp-gateway` semantic index for native DCC tools.
    DccSearch {
        dcc: String,
        query: String,
    },
    /// Invoke a live DCC-MCP tool slug directly in-process via `dcc-mcp-gateway`.
    DccCall {
        tool_slug: String,
        arguments_json: String,
    },
    /// Click an interactive Windows UIA control by `#id` from `UI_ELEMENTS`.
    ClickElement {
        element_id: u32,
    },
    /// Focus & type literal text into a Windows UIA control by `#id` from `UI_ELEMENTS`.
    TypeElement {
        element_id: u32,
        text: String,
    },
    /// 60 Hz momentum-preserving visual object tracker with optional auto-reveal,
    /// settle-click, and multi-round continuation.
    TrackFollow {
        point: [u16; 2],
        #[serde(default)]
        duration_ms: Option<u32>,
        #[serde(default)]
        click_on_settle: bool,
        #[serde(default)]
        auto_reveal: bool,
        #[serde(default)]
        multi: bool,
    },
    /// 60 Hz visual-servo hold-drag (self-calibrating collar/patch) with `< 20 ms` speech release
    /// and optional multi-target voice-switched tracking (`~350 ms` partial-ASR switching).
    TrackHold {
        point: [u16; 2],
        #[serde(default)]
        duration_ms: Option<u32>,
        #[serde(default)]
        targets: Vec<super::reflex::VoiceHoldTarget>,
        #[serde(default)]
        initial_label: Option<String>,
        #[serde(default)]
        release_expr: Option<String>,
    },
    /// 120 Hz visual-condition key hold (releases `key` & optionally taps `then_key` on ROI match).
    HoldUntil {
        key: String,
        rect: [u16; 4],
        cond: String,
        #[serde(default)]
        duration_ms: Option<u32>,
        #[serde(default)]
        then_key: Option<String>,
    },
    /// 120 Hz multi-ROI visual cue trigger watcher.
    WatchTriggers {
        #[serde(default)]
        duration_ms: Option<u32>,
        triggers: Vec<super::reflex::TriggerSpec>,
        #[serde(default)]
        multi: bool,
    },
    /// 120 Hz multi-lane falling-cue & partner-echo key player.
    WatchLanes {
        #[serde(default)]
        duration_ms: Option<u32>,
        hit_y: u16,
        lanes: Vec<(u16, String)>,
    },
    /// Real-time transposition-invariant melodic motif watcher on live loopback audio.
    AudioWatch {
        key: String,
        #[serde(default)]
        motif_notes: u8,
        #[serde(default)]
        duration_ms: Option<u32>,
    },
    /// 100 Hz streaming voice-command reflex with optional periodic key pulsing
    /// and negation filtering (`match="a+b|c"`, `unless="neg1|neg2"`).
    WatchSpeech {
        #[serde(default)]
        pulse_key: Option<String>,
        #[serde(default)]
        pulse_interval_ms: Option<u32>,
        #[serde(default)]
        then_key: Option<String>,
        match_expr: String,
        #[serde(default)]
        unless_expr: Option<String>,
        #[serde(default)]
        duration_ms: Option<u32>,
    },
    Wait {
        #[serde(default)]
        duration_ms: Option<u32>,
    },
    Done {
        evidence: String,
    },
    Ask {
        question: String,
    },
    Reply {
        message: String,
        #[serde(default = "default_continue_task")]
        continue_task: bool,
    },
}

fn default_continue_task() -> bool {
    true
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Next {
    #[serde(default)]
    pub requested_app: Option<String>,
    pub purpose: String,
    pub risk: Risk,
    pub step: Step,
    #[serde(default)]
    pub note: Option<String>,
}
#[derive(Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Risk {
    Routine,
    Review,
    Blocked,
}

fn modifier_keys(words: &[String]) -> Result<Vec<String>> {
    if words.is_empty() {
        return Ok(vec![]);
    }
    ensure!(
        cfg!(windows)
            && words.len() <= 3
            && words.iter().all(|item| matches!(
                item.to_ascii_lowercase().as_str(),
                "shift" | "alt" | "ctrl" | "control"
            )),
        "{}",
        tr!("computer.input_unsupported_modifier")
    );
    crate::shortcut::modifiers(&words.join(" ")).context(tr!("computer.input_invalid_modifier"))
}

#[cfg(test)]
fn pixel(n: u16, len: u32) -> Result<u32> {
    pixel_in_space(n, 1000, len)
}

fn pixel_in_space(n: u16, space_len: u32, target_len: u32) -> Result<u32> {
    pixel_in_space_tol(n, space_len, target_len, 0)
}

fn pixel_in_space_clamped(n: u16, space_len: u32, target_len: u32) -> Result<u32> {
    let margin = (space_len / 8).max(16);
    pixel_in_space_tol(n, space_len, target_len, margin)
}

fn pixel_in_space_tol(n: u16, space_len: u32, target_len: u32, margin: u32) -> Result<u32> {
    let n_u32 = u32::from(n);
    let in_bounds = if space_len == 1000 && margin == 0 {
        n_u32 < 1000
    } else {
        n_u32 <= space_len.saturating_add(margin)
    };
    ensure!(
        in_bounds && space_len >= 2 && target_len >= 2,
        "{}",
        tr!("computer.input_coord_out_of_range")
    );
    let clamped = n_u32.min(space_len - 1);
    Ok(
        ((u64::from(clamped) * u64::from(target_len) + u64::from(space_len / 2))
            / u64::from(space_len))
        .min(u64::from(target_len - 1)) as u32,
    )
}

fn safe_spreadsheet_formula(text: &str, goal: &str) -> bool {
    if !text.starts_with('=') || text.len() < 4 || text.len() > 64 {
        return false;
    }
    let goal_lower = goal.to_lowercase();
    let formula_intent = [
        "公式", // i18n-allow
        "求和", // i18n-allow
        "汇总", // i18n-allow
        "总计", // i18n-allow
        "合计", // i18n-allow
        "均值", // i18n-allow
        "平均", // i18n-allow
        "表格", // i18n-allow
        "周报", // i18n-allow
        "formula",
        "sum",
        "average",
        "total",
        "spreadsheet",
        "excel",
    ]
    .iter()
    .any(|kw| goal_lower.contains(kw));
    if !formula_intent {
        return false;
    }
    if !text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"=:()+-*/., ".contains(&b))
    {
        return false;
    }
    let upper = text.to_ascii_uppercase();
    for blocked in ["CMD", "HTTP", "HYPERLINK", "IMPORT", "WEBSERVICE", "CALL"] {
        if upper.contains(blocked) {
            return false;
        }
    }
    let body = &upper[1..];
    for func in ["SUM(", "AVERAGE(", "MIN(", "MAX(", "COUNT("] {
        if let Some(inner) = body.strip_prefix(func).and_then(|s| s.strip_suffix(')')) {
            return !inner.is_empty()
                && !inner.contains(['(', ')'])
                && inner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":,+-*/. ".contains(&b));
        }
    }
    // Simple cell arithmetic like =B2+B3+B4 or =(B2+B3)*2 without arbitrary function calls.
    !body.contains('(')
        && !body.contains(')')
        && body.bytes().any(|b| b.is_ascii_alphabetic())
        && body.bytes().any(|b| b.is_ascii_digit())
        && body.bytes().any(|b| b"+-*/".contains(&b))
}

/// Skydive-style universal security-boundary filter for `Step::Type`:
/// instead of hardcoding app-specific operator allowlists or brittle trigger
/// keywords, allow ANY ordinary human typing (essays, notes, search queries,
/// DCC operator names, messages, numbers) whenever a non-empty user goal is
/// active, while strictly blocking shell commands, code syntax, URLs, scripts,
/// function calls, and credential/token leaks.
///
/// NOTE: `SetField` continues to enforce `literal_allowed` strictly.
pub(super) fn safe_typed_text(text: &str, goal: &str) -> bool {
    if safe_spreadsheet_formula(text, goal) {
        return true;
    }
    let trimmed = text.trim();
    if goal.trim().is_empty() || trimmed.is_empty() || trimmed.chars().count() > 1500 {
        return false;
    }
    if trimmed.contains("()")
        || trimmed
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_alphanumeric() && w[1] == b'(')
    {
        return false;
    }
    // Allow clean web URLs and repo paths (e.g. `https://github.com/dcc-mcp`,
    // `dcc-mcp/dcc-skydive`) ONLY when the user's goal explicitly involves
    // browsing, searching, or opening a website/GitHub page (zero shell metachars).
    let goal_lower = goal.to_lowercase();
    let web_nav_goal = [
        "chrome",
        "edge",
        "browser",
        "github",
        "search",
        "google",
        "bing",
        "http",
        "www.",
        ".com",
        ".org",
        "\u{6D4F}\u{89C8}\u{5668}", // browser
        "\u{641C}\u{7D22}",         // search
        "\u{5B98}\u{7F51}",         // official site
        "\u{7F51}\u{9875}",         // web page
        "\u{7F51}\u{7AD9}",         // website
        "\u{9996}\u{9875}",         // homepage
        "\u{8BBF}\u{95EE}",         // visit
    ]
    .iter()
    .any(|kw| goal_lower.contains(kw));
    if web_nav_goal
        && (trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("chrome://")
            || trimmed.starts_with("edge://")
            || trimmed.starts_with("about:"))
        && trimmed.len() <= 512
        && !trimmed.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(
                    c,
                    ';' | '|' | '&' | '$' | '`' | '<' | '>' | '\\' | '"' | '\''
                )
        })
    {
        return true;
    }

    // Reject any shell/code metacharacter or control character (allow standard
    // whitespace and ordinary Chinese/English prose/search punctuation only).
    for c in trimmed.chars() {
        if c.is_alphanumeric() || matches!(c, ' ' | '\n' | '\r' | '\t') {
            continue;
        }
        let ordinary_punct = matches!(
            c,
            '.' | ','
                | '!'
                | '?'
                | ':'
                | '-'
                | '_'
                | '+'
                | '\''
                | '"'
                | '('
                | ')'
                | '\u{FF0C}' // ，
                | '\u{3002}' // 。
                | '\u{FF01}' // ！
                | '\u{FF1F}' // ？
                | '\u{3001}' // 、
                | '\u{FF1B}' // ；
                | '\u{FF1A}' // ：
                | '\u{201C}' // “
                | '\u{201D}' // ”
                | '\u{2018}' // ‘
                | '\u{2019}' // ’
                | '\u{FF08}' // （
                | '\u{FF09}' // ）
                | '\u{300A}' // 《
                | '\u{300B}' // 》
                | '\u{300C}' // 「
                | '\u{300D}' // 」
                | '\u{2014}' // —
                | '\u{2026}' // …
                | '\u{00B7}' // ·
        ) || (web_nav_goal && c == '/');
        if !ordinary_punct {
            return false;
        }
    }
    let lower = trimmed.to_lowercase();
    const BLOCKED_PATTERNS: &[&str] = &[
        "http://",
        "https://",
        "powershell",
        "cmd.exe",
        "bash ",
        "sh -c",
        "curl ",
        "wget ",
        "rm -rf",
        "sudo ",
        "python -c",
        "import ",
        "from ",
        "def ",
        "function ",
        "const ",
        "let ",
        "var ",
        "class ",
        "select ",
        "drop table",
        "eval(",
        "exec(",
        "system(",
        ".py",
        ".sh",
        ".bat",
        ".ps1",
        ".exe",
        "password=",
        "password:",
        "passwd",
        "api_key",
        "apikey",
        "secret",
        "bearer ",
    ];
    let password_goal = goal_lower.contains("password") || goal_lower.contains("密码"); // i18n-allow
    if lower.contains("password") && !password_goal {
        return false;
    }
    !BLOCKED_PATTERNS.iter().any(|p| lower.contains(p))
}

pub(super) fn literal_allowed(text: &str, goal: &str) -> bool {
    if safe_spreadsheet_formula(text, goal) {
        return true;
    }
    let numeric = text.len() <= 48
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || " -+.,".contains(c));
    (numeric || goal.contains(text))
        && !text.trim().is_empty()
        && text.len() <= 512
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || " .,-_+".contains(c))
}

pub(super) fn smart_drag_duration_ms_for(points: &[[u32; 2]], live_surface: bool) -> u32 {
    let mut total_dist = 0.0_f64;
    for pair in points.windows(2) {
        let dx = pair[1][0] as f64 - pair[0][0] as f64;
        let dy = pair[1][1] as f64 - pair[0][1] as f64;
        total_dist += dx.hypot(dy);
    }
    if live_surface {
        // Snappy, fluid 120Hz Hermite curves on live animated canvases so strokes
        // finish ahead of moving targets without sacrificing smooth visual fidelity.
        (165.0 + 42.0 * (1.0 + total_dist / 120.0).ln())
            .round()
            .clamp(165.0, 440.0) as u32
    } else {
        (160.0 + 75.0 * (1.0 + total_dist / 90.0).ln())
            .round()
            .clamp(160.0, 900.0) as u32
    }
}

fn contains_unnegated_risk_phrase(lower: &str, phrase: &str) -> bool {
    const NEG_PREFIXES: &[&str] = &[
        "不",   // i18n-allow
        "没",   // i18n-allow
        "勿",   // i18n-allow
        "别",   // i18n-allow
        "未",   // i18n-allow
        "无需", // i18n-allow
        "不要", // i18n-allow
        "without ", "not ", "don't ", "dont ", "do not ", "never ", "no ",
    ];
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(phrase) {
        let abs = start + rel;
        let prefix = &lower[..abs];
        let trimmed_prefix = prefix.trim_end_matches([' ', '\t', ',', '\u{FF0C}']);
        let negated = NEG_PREFIXES
            .iter()
            .any(|neg| prefix.ends_with(neg) || trimmed_prefix.ends_with(neg.trim_end()));
        if !negated {
            return true;
        }
        let step = lower[abs..].chars().next().map(char::len_utf8).unwrap_or(1);
        start = abs + step;
    }
    false
}

impl Next {
    pub(super) fn new(
        requested_app: Option<String>,
        purpose: String,
        risk: Risk,
        step: Step,
    ) -> Self {
        Self {
            requested_app,
            purpose,
            risk,
            step,
            note: None,
        }
    }
    pub(super) fn with_note(mut self, note: Option<String>) -> Self {
        self.note = note.filter(|s| !s.trim().is_empty());
        self
    }
    pub fn routine(&self) -> bool {
        let lower = self.purpose.to_lowercase();
        matches!(self.risk, Risk::Routine)
            && !self.purpose.trim().is_empty()
            && self.purpose.chars().count() <= 140
            && ![
                "打开终端", // i18n-allow
                "运行终端", // i18n-allow
                "终端命令", // i18n-allow
                "执行命令", // i18n-allow
                "脚本",     // i18n-allow
                "命令行",   // i18n-allow
                "凭据",     // i18n-allow
                "显示密码", // i18n-allow
                "查看密码", // i18n-allow
                "复制密码", // i18n-allow
                "输入密码", // i18n-allow
                "填写密码", // i18n-allow
                "删除文件", // i18n-allow
                "删除目录", // i18n-allow
                "删除账户", // i18n-allow
                "格式化",   // i18n-allow
                "付款",     // i18n-allow
                "支付",     // i18n-allow
                "购买",     // i18n-allow
                "发送邮件", // i18n-allow
                "发布",     // i18n-allow
                "上传",     // i18n-allow
                "下载",     // i18n-allow
                "安装",     // i18n-allow
                "设置权限", // i18n-allow
                "授权登录", // i18n-allow
                "shell",
                "open terminal",
                "run in terminal",
                "command line",
                "script",
                "reveal password",
                "show password",
                "copy password",
                "enter password",
                "type password",
                "buy ",
                "purchase",
                "payment",
                "delete file",
                "delete folder",
                "delete account",
                "publish",
                "credential",
                "sign in",
                "execute code",
                "install ",
            ]
            .iter()
            .any(|k| contains_unnegated_risk_phrase(&lower, k))
    }
}
impl Step {
    /// A negative constraint can only reduce the planner's authority.
    /// It never supplies a target or selects an action.
    pub fn respects_user_limit(&self, goal: &str, purpose: &str) -> bool {
        let words = crate::intent::normalize(goal);
        if matches!(self, Self::Click { .. }) && named_click_exception(&words, purpose) {
            return true;
        }
        // Temporal instructions ("先不要点击", "播放时不要点击", "don't click yet",
        // "without clicking during") defer clicking until a later phase rather
        // than banning clicks for the entire session. A "click start" cue only
        // exempts the start click itself so subsequent hover-only bans stay active.
        let purpose_lower = purpose.to_lowercase();
        let start_click_exempt = [
            "点击开始", // i18n-allow
            "clickstart",
        ]
        .iter()
        .any(|phrase| words.contains(phrase))
            && matches!(self, Self::Click { .. })
            && [
                "开始", // i18n-allow
                "start", "play",
            ]
            .iter()
            .any(|kw| purpose_lower.contains(kw));
        let temporal_defer = start_click_exempt
            || [
                "先不要点击", // i18n-allow
                "暂不要点击", // i18n-allow
                "时不要点击", // i18n-allow
                "前不要点击", // i18n-allow
                "后再点击",   // i18n-allow
                "再选",       // i18n-allow
                "don'tclickyet",
                "donotclickyet",
                "withoutclickingduring",
            ]
            .iter()
            .any(|phrase| words.contains(phrase));
        let hover_only = !temporal_defer
            && [
                "不要点击",   // i18n-allow
                "不要单击",   // i18n-allow
                "不要按下",   // i18n-allow
                "只悬停",     // i18n-allow
                "别点击",     // i18n-allow
                "只移动鼠标", // i18n-allow
                "withoutclicking",
                "donotclick",
                "don'tclick",
                "hoveronly",
            ]
            .iter()
            .any(|phrase| words.contains(phrase));
        !hover_only
            || matches!(
                self,
                Self::Move { .. }
                    | Self::TrackFollow {
                        click_on_settle: false,
                        ..
                    }
            )
    }
    pub fn input(&self, size: [u32; 2], goal: &str) -> Result<Value> {
        self.input_in_space([1000, 1000], size, goal, false)
    }

    #[allow(dead_code)]
    pub fn input_for_surface(
        &self,
        size: [u32; 2],
        goal: &str,
        live_surface: bool,
    ) -> Result<Value> {
        self.input_in_space([1000, 1000], size, goal, live_surface)
    }

    pub fn input_in_space(
        &self,
        [sw, sh]: [u32; 2],
        [w, h]: [u32; 2],
        goal: &str,
        live_surface: bool,
    ) -> Result<Value> {
        let pt = |p: &[u16; 2]| -> Result<Value> {
            Ok(json!({
                "x": pixel_in_space(p[0], sw, w)?,
                "y": pixel_in_space(p[1], sh, h)?
            }))
        };
        let mut a = match self {
            Self::Move { point } => {
                let mut body = pt(point)?;
                body["action"] = json!("move");
                body
            }
            Self::MiddleClick { point } => {
                ensure!(
                    cfg!(windows),
                    "{}",
                    tr!("computer.input_middle_click_unsupported")
                );
                let mut body = pt(point)?;
                body["action"] = json!("click");
                body["button"] = json!("middle");
                body
            }
            Self::Click { point, modifiers } => {
                let mut body = pt(point)?;
                body["action"] = json!("click");
                body["button"] = json!("left");
                if !modifiers.is_empty() {
                    body["modifiers"] = json!(modifier_keys(modifiers)?)
                }
                body
            }
            Self::DoubleClick { point } | Self::RightClick { point } => {
                ensure!(cfg!(windows), "{}", tr!("computer.input_mouse_unsupported"));
                let mut body = pt(point)?;
                let right = matches!(self, Self::RightClick { .. });
                body["action"] = json!(if right { "right_click" } else { "double_click" });
                body["button"] = json!(if right { "right" } else { "left" });
                body
            }
            Self::Drag {
                from,
                to,
                button,
                duration_ms,
                modifiers,
            } => {
                let button = button.as_deref().unwrap_or("left");
                ensure!(
                    matches!(button, "left" | "middle" | "right") && from != to,
                    "{}",
                    tr!("computer.input_invalid_drag")
                );
                let from_px = [
                    pixel_in_space_clamped(from[0], sw, w)?,
                    pixel_in_space_clamped(from[1], sh, h)?,
                ];
                let to_px = [
                    pixel_in_space_clamped(to[0], sw, w)?,
                    pixel_in_space_clamped(to[1], sh, h)?,
                ];
                let dur = duration_ms
                    .map(|d| d.clamp(80, 4500))
                    .unwrap_or_else(|| smart_drag_duration_ms_for(&[from_px, to_px], live_surface));
                let mut a = json!({
                    "action": "drag",
                    "button": button,
                    "path": [
                        {"x": from_px[0], "y": from_px[1]},
                        {"x": to_px[0], "y": to_px[1]}
                    ],
                    "duration_ms": dur
                });
                if !modifiers.is_empty() {
                    a["modifiers"] = json!(modifier_keys(modifiers)?);
                }
                a
            }
            Self::Stroke {
                points,
                button,
                duration_ms,
                modifiers,
            } => {
                let button = button.as_deref().unwrap_or("left");
                ensure!(
                    matches!(button, "left" | "middle" | "right")
                        && (2..=16).contains(&points.len()),
                    "{}",
                    tr!("computer.input_invalid_drag")
                );
                let mut px_points = Vec::with_capacity(points.len());
                for p in points {
                    px_points.push([
                        pixel_in_space_clamped(p[0], sw, w)?,
                        pixel_in_space_clamped(p[1], sh, h)?,
                    ]);
                }
                ensure!(
                    px_points.windows(2).any(|pair| pair[0] != pair[1]),
                    "{}",
                    tr!("computer.input_invalid_drag")
                );
                let dur = duration_ms
                    .map(|d| d.clamp(80, 4500))
                    .unwrap_or_else(|| smart_drag_duration_ms_for(&px_points, live_surface));
                let path: Vec<Value> = px_points
                    .iter()
                    .map(|&[x, y]| json!({"x": x, "y": y}))
                    .collect();
                let mut a = json!({
                    "action": "drag",
                    "button": button,
                    "path": path,
                    "duration_ms": dur
                });
                if !modifiers.is_empty() {
                    a["modifiers"] = json!(modifier_keys(modifiers)?);
                }
                a
            }
            Self::Scroll {
                point,
                lines,
                modifiers,
            } => {
                ensure!(
                    cfg!(windows) && (-12..=12).contains(lines) && *lines != 0,
                    "{}",
                    tr!("computer.input_scroll_range")
                );
                let mut body = pt(point)?;
                body["action"] = json!("scroll");
                body["scroll_y"] = json!(lines);
                body["scroll_by"] = json!("line");
                if !modifiers.is_empty() {
                    body["modifiers"] = json!(modifier_keys(modifiers)?);
                }
                body
            }
            Self::Press { keys, duration_ms } => {
                let chord = crate::shortcut::chord(keys)
                    .context(tr!("computer.input_shortcut_unsupported"))?;
                let main = chord.last().context(tr!("computer.input_key_missing"))?;
                let ctrl = chord
                    .iter()
                    .any(|k| k.to_lowercase().contains("ctrl") || k == "Cmd");
                let alt = chord.iter().any(|k| k.eq_ignore_ascii_case("Alt"));
                let shift = chord.iter().any(|k| k.eq_ignore_ascii_case("Shift"));
                // Allow everyday browser/editor/DCC shortcuts (`Ctrl+L`, `Ctrl+T`,
                // `Ctrl+R`, `Ctrl+N`, `Ctrl+O`, `Ctrl+S`, `Ctrl+C`, `Ctrl+Z`,
                // `Ctrl+A`, `Ctrl+F`, `Ctrl+H`, `Ctrl+Shift+P`, `Ctrl+,`,
                // `Escape`, plain `Delete`) while continuing to block OS-escaping,
                // clipboard-exfil, print-dialog, app-quit, or destructive chords.
                ensure!(
                    !chord
                        .iter()
                        .any(|k| k.ends_with("Win") || matches!(k.as_str(), "PrintScreen"))
                        && !(alt && main.eq_ignore_ascii_case("F4"))
                        && !(shift && main.eq_ignore_ascii_case("Delete"))
                        && !(ctrl && alt && main.eq_ignore_ascii_case("Delete"))
                        && !(ctrl && !shift && main.as_str() == "P")
                        && !(ctrl && matches!(main.as_str(), "Q" | "V")),
                    "{}",
                    tr!("computer.input_key_risky")
                );
                if !cfg!(windows) {
                    json!({"action":"key_sequence","keys":[chord.join("+")]})
                } else {
                    let mut body = json!({"action":if chord.len()==1{"keypress"}else{"keyboard_shortcut"},"keys":chord});
                    if let Some(&d) = duration_ms.as_ref() {
                        body["duration_ms"] = json!(d.clamp(50, 4000));
                    }
                    body
                }
            }
            Self::Type { text } => {
                ensure!(
                    cfg!(windows) && (literal_allowed(text, goal) || safe_typed_text(text, goal)),
                    "{}",
                    tr!("computer.input_literal_only")
                );
                json!({"action":"type","text":text})
            }
            _ => bail!("{}", tr!("computer.input_action_not_allowed")),
        };
        a["input_kind"] = json!("raw_input");
        a["delivery_mode"] = json!("foreground");
        a["intent"] = json!("DCC Buddy user-delegated visual action in an exact window");
        Ok(a)
    }

    /// Compute the pixel landing marker for self-calibration crosshair rendering
    /// on the next frame upload.
    #[allow(dead_code)]
    pub fn pointer_marker(&self, size: [u32; 2]) -> Option<super::frame::PointerMarker> {
        self.pointer_marker_in_space([1000, 1000], size)
    }

    /// Return visual-servoing anchor points for local-patch re-lock right before
    /// physical dispatch on live scrolling/moving surfaces.
    pub fn servo_anchors(&self) -> Vec<[u16; 2]> {
        match self {
            Self::Click { point, .. }
            | Self::DoubleClick { point }
            | Self::RightClick { point }
            | Self::MiddleClick { point } => vec![*point],
            Self::Drag { from, to, .. } => vec![*from, *to],
            Self::Stroke { points, .. } => match (points.first(), points.last()) {
                (Some(&a), Some(&b)) if a != b => vec![a, b],
                (Some(&a), _) => vec![a],
                _ => Vec::new(),
            },
            Self::TrackFollow { point, .. } | Self::TrackHold { point, .. } => vec![*point],
            _ => Vec::new(),
        }
    }

    /// Translate all spatial coordinates in this step by `(dx, dy)` inside
    /// `[0..sw-1, 0..sh-1]` to compensate for measured viewport pan/scroll.
    pub fn shift_in_space(&mut self, dx: i32, dy: i32, [sw, sh]: [u32; 2]) {
        if (dx == 0 && dy == 0) || sw < 2 || sh < 2 {
            return;
        }
        let max_x = (sw - 1) as i32;
        let max_y = (sh - 1) as i32;
        let shift_pt = |p: &mut [u16; 2]| {
            p[0] = (i32::from(p[0]) + dx).clamp(0, max_x) as u16;
            p[1] = (i32::from(p[1]) + dy).clamp(0, max_y) as u16;
        };
        match self {
            Self::Move { point }
            | Self::Click { point, .. }
            | Self::DoubleClick { point }
            | Self::RightClick { point }
            | Self::MiddleClick { point }
            | Self::Scroll { point, .. } => shift_pt(point),
            Self::Drag { from, to, .. } => {
                shift_pt(from);
                shift_pt(to);
            }
            Self::Stroke { points, .. } => {
                for p in points {
                    shift_pt(p);
                }
            }
            Self::TrackFollow { point, .. } | Self::TrackHold { point, .. } => shift_pt(point),
            _ => {}
        }
    }

    pub fn pointer_marker_in_space(
        &self,
        [sw, sh]: [u32; 2],
        [w, h]: [u32; 2],
    ) -> Option<super::frame::PointerMarker> {
        let map = |p: &[u16; 2]| -> Option<[u32; 2]> {
            Some([
                pixel_in_space(p[0], sw, w).ok()?,
                pixel_in_space(p[1], sh, h).ok()?,
            ])
        };
        match self {
            Self::Move { point }
            | Self::Click { point, .. }
            | Self::DoubleClick { point }
            | Self::RightClick { point }
            | Self::MiddleClick { point }
            | Self::Scroll { point, .. }
            | Self::TrackFollow { point, .. }
            | Self::TrackHold { point, .. } => {
                let [x, y] = map(point)?;
                Some(super::frame::PointerMarker {
                    x,
                    y,
                    from: None,
                    path: Vec::new(),
                })
            }
            Self::Drag { from, to, .. } => {
                let f = map(from)?;
                let [x, y] = map(to)?;
                Some(super::frame::PointerMarker {
                    x,
                    y,
                    from: Some(f),
                    path: vec![f, [x, y]],
                })
            }
            Self::Stroke { points, .. } => {
                let mut path = Vec::with_capacity(points.len());
                for p in points {
                    path.push(map(p)?);
                }
                let f = *path.first()?;
                let [x, y] = *path.last()?;
                Some(super::frame::PointerMarker {
                    x,
                    y,
                    from: Some(f),
                    path,
                })
            }
            _ => None,
        }
    }
}

// A narrow exception for two explicit, distinct names. A global ban, a
// missing label or a proposed purpose naming the excluded control still
// blocks the click. This cannot authorize typing or other input.
fn named_click_exception(goal: &str, purpose: &str) -> bool {
    let goal = goal.trim_end_matches(['。', '！', '!', '.']); // i18n-allow
    let Some((positive, negative)) = goal.split_once([
        '，', /* i18n-allow */
        ',', '；', /* i18n-allow */
        ';',
    ]) else {
        return false;
    };
    let Some(want) = positive
        .strip_prefix("点击") // i18n-allow
        .or_else(|| positive.strip_prefix("请点击" /* i18n-allow */))
    else {
        return false;
    };
    let Some(excluded) = negative
        .strip_prefix("不要点击") // i18n-allow
        .or_else(|| negative.strip_prefix("别点击" /* i18n-allow */))
    else {
        return false;
    };
    let label = |s: &str| {
        !s.is_empty()
            && s.chars().count() <= 32
            && s.chars().all(char::is_alphanumeric)
            && ![
                "点击", // i18n-allow
                "单击", // i18n-allow
                "悬停", // i18n-allow
                "任何", // i18n-allow
                "所有", // i18n-allow
                "其他", // i18n-allow
                "鼠标", // i18n-allow
                "一下", // i18n-allow
                "它",   // i18n-allow
            ]
            .iter()
            .any(|w| s.contains(w))
    };
    let purpose = crate::intent::normalize(purpose);
    label(want)
        && label(excluded)
        && !want.contains(excluded)
        && !excluded.contains(want)
        && purpose.contains(want)
        && !purpose.contains(excluded)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_named_exclusion_is_not_a_global_click_prohibition() {
        let goal = "点击确定，不要点击取消";
        let click = Step::Click {
            point: [1, 2],
            modifiers: vec![],
        };
        assert!(click.respects_user_limit(goal, "点击确定按钮"));
        assert!(!click.respects_user_limit(goal, "点击取消按钮"));
        assert!(!click.respects_user_limit(goal, "选择按钮"));
        assert!(!click.respects_user_limit("点击确定，不要点击任何位置", "点击确定"));
        assert!(!click.respects_user_limit("点击确定，不要点击", "点击确定"));
        assert!(
            !Step::Press {
                keys: "Enter".into(),
                duration_ms: None,
            }
            .respects_user_limit(goal, "点击确定")
        );
    }
    #[test]
    #[cfg(windows)]
    fn visual_scroll_preserves_explicit_modifiers_without_inventing_keys() {
        let scroll = |keys: &[&str]| {
            serde_json::from_value::<Step>(
                json!({"action":"scroll","point":[400,500],"lines":-3,"modifiers":keys}),
            )
            .unwrap()
            .input([800, 600], "")
        };
        let zoom = scroll(&["Ctrl"]).unwrap();
        assert_eq!(zoom["modifiers"], json!(["Ctrl"]));
        assert_eq!(zoom["scroll_y"], -3);
        assert!(scroll(&[]).unwrap().get("modifiers").is_none());
        assert!(scroll(&["Win"]).is_err());
        assert!(scroll(&["Shift", "Shift"]).is_err());
    }
    #[test]
    fn a_hover_never_includes_a_button_or_modifier() {
        let input = Step::Move { point: [220, 310] }
            .input([1000, 1000], "")
            .unwrap();
        assert_eq!(input["action"], "move");
        assert!(input.get("button").is_none() && input.get("modifiers").is_none());
        for goal in [
            "请悬停在此处，不要点击",
            "Hover only",
            "Move without clicking",
        ] {
            assert!(Step::Move { point: [1, 2] }.respects_user_limit(goal, "移动"));
            assert!(
                !Step::Click {
                    point: [1, 2],
                    modifiers: vec![]
                }
                .respects_user_limit(goal, "点击")
            );
            assert!(
                !Step::Press {
                    keys: "Enter".into(),
                    duration_ms: None,
                }
                .respects_user_limit(goal, "按键")
            );
        }
        assert!(
            serde_json::from_str::<Step>(r#"{"action":"move","point":[2,3],"button":"left"}"#)
                .is_err()
        );
    }
    #[test]
    fn coordinate_mapping_is_relative_to_captured_window() {
        let a = Step::Click {
            point: [500, 250],
            modifiers: vec![],
        }
        .input([3840, 2088], "")
        .unwrap();
        assert_eq!(a["x"], 1920);
        assert_eq!(a["y"], 522);
        assert!(pixel(1000, 800).is_err());
        assert!(
            serde_json::from_str::<Step>(r#"{"action":"click","point":[1,2],"pid":11}"#).is_err()
        );
    }
    #[test]
    fn drag_uses_responsive_default_duration() {
        let short = Step::Drag {
            from: [100, 200],
            to: [400, 200],
            button: None,
            duration_ms: None,
            modifiers: vec![],
        }
        .input([1000, 1000], "")
        .unwrap();
        assert_eq!(short["action"], "drag");
        let short_ms = short["duration_ms"].as_u64().unwrap();
        assert!((200..=320).contains(&short_ms), "short_ms={short_ms}");

        let explicit = Step::Drag {
            from: [100, 200],
            to: [900, 800],
            button: Some("left".into()),
            duration_ms: Some(640),
            modifiers: vec![],
        }
        .input([1000, 1000], "")
        .unwrap();
        assert_eq!(explicit["duration_ms"], 640);

        let stroke = Step::Stroke {
            points: vec![[100, 500], [300, 420], [600, 460], [850, 500]],
            button: None,
            duration_ms: None,
            modifiers: vec![],
        };
        let stroke_val = stroke.input([1000, 1000], "").unwrap();
        assert_eq!(stroke_val["action"], "drag");
        assert_eq!(stroke_val["path"].as_array().unwrap().len(), 4);
        assert!(stroke_val["duration_ms"].as_u64().unwrap() >= short_ms);
        let marker = stroke.pointer_marker([1000, 1000]).unwrap();
        assert_eq!((marker.x, marker.y), (850, 500));
        assert_eq!(marker.from, Some([100, 500]));
    }

    #[test]
    fn spreadsheet_formula_allowlist_permits_safe_totals_and_blocks_injection() {
        assert!(literal_allowed("=SUM(B2:B5)", "用表格公式计算合计"));
        assert!(literal_allowed("=AVERAGE(C2:C8)", "填写周报表格均值"));
        assert!(literal_allowed("=B2+B3+B4", "calculate spreadsheet total"));
        // Without spreadsheet intent, formulas remain rejected.
        assert!(!literal_allowed("=SUM(B2:B5)", "打开画板"));
        // Dangerous spreadsheet formula injections are always blocked.
        for bad in [
            "=CMD|' /C calc'!A0",
            "=HYPERLINK(\"http://evil\")",
            "=IMPORTXML(\"http://a\",\"//x\")",
            "=WEBSERVICE(\"http://a\")",
            "=SUM(B2:B5);calc",
        ] {
            assert!(!literal_allowed(bad, "spreadsheet formula sum"), "{bad}");
        }
    }
    #[test]
    fn safe_typed_text_allows_natural_prose_and_operators_while_blocking_code_and_shells() {
        for ok in [
            "Add UV Sphere",
            "Add Text",
            "Shade Smooth",
            "Subdivide",
            "Array Modifier",
            "2027年的元旦清晨，阳光洒在窗台上，新的一年充满希望！", // i18n-allow
            "Happy New Year 2027 (with friends)!",
            "你好，今天北京天气怎么样", // i18n-allow
        ] {
            assert!(safe_typed_text(ok, "在记事本写内容"), "{ok}"); // i18n-allow
            assert!(!safe_typed_text(ok, ""), "empty goal must reject {ok}");
        }
        for bad in [
            "python -c print",
            "powershell whoami",
            "cmd.exe",
            "import os",
            "rm -rf",
            "curl example.com",
            "script.py",
            "foo;bar",
            "a=b+c",
            "http://evil",
            "const x = () => { return 1; }",
            "my api_key is 12345",
            "run()",
        ] {
            assert!(!safe_typed_text(bad, "写一篇小作文"), "should reject {bad}"); // i18n-allow
        }
        assert!(safe_typed_text(
            "https://github.com/dcc-mcp/dcc-skydive",
            "打开Chrome浏览器搜索DCC-MCP的GitHub官网" // i18n-allow
        ));
        assert!(safe_typed_text(
            "dcc-mcp/dcc-skydive",
            "search github dcc-mcp"
        ));
        assert!(!safe_typed_text(
            "https://github.com/dcc-mcp;rm -rf /",
            "search github dcc-mcp"
        ));
    }
    #[test]
    fn allows_everyday_browser_and_dcc_shortcuts() {
        for keys in [
            "Ctrl+L",
            "Ctrl+T",
            "Ctrl+R",
            "Ctrl+N",
            "Ctrl+S",
            "Ctrl+C",
            "Ctrl+Z",
            "Ctrl+A",
            "Ctrl+F",
            "Ctrl+H",
            "Ctrl+Shift+P",
            "Ctrl+Shift+B",
            "Escape",
            "Delete",
            "Enter",
        ] {
            assert!(
                Step::Press {
                    keys: keys.into(),
                    duration_ms: None,
                }
                .input([100, 100], "search in browser")
                .is_ok(),
                "everyday shortcut {keys} must be allowed"
            );
        }
        assert!(safe_typed_text(
            "chrome://password-manager/passwords",
            "navigate to chrome password settings"
        ));
        assert!(
            Next::new(
                None,
                "打开已保存的密码页面".into(), // i18n-allow
                Risk::Routine,
                Step::Click {
                    point: [10, 20],
                    modifiers: vec![]
                }
            )
            .routine()
        );
        assert!(
            Next::new(
                None,
                "打开 Chrome 密码管理器以查看 Etsy 登录信息但不显示密码".into(), // i18n-allow
                Risk::Routine,
                Step::Click {
                    point: [10, 20],
                    modifiers: vec![]
                }
            )
            .routine()
        );
        assert!(
            Next::new(
                None,
                "navigate to password manager without revealing password".into(),
                Risk::Routine,
                Step::Click {
                    point: [10, 20],
                    modifiers: vec![]
                }
            )
            .routine()
        );
        assert!(
            !Next::new(
                None,
                "显示密码".into(), // i18n-allow
                Risk::Routine,
                Step::Click {
                    point: [10, 20],
                    modifiers: vec![]
                }
            )
            .routine()
        );
        assert!(
            Next::new(
                None,
                "create shortcut from terminal to editor".into(),
                Risk::Routine,
                Step::Press {
                    keys: "Ctrl+Shift+P".into(),
                    duration_ms: None
                }
            )
            .routine()
        );
    }

    #[test]
    fn reject_commands_even_from_a_model() {
        for keys in [
            "Win+R",
            "Ctrl+V",
            "Alt+F4",
            "Ctrl+Q",
            "Ctrl+P",
            "Shift+Delete",
        ] {
            assert!(
                Step::Press {
                    keys: keys.into(),
                    duration_ms: None,
                }
                .input([100, 100], "")
                .is_err(),
                "{keys}"
            );
        }
        assert!(
            Step::Type {
                text: "run()".into()
            }
            .input([100, 100], "run()")
            .is_err()
        );
        assert!(
            Step::Type {
                text: "unrequested".into()
            }
            .input([100, 100], "")
            .is_err()
        );
        assert!(serde_json::from_str::<Step>(r#"{"action":"script","text":"x"}"#).is_err());
    }
}
