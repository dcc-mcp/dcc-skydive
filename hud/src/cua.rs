//! DCC-CUA terminal_task transport. One child and one connection per exact lease.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

pub const VERSION: &str = "1.35.0";

#[derive(Debug, Default)]
pub(crate) struct FocusLeft {
    /// `true` when the runtime could not prove the input was withheld.
    pub input_maybe_sent: bool,
}
impl std::fmt::Display for FocusLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&tr!("computer.cua_focus_left"))
    }
}
impl std::error::Error for FocusLeft {}
const fn digest(value: Option<&'static str>) -> &'static str {
    match value {
        Some(hash) => hash,
        None => "",
    }
}
#[cfg(windows)]
const BINARIES: [(&str, &str); 3] = [
    ("dcc-cua.exe", digest(option_env!("DCC_BUDDY_CUA_SHA256"))),
    (
        "dcc-cua-uia.exe",
        digest(option_env!("DCC_BUDDY_CUA_UIA_SHA256")),
    ),
    (
        "dcc_cua_sdk.dll",
        digest(option_env!("DCC_BUDDY_CUA_SDK_SHA256")),
    ),
];
#[cfg(target_os = "macos")]
const BINARIES: [(&str, &str); 2] = [
    ("dcc-cua", digest(option_env!("DCC_BUDDY_CUA_SHA256"))),
    (
        "libdcc_cua_sdk.dylib",
        digest(option_env!("DCC_BUDDY_CUA_SDK_SHA256")),
    ),
];
#[cfg(target_os = "linux")]
const BINARIES: [(&str, &str); 2] = [
    ("dcc-cua", digest(option_env!("DCC_BUDDY_CUA_SHA256"))),
    (
        "libdcc_cua_sdk.so",
        digest(option_env!("DCC_BUDDY_CUA_SDK_SHA256")),
    ),
];

pub fn child_process(path: PathBuf) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.env_remove("CUEMESH_TOKEN")
        .env_remove("DCC_BUDDY_TURN_CREDENTIAL")
        .kill_on_drop(true);
    cmd
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Target {
    pub pid: u32,
    pub window_id: u64,
    pub title: String,
    pub app_name: String,
    #[serde(default)]
    pub class_name: String,
    #[serde(default)]
    pub owner_window_id: Option<u64>,
    #[serde(default)]
    pub bounds: Option<WindowBounds>,
    #[serde(default, alias = "active", alias = "is_focused")]
    pub is_foreground: bool,
    #[serde(default)]
    pub minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBounds {
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
}

impl Target {
    pub fn same_window(&self, current: &Self) -> bool {
        self.pid == current.pid
            && self.window_id == current.window_id
            && self.app_name == current.app_name
            && self.class_name == current.class_name
            && self.title == current.title
    }
    pub fn matches(&self, obj: &Value) -> bool {
        self.pid != 0
            && self.window_id != 0
            && obj["process_id"] == self.pid
            && obj["window_handle"] == self.window_id
    }
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Guide,
    Controls,
    Field,
    Form,
    Menu,
    Pointer,
    Computer,
    Document,
}
impl Scope {
    pub fn actions(self) -> Value {
        let (names, kind, tier): (&[&str], _, _) = match self {
            Self::Guide | Self::Document => return json!([]),
            Self::Controls => (&["click", "toggle", "set_text"], "semantic", "task_grant"),
            Self::Field => (&["set_text"], "semantic", "task_grant"),
            Self::Form => (&["set_text", "toggle"], "semantic", "task_grant"),
            Self::Menu => (&["click"], "semantic", "task_grant"),
            Self::Pointer | Self::Computer if !cfg!(windows) => (
                &["move", "click", "drag", "key_sequence"],
                "raw_input",
                "raw_input",
            ),
            Self::Pointer | Self::Computer => (
                &[
                    "move",
                    "click",
                    "right_click",
                    "double_click",
                    "drag",
                    "scroll",
                    "keypress",
                    "keyboard_shortcut",
                    "key_sequence",
                    "type",
                ],
                "raw_input",
                "raw_input",
            ),
        };
        Value::Array(names.iter().map(|a|json!({"action":a,"input_kind":kind,"authorization_category":tier,"secret_input":false})).collect())
    }
}

pub fn verify_bundle() -> Result<PathBuf> {
    #[cfg(any(windows, target_os = "linux"))]
    let dir = std::env::current_exe()?.with_file_name("cua");
    #[cfg(target_os = "macos")]
    let dir = std::env::current_exe()?.with_file_name("../Helpers");
    for (name, sha) in BINARIES {
        ensure!(
            sha.len() == 64,
            "{}",
            tr!("computer.cua_missing_bundle_digest", name = name)
        );
        verify_file(&dir.join(name), sha)
            .with_context(|| tr!("computer.cua_missing_bundle_file", name = name))?;
    }
    Ok(dir.join(BINARIES[0].0))
}
fn verify_file(path: &std::path::Path, hash: &str) -> Result<()> {
    use std::fs::OpenOptions;
    let mut options = OpenOptions::new();
    options.read(true);
    // On Windows, keep verified binaries open without sharing write or delete access.
    // Repeated commands can reuse the check until this application exits.
    #[cfg(windows)]
    static PINNED: std::sync::Mutex<Vec<(PathBuf, String, std::fs::File)>> =
        std::sync::Mutex::new(Vec::new());
    #[cfg(windows)]
    let mut guard = PINNED.lock().unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        if guard.iter().any(|(p, sha, _)| p == path && sha == hash) {
            return Ok(());
        }
        options.share_mode(1);
    }
    let mut file = options.open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)?;
    ensure!(
        format!("{:x}", digest.finalize()) == hash,
        "{}",
        tr!("computer.cua_verify_failed")
    );
    #[cfg(windows)]
    guard.push((path.to_owned(), hash.to_owned(), file));
    Ok(())
}
pub fn verified_exe(name: &str, hash: &str) -> Result<PathBuf> {
    let path = std::env::current_exe()?.with_file_name(name);
    verify_file(&path, hash)?;
    Ok(path)
}
fn command() -> Result<Command> {
    let mut cmd = child_process(verify_bundle()?);
    cmd.kill_on_drop(true)
        .env_remove("CUEMESH_TOKEN")
        .env("DCC_CUA_NO_UPDATE_CHECK", "1")
        .stderr(Stdio::null());
    Ok(cmd)
}
pub async fn windows() -> Result<Vec<Target>> {
    matching_windows(None).await
}

pub type Binding = (u32, u64);

pub async fn matching_windows(exact: Option<Binding>) -> Result<Vec<Target>> {
    discover(exact, exact.map(|v| v.0)).await
}
pub async fn for_process(pid: u32) -> Result<Vec<Target>> {
    ensure!(pid != 0, "{}", tr!("computer.cua_invalid_pid"));
    discover(None, Some(pid)).await
}
async fn discover(exact: Option<Binding>, pid: Option<u32>) -> Result<Vec<Target>> {
    let mut list = command()?;
    list.args(["list", "--on-screen", "--via", "local"]);
    if let Some(pid) = pid {
        ensure!(pid > 0, "{}", tr!("computer.cua_invalid_target_pid"));
        list.args(["--pid", &pid.to_string()]);
    }
    if let Some((_, window)) = exact {
        ensure!(window > 0, "{}", tr!("computer.cua_invalid_binding"));
        list.args(["--window-id", &window.to_string()]);
    }
    let out = timeout(Duration::from_secs(12), list.output()).await??;
    ensure!(
        out.status.success(),
        "{}",
        tr!("computer.cua_window_list_failed")
    );
    let mut items: Vec<Target> = serde_json::from_slice(&out.stdout)?;
    items.retain(|t| {
        pid.is_none_or(|p| t.pid == p)
            && exact.is_none_or(|binding| binding == (t.pid, t.window_id))
            && t.pid != std::process::id()
            && t.window_id != 0
            && t.pid != 0
            && !t.title.trim().is_empty()
            && !t.minimized
            && !matches!(
                t.class_name.as_str(),
                "ConsoleWindowClass"
                    | "Tao Thread Event Target"
                    | "Shell_TrayWnd"
                    | "Progman"
                    | "WorkerW"
            )
    });
    ensure!(
        exact.is_none() || items.len() == 1,
        "{}",
        tr!("computer.cua_window_closed")
    );
    Ok(items)
}

pub async fn apps() -> Result<Vec<Value>> {
    let out = timeout(
        Duration::from_secs(15),
        command()?.args(["apps", "--via", "local"]).output(),
    )
    .await??;
    ensure!(
        out.status.success(),
        "{}",
        tr!("computer.cua_apps_read_failed")
    );
    let data: Value = serde_json::from_slice(&out.stdout)?;
    Ok(data["apps"]
        .as_array()
        .context(tr!("computer.cua_app_catalog_unavailable"))?
        .clone())
}

pub async fn activate(target: &Target) -> Result<()> {
    let out = timeout(
        Duration::from_secs(8),
        command()?
            .args([
                "activate",
                "--pid",
                &target.pid.to_string(),
                "--window-id",
                &target.window_id.to_string(),
            ])
            .output(),
    )
    .await??;
    ensure!(
        out.status.success()
            && windows()
                .await?
                .iter()
                .any(|w| w.pid == target.pid && w.window_id == target.window_id && w.is_foreground),
        "{}",
        tr!("computer.cua_activate_failed")
    );
    Ok(())
}

pub async fn launch(item: &Value) -> Result<()> {
    #[cfg(target_os = "linux")]
    let (option, argument) = linux_launch(item)?;
    #[cfg(windows)]
    let (option, argument) = windows_launch(item)?;
    #[cfg(target_os = "macos")]
    let (option, argument) = (
        "--bundle-id",
        item["bundle_id"]
            .as_str()
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .context(tr!("computer.cua_launch_missing_bundle"))?,
    );
    let out = timeout(
        Duration::from_secs(18),
        command()?.args(["launch", option, argument]).output(),
    )
    .await??;
    verify_launch(out).await.map(|_| ())
}
pub async fn launch_for_task(item: &Value) -> Result<u32> {
    #[cfg(target_os = "linux")]
    let (option, argument) = linux_launch(item)?;
    #[cfg(windows)]
    let (option, argument) = windows_launch(item)?;
    #[cfg(target_os = "macos")]
    let (option, argument) = (
        "--bundle-id",
        item["bundle_id"]
            .as_str()
            .filter(|v| !v.starts_with('-') && !v.is_empty())
            .context(tr!("computer.cua_launch_missing_id"))?,
    );
    let output = timeout(
        Duration::from_secs(24),
        command()?.args(["launch", option, argument]).output(),
    )
    .await??;
    launch_receipt(&output)
}

/// Launch a new, explicitly selected catalog application for an exchange.
/// The planner cannot supply a program path, flags or URLs.
pub(crate) struct ExchangeProgram(PathBuf);

/// One local catalog lookup resolves both explicitly named applications. This
/// type can only be constructed from a unique, matching desktop entry.
pub(crate) async fn exchange_programs(labels: &[String; 2]) -> Result<[ExchangeProgram; 2]> {
    crate::timing::mark("catalog_lookup_started");
    let catalog = apps().await?;
    let result = [
        exchange_program(&labels[0], &catalog)?,
        exchange_program(&labels[1], &catalog)?,
    ];
    ensure!(
        result[0].0 != result[1].0,
        "{}",
        tr!("computer.cua_exchange_same_program")
    );
    crate::timing::mark("catalog_pair_ready");
    Ok(result)
}

fn exchange_program(label: &str, apps: &[Value]) -> Result<ExchangeProgram> {
    crate::decision::allowed_application(label)?;
    let mut matching = apps
        .iter()
        .filter(|item| item["kind"] == "desktop" && item["name"] == label);
    let item = matching
        .next()
        .context(tr!("computer.cua_exchange_app_missing"))?;
    ensure!(
        matching.next().is_none(),
        "{}",
        tr!("computer.cua_exchange_duplicate")
    );
    let path = std::path::Path::new(
        item["launch_path"]
            .as_str()
            .context(tr!("computer.cua_exchange_missing_path"))?,
    );
    ensure!(
        cfg!(windows)
            && path.is_absolute()
            && path.is_file()
            && path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("exe")),
        "{}",
        tr!("computer.cua_exchange_need_windows")
    );
    let name = path
        .file_stem()
        .and_then(|v| v.to_str())
        .context(tr!("computer.cua_exchange_invalid_program"))?;
    // A launcher may exit immediately. A same-directory application with
    // the catalog's exact base name provides a verifiable window-owning PID.
    let path = match name.strip_suffix("-launcher") {
        Some(stem)
            if label
                .split_whitespace()
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case(stem)) =>
        {
            let direct = path.with_file_name(format!("{stem}.exe"));
            ensure!(
                direct.is_file() && !direct.is_symlink(),
                "{}",
                tr!("computer.cua_exchange_main_unverified")
            );
            direct
        }
        _ => path.to_owned(),
    };
    let program = path
        .file_stem()
        .and_then(|v| v.to_str())
        .context(tr!("computer.cua_exchange_invalid_program"))?;
    crate::decision::allowed_application(program)?;
    ensure!(
        label
            .split_whitespace()
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(program)),
        "{}",
        tr!("computer.cua_exchange_name_mismatch")
    );
    ensure!(
        !path.is_symlink(),
        "{}",
        tr!("computer.cua_exchange_path_unverified")
    );
    Ok(ExchangeProgram(path))
}

pub(crate) async fn launch_exchange(program: &ExchangeProgram) -> Result<u32> {
    let path = &program.0;
    let metadata =
        std::fs::symlink_metadata(path).context(tr!("computer.cua_exchange_missing_exe"))?;
    ensure!(
        metadata.is_file(),
        "{}",
        tr!("computer.cua_exchange_file_changed")
    );
    crate::timing::mark("exchange_launch_requested");
    let output = timeout(
        Duration::from_secs(30),
        command()?
            .args(["launch", "--path"])
            .arg(path)
            .arg("--new-instance")
            .output(),
    )
    .await??;
    launch_receipt(&output)
}

#[cfg(target_os = "linux")]
fn linux_launch(item: &Value) -> Result<(&str, &str)> {
    let path = item["launch_path"]
        .as_str()
        .context(tr!("computer.cua_linux_missing_desktop"))?;
    ensure!(
        !path.is_empty()
            && !path.starts_with('-')
            && !path.contains("..")
            && path
                .chars()
                .all(|c| c.is_alphanumeric() || "/_-.".contains(c)),
        "{}",
        tr!("computer.cua_linux_desktop_only")
    );
    let label = std::path::Path::new(path)
        .file_name()
        .and_then(|v| v.to_str())
        .context(tr!("computer.cua_invalid_launch_item"))?;
    crate::decision::allowed_application(label)?;
    Ok(("--launch-path", path))
}

#[cfg(windows)]
fn windows_launch(item: &Value) -> Result<(&str, &str)> {
    let path = item["launch_path"]
        .as_str()
        .context(tr!("computer.cua_missing_launch_entry"))?;
    let (option, argument) = if let Some(id) = path.strip_prefix("shell:appsFolder\\") {
        ensure!(
            item["kind"] == "uwp" && !id.contains(['\\', '/', ' ']),
            "{}",
            tr!("computer.cua_launch_unsupported")
        );
        ("--aumid", id)
    } else {
        let file = std::path::Path::new(path);
        ensure!(
            file.is_absolute()
                && file.is_file()
                && file
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
            "{}",
            tr!("computer.cua_installed_required")
        );
        ("--path", path)
    };
    Ok((option, argument))
}

fn launch_receipt(out: &std::process::Output) -> Result<u32> {
    let reply: Value =
        serde_json::from_slice(&out.stdout).context(tr!("computer.cua_launch_parse_failed"))?;
    launch_pid(&reply, out.status.success())
}

fn launch_pid(reply: &Value, process_ok: bool) -> Result<u32> {
    let receipt = &reply["structuredContent"];
    if !process_ok
        || reply["success"] == false
        || reply["error"].is_object()
        || reply["isError"] == true
        || receipt["success"] == false
        || receipt["ok"] == false
    {
        // Child error strings can contain paths and arguments. Only report
        // fixed categories and never use a PID from a failed reply.
        let code = reply.pointer("/error/code").and_then(Value::as_str);
        let detail = reply
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .or_else(|| reply.pointer("/error/message").and_then(Value::as_str))
            .or_else(|| reply["message"].as_str())
            .unwrap_or_default()
            .to_lowercase();
        let (label, reason) = if detail.contains("0x80070005")
            || detail.contains("access is denied")
            || detail.contains("拒绝访问" /* i18n-allow */)
        {
            (
                "launch_access_denied",
                tr!("computer.cua_launch_access_denied"),
            )
        } else if detail.contains("0x80070002")
            || detail.contains("not found")
            || detail.contains("找不到" /* i18n-allow */)
        {
            (
                "launch_missing_application",
                tr!("computer.cua_launch_missing_application"),
            )
        } else if detail.contains("timeout") || detail.contains("timed out") {
            (
                "launch_backend_timeout",
                tr!("computer.cua_launch_backend_timeout"),
            )
        } else if detail.contains("failed to launch") {
            (
                "launch_shell_failed",
                tr!("computer.cua_launch_shell_failed"),
            )
        } else if let Some(code) = code {
            match code {
                "invalid_action" | "invalid_request" => (
                    "launch_invalid_request",
                    tr!("computer.cua_launch_invalid_request"),
                ),
                "permission_denied" | "task_authorization_denied" => (
                    "launch_not_authorized",
                    tr!("computer.cua_launch_not_authorized"),
                ),
                "command_failed" => (
                    "launch_command_failed",
                    tr!("computer.cua_launch_command_failed"),
                ),
                "target_unavailable" | "target_not_found" => (
                    "launch_target_unavailable",
                    tr!("computer.cua_launch_target_unavailable"),
                ),
                "backend_unavailable" => (
                    "launch_backend_unavailable",
                    tr!("computer.cua_launch_backend_unavailable"),
                ),
                "completion_unknown" => (
                    "launch_completion_unknown",
                    tr!("computer.cua_launch_completion_unknown"),
                ),
                "interactive_desktop_unavailable" => {
                    ("launch_no_desktop", tr!("computer.cua_launch_no_desktop"))
                }
                "native_tool_route_rejected" => (
                    "launch_native_rejected",
                    tr!("computer.cua_launch_native_rejected"),
                ),
                "internal_failure" => (
                    "launch_internal_failure",
                    tr!("computer.cua_launch_internal_failure"),
                ),
                "input_failed" => (
                    "launch_input_failed",
                    tr!("computer.cua_launch_input_failed"),
                ),
                _ => (
                    "launch_other_failure",
                    tr!("computer.cua_launch_other_failure"),
                ),
            }
        } else if !process_ok {
            (
                "launch_driver_failed",
                tr!("computer.cua_launch_driver_failed"),
            )
        } else {
            ("launch_rejected", tr!("computer.cua_launch_rejected"))
        };
        crate::timing::mark(label);
        bail!(
            "{}",
            tr!("computer.cua_launch_failed_suffix", reason = reason)
        )
    }
    let Some(pid) = receipt["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p != 0)
    else {
        crate::timing::mark("launch_missing_pid");
        bail!("{}", tr!("computer.cua_launch_missing_pid"))
    };
    Ok(pid)
}
async fn verify_launch(out: std::process::Output) -> Result<u32> {
    let pid = launch_receipt(&out)?;
    let check = timeout(
        Duration::from_secs(20),
        command()?
            .args([
                "wait-window",
                "--pid",
                &pid.to_string(),
                "--on-screen",
                "--timeout-ms",
                "16000",
            ])
            .output(),
    )
    .await??;
    let windows: Value = serde_json::from_slice(&check.stdout)?;
    ensure!(
        windows["windows"]
            .as_array()
            .is_some_and(|v| v.iter().any(|w| w["pid"] == pid
                && w["is_on_screen"] == true
                && w["title"].as_str().is_some_and(|n| !n.is_empty()))),
        "{}",
        tr!("computer.cua_launch_unconfirmed")
    );
    Ok(pid)
}

pub struct Lease {
    process: Child,
    stdout: BufReader<ChildStdout>,
    id: String,
    pub target: Target,
    serial: u64,
}

fn unwrap_result(wire: &Value, serial: u64) -> Result<Value> {
    ensure!(
        wire["id"] == serial,
        "{}",
        tr!("computer.cua_receipt_mismatch")
    );
    let result = &wire["result"];
    let mut v = if result["structuredContent"].is_object() {
        result["structuredContent"].clone()
    } else {
        let text = result["content"]
            .as_array()
            .and_then(|a| a.iter().find_map(|i| i["text"].as_str()))
            .context(tr!("computer.cua_receipt_missing"))?;
        serde_json::from_str(text)?
    };
    if result["isError"] == true || v["ok"] == false || v["success"] == false {
        let fallback_reason = tr!("computer.cua_generic_rejected");
        let reason = v["error"]
            .as_str()
            .or_else(|| v["message"].as_str())
            .unwrap_or(&fallback_reason);
        // Observation and physical input fences describe the same focus loss
        // differently. Neither receipt permits an automatic retry.
        if (v["code"] == "fresh_observation_required" && reason.contains("target_not_foreground"))
            || (v["code"] == "target_unavailable" && reason.contains("TargetNotForeground"))
        {
            crate::diag::record(
                "cua.focus_left",
                json!({
                    "code": v["code"],
                    "reason": crate::diag::preview(reason, 180),
                    "details": v["details"],
                }),
            );
            let not_sent =
                v.pointer("/details/input_sent").and_then(Value::as_str) == Some("not_sent");
            crate::timing::mark(if not_sent {
                "focus_left_before_input"
            } else {
                "focus_left_check_effect"
            });
            return Err(FocusLeft {
                input_maybe_sent: !not_sent,
            }
            .into());
        }
        if v["code"] == "interactive_desktop_unavailable"
            || reason.contains("InteractiveDesktopUnavailable")
        {
            crate::timing::mark("desktop_unavailable");
            if v.pointer("/details/input_sent").and_then(Value::as_str) == Some("not_sent") {
                bail!("{}", tr!("computer.cua_desktop_unavailable_not_sent"))
            }
            bail!("{}", tr!("computer.cua_desktop_unavailable_check"))
        }
        if reason.contains("TargetOccluded") {
            crate::diag::record(
                "cua.target_occluded",
                json!({
                    "code": v["code"],
                    "reason": crate::diag::preview(reason, 180),
                    "details": v["details"],
                }),
            );
            crate::timing::mark("target_occluded");
            let details = v.pointer("/details").unwrap_or(&v);
            let hint = match details
                .pointer("/native_input_fence/hit_is_target_or_child")
                .and_then(Value::as_bool)
            {
                Some(false) => tr!("computer.cua_occluded_other_window"),
                Some(true) => tr!("computer.cua_occluded_check_overlay"),
                None => tr!("computer.cua_occluded_unknown"),
            };
            bail!("{}", tr!("computer.cua_occluded_stop", hint = hint))
        }
        if reason.contains("exceeds current process")
            || reason.contains("likely elevated")
            || reason.contains("UIPI")
        {
            bail!("{}", tr!("computer.cua_elevated_window"));
        }
        let cleaned = reason
            .split("; startup cleanup")
            .next()
            .unwrap_or("")
            .chars()
            .take(190)
            .collect::<String>();
        bail!("{}", tr!("computer.cua_generic_error", reason = cleaned));
    }
    if let Some(img) = result["content"].as_array().and_then(|items| {
        items
            .iter()
            .find(|b| b["type"] == "image" && b["mimeType"] == "image/png")
    }) {
        v["frame_png"] = img["data"].clone();
    }
    Ok(v)
}

impl Lease {
    pub async fn start(target: Target, scope: Scope) -> Result<Self> {
        let mut process = command()?
            .args(["task-jsonl", "--via", "local"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = BufReader::new(
            process
                .stdout
                .take()
                .context(tr!("computer.cua_missing_output"))?,
        );
        let mut lease = Self {
            target,
            process,
            stdout,
            id: String::new(),
            serial: 0,
        };
        let pixel = matches!(scope, Scope::Pointer | Scope::Computer);
        let mut methods = vec![
            "get_window_state",
            if pixel {
                "snapshot"
            } else {
                "accessibility_snapshot"
            },
        ];
        if scope == Scope::Document {
            methods = vec!["get_window_state"];
        } else if scope != Scope::Guide {
            methods.push("execute_action")
        }
        if pixel && !cfg!(target_os = "linux") {
            methods.push("change_window_state")
        }
        if scope == Scope::Computer {
            methods.extend([
                "live_observation_start",
                "live_observation_state",
                "live_observation_stop",
            ]);
        }
        let grant=lease.request("start_task",json!({
            "application_label":"DCC Buddy","surface":"window","target_process_id":lease.target.pid,
            "target_window_handle":lease.target.window_id,
            "observation_mode":if pixel{"pixels_only"}else{"semantic"},
            "allowed_methods":methods,"allowed_actions":scope.actions()
        })).await?;
        lease.id = grant["task_id"]
            .as_str()
            .context(tr!("computer.cua_missing_window_auth"))?
            .to_owned();
        if grant["ok"] != true
            || grant["status"] != "started"
            || grant["provider"] != "dcc-cua"
            || grant["runtime_version"] != VERSION
            || !lease.target.matches(&grant["target"])
            || grant["target"]["window_title"] != lease.target.title
            || lease.id.is_empty()
        {
            let _ = lease.stop().await;
            bail!("{}", tr!("computer.cua_runtime_changed"));
        }
        Ok(lease)
    }
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.scoped(method, params, false).await
    }
    pub async fn frame(&mut self) -> Result<Value> {
        self.scoped("snapshot", json!({}), true).await
    }
    pub async fn start_feed(&mut self) -> Result<()> {
        self.call(
            "live_observation_start",
            json!({"request":{"fps":30,"max_dimension":4096}}),
        )
        .await?;
        crate::timing::mark("window_stream_ready");
        Ok(())
    }
    pub async fn input_with_frame(&mut self, observation: &str, action: &Value) -> Result<Value> {
        self.scoped(
            "execute_action",
            json!({
                "observation_id":observation,"action":action,"capture_after":true,
                "post_snapshot_mode":"full","post_snapshot_delay_ms":0
            }),
            true,
        )
        .await
    }
    async fn scoped(&mut self, method: &str, params: Value, pixels: bool) -> Result<Value> {
        let mut args = json!({"task_id":self.id,"method":method,"params":params});
        if !pixels && matches!(method, "snapshot" | "execute_action") {
            // The user sees the window directly. Keep host capture and native
            // guards, and skip transporting PNGs when only metadata is used.
            args["response_projection"] = json!("structured_only");
        }
        let call_fut = self.request("dcc_cua_task_call", args);
        let v = if method == "accessibility_snapshot" {
            timeout(Duration::from_millis(1500), call_fut)
                .await
                .context(tr!("computer.cua_snapshot_timeout"))??
        } else {
            call_fut.await?
        };
        let proof = &v["task_context"];
        ensure!(
            proof["task_id"] == self.id
                && proof["provider"] == "dcc-cua"
                && proof["runtime_version"] == VERSION
                && self.target.matches(&proof["target"]),
            "{}",
            tr!("computer.cua_auth_expired")
        );
        Ok(v)
    }
    async fn request(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.serial += 1;
        let mut msg =
            serde_json::to_vec(&json!({"id":self.serial,"name":name,"arguments":arguments}))?;
        msg.push(b'\n');
        let stdin = self
            .process
            .stdin
            .as_mut()
            .context(tr!("computer.cua_pipe_closed"))?;
        let mut line = Vec::new();
        timeout(Duration::from_secs(20), async {
            stdin.write_all(&msg).await?;
            stdin.flush().await?;
            (&mut self.stdout)
                .take(48 * 1024 * 1024)
                .read_until(b'\n', &mut line)
                .await
        })
        .await
        .context(tr!("computer.cua_timeout"))??;
        ensure!(
            line.last() == Some(&b'\n'),
            "{}",
            tr!("computer.cua_incomplete_receipt")
        );
        unwrap_result(&serde_json::from_slice(&line)?, self.serial)
    }
    pub async fn stop(&mut self) -> Result<()> {
        if self.id.is_empty() {
            return Ok(());
        }
        let v = self
            .request("stop_task", json!({"task_id":self.id}))
            .await?;
        self.process.stdin.take();
        let _ = timeout(Duration::from_secs(2), self.process.wait()).await;
        ensure!(
            v["cleanup"]["success"] == true
                && v["cleanup"]["active"] == false
                && v["cleanup"]["cleanup_pending"] == false,
            "{}",
            tr!("computer.cua_release_unconfirmed")
        );
        self.id.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_fences_are_distinct_from_an_obstruction_or_a_missing_target() {
        for (code, reason, focus) in [
            (
                "fresh_observation_required",
                "fresh-observation-required: target_not_foreground",
                true,
            ),
            (
                "target_unavailable",
                "TargetUnavailable: guarded physical input failed: TargetNotForeground",
                true,
            ),
            (
                "target_unavailable",
                "guarded physical input failed: TargetOccluded",
                false,
            ),
            ("target_unavailable", "window disappeared", false),
            ("backend_unavailable", "TargetNotForeground", false),
        ] {
            let wire = json!({"id":3,"result":{"isError":true,"structuredContent":{"code":code,"message":reason,"details":{"input_sent":"unknown"}}}});
            assert_eq!(
                unwrap_result(&wire, 3).unwrap_err().is::<FocusLeft>(),
                focus
            );
        }
    }
    #[test]
    fn cli_launch_failures_use_the_public_error_code_and_never_echo_the_path() {
        let error = launch_pid(
            &json!({"success":false,"error":{"code":"input_failed","message":"private_path"}}),
            false,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            tr!(
                "computer.cua_launch_failed_suffix",
                reason = tr!("computer.cua_launch_input_failed")
            )
        );
        assert!(!error.contains("private_path"));
    }
    #[test]
    fn a_failed_or_incomplete_launch_cannot_bind_a_process() {
        let good = json!({"structuredContent":{"pid":87}});
        assert_eq!(launch_pid(&good, true).unwrap(), 87);
        assert!(launch_pid(&good, false).is_err());
        let expected_suffix = tr!("computer.cua_launch_failed_suffix", reason = "")
            .trim_start_matches(['，', ',', ';', ' '])
            .to_owned();
        for reply in [
            json!({"success":false,"error":{"code":"command_failed","message":"sensitive_path"},"structuredContent":{"pid":87}}),
            json!({"structuredContent":{"pid":87,"success":false}}),
            json!({"structuredContent":{"pid":0}}),
            json!({"structuredContent":{"pid":4294967296_u64}}),
            json!({"structuredContent":{"pid":87},"isError":true,"content":[{"text":"Failed to launch sensitive_path"}]}),
            json!({"pid":87}),
        ] {
            let error = launch_pid(&reply, true).unwrap_err().to_string();
            assert!(!error.contains("sensitive_path"));
            assert!(
                error.contains(&expected_suffix) || error == tr!("computer.cua_launch_missing_pid"),
                "unexpected error: {error}"
            );
        }
    }
    #[test]
    fn a_missing_desktop_is_not_a_missing_target_or_a_retry_instruction() {
        let mut wire = json!({"id":1,"result":{"isError":true,"structuredContent":{
            "code":"interactive_desktop_unavailable","details":{"input_sent":"not_sent"}
        }}});
        assert_eq!(
            unwrap_result(&wire, 1).unwrap_err().to_string(),
            tr!("computer.cua_desktop_unavailable_not_sent")
        );
        wire["result"]["structuredContent"]["details"] = Value::Null;
        assert_eq!(
            unwrap_result(&wire, 1).unwrap_err().to_string(),
            tr!("computer.cua_desktop_unavailable_check")
        );
    }
    #[test]
    fn no_cross_target_or_stale_wire() {
        let t = Target {
            pid: 1,
            owner_window_id: None,
            bounds: None,
            window_id: 10,
            title: "".into(),
            app_name: "".into(),
            class_name: "".into(),
            is_foreground: false,
            minimized: false,
        };
        assert!(!t.matches(&json!({"process_id":2,"window_handle":10})));
        assert!(!t.matches(&json!({"process_id":1,"window_handle":11})));
        let r = json!({"id":4,"result":{"content":[{"type":"text","text":"{\"ok\":true}"}]}});
        assert!(unwrap_result(&r, 4).is_ok());
        assert!(unwrap_result(&r, 3).is_err());
        assert_eq!(Scope::Guide.actions(), json!([]));
    }
}
