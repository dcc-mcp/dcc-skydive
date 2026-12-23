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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowBounds {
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
            Self::Pointer | Self::Computer if cfg!(target_os = "macos") => (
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
    #[cfg(windows)]
    let dir = std::env::current_exe()?.with_file_name("cua");
    #[cfg(target_os = "macos")]
    let dir = std::env::current_exe()?.with_file_name("../Helpers");
    for (name, sha) in BINARIES {
        ensure!(sha.len() == 64, "缺少 {name} 的构建摘要，请使用完整发行包");
        verify_file(&dir.join(name), sha).with_context(|| format!("请检查发行包中的 {name}"))?;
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
        "文件校验失败，请重新安装"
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
    ensure!(pid != 0, "无效的启动进程");
    discover(None, Some(pid)).await
}
async fn discover(exact: Option<Binding>, pid: Option<u32>) -> Result<Vec<Target>> {
    let mut list = command()?;
    list.args(["list", "--on-screen"]);
    if let Some(pid) = pid {
        ensure!(pid > 0, "无效的目标进程");
        list.args(["--pid", &pid.to_string()]);
    }
    if let Some((_, window)) = exact {
        ensure!(window > 0, "无效的应用绑定");
        list.args(["--window-id", &window.to_string()]);
    }
    let out = timeout(Duration::from_secs(12), list.output()).await??;
    ensure!(out.status.success(), "无法列出窗口，请检查 DCC-CUA");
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
        "授权窗口已关闭或不可见，本次指令不会转到其他窗口"
    );
    Ok(items)
}

pub async fn apps() -> Result<Vec<Value>> {
    let out = timeout(Duration::from_secs(15), command()?.arg("apps").output()).await??;
    ensure!(out.status.success(), "无法读取开始菜单");
    let data: Value = serde_json::from_slice(&out.stdout)?;
    Ok(data["apps"].as_array().context("应用目录不可用")?.clone())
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
        "未能切换到目标，请在前台确认"
    );
    Ok(())
}

pub async fn launch(item: &Value) -> Result<()> {
    #[cfg(windows)]
    let (option, argument) = windows_launch(item)?;
    #[cfg(target_os = "macos")]
    let (option, argument) = (
        "--bundle-id",
        item["bundle_id"]
            .as_str()
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .context("应用没有有效的包标识")?,
    );
    let out = timeout(
        Duration::from_secs(18),
        command()?.args(["launch", option, argument]).output(),
    )
    .await??;
    verify_launch(out).await.map(|_| ())
}
pub async fn launch_for_task(item: &Value) -> Result<u32> {
    #[cfg(windows)]
    let (option, argument) = windows_launch(item)?;
    #[cfg(target_os = "macos")]
    let (option, argument) = (
        "--bundle-id",
        item["bundle_id"]
            .as_str()
            .filter(|v| !v.starts_with('-') && !v.is_empty())
            .context("缺少应用标识")?,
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
pub async fn launch_exchange(label: &str) -> Result<u32> {
    crate::decision::allowed_application(label)?;
    let apps = apps().await?;
    let mut matching = apps
        .iter()
        .filter(|item| item["kind"] == "desktop" && item["name"] == label);
    let item = matching.next().context("未找到已授权的桌面程序")?;
    ensure!(matching.next().is_none(), "目录中有同名程序，未启动");
    let path = std::path::Path::new(item["launch_path"].as_str().context("目录缺少安装路径")?);
    ensure!(
        cfg!(windows)
            && path.is_absolute()
            && path.is_file()
            && path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("exe")),
        "需要已安装的 Windows 桌面应用"
    );
    let name = path
        .file_stem()
        .and_then(|v| v.to_str())
        .context("程序名无效")?;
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
                "无法核实应用主程序"
            );
            direct
        }
        _ => path.to_owned(),
    };
    let program = path
        .file_stem()
        .and_then(|v| v.to_str())
        .context("无效程序名")?;
    crate::decision::allowed_application(program)?;
    ensure!(
        label
            .split_whitespace()
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(program)),
        "需要与目录应用名称相符的程序"
    );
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

#[cfg(windows)]
fn windows_launch(item: &Value) -> Result<(&str, &str)> {
    let path = item["launch_path"].as_str().context("缺少启动项")?;
    let (option, argument) = if let Some(id) = path.strip_prefix("shell:appsFolder\\") {
        ensure!(
            item["kind"] == "uwp" && !id.contains(['\\', '/', ' ']),
            "此启动项不受支持"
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
            "需要已安装的应用"
        );
        ("--path", path)
    };
    Ok((option, argument))
}

fn launch_receipt(out: &std::process::Output) -> Result<u32> {
    let reply: Value = serde_json::from_slice(&out.stdout)?;
    let receipt = &reply["structuredContent"];
    ensure!(
        out.status.success() && receipt["pid"].as_u64().is_some_and(|p| p > 0),
        "未收到可核实的启动回执，请检查应用，勿重复启动"
    );
    Ok(u32::try_from(receipt["pid"].as_u64().unwrap())?)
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
        "已提交启动，尚未确认主窗口，请勿重复启动"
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
    ensure!(wire["id"] == serial, "DCC-CUA 回执序号不匹配");
    let result = &wire["result"];
    let mut v = if result["structuredContent"].is_object() {
        result["structuredContent"].clone()
    } else {
        let text = result["content"]
            .as_array()
            .and_then(|a| a.iter().find_map(|i| i["text"].as_str()))
            .context("DCC-CUA 未返回可验证的回执")?;
        serde_json::from_str(text)?
    };
    if result["isError"] == true || v["ok"] == false || v["success"] == false {
        let reason = v["error"]
            .as_str()
            .or_else(|| v["message"].as_str())
            .unwrap_or("请求未获准");
        if v["code"] == "interactive_desktop_unavailable"
            || reason.contains("InteractiveDesktopUnavailable")
        {
            crate::timing::mark("desktop_unavailable");
            if v.pointer("/details/input_sent").and_then(Value::as_str) == Some("not_sent") {
                bail!("暂时无法核实桌面控制权限，本次输入未发送。请回到原桌面后重新确认。")
            }
            bail!("暂时无法核实桌面控制权限，已暂停。请核对目标窗口的实际结果。")
        }
        if reason.contains("TargetOccluded") {
            crate::timing::mark("target_occluded");
            let details = v.pointer("/details").unwrap_or(&v);
            let mut description = String::new();
            if crate::timing::enabled() {
                for path in [
                    "/capture/reason",
                    "/native_input_fence/hit_is_target_or_child",
                    "/phase",
                    "/input_sent",
                ] {
                    if let Some(value) = details
                        .pointer(path)
                        .filter(|v| v.is_boolean() || v.is_string())
                    {
                        description.push_str(&format!(" {value}"));
                    }
                }
            }
            bail!("窗口被遮挡，无法确认鼠标落点，已停止。请移开遮挡后再试。{description}");
        }
        bail!(
            "DCC-CUA · {}",
            reason
                .split("; startup cleanup")
                .next()
                .unwrap_or("")
                .chars()
                .take(190)
                .collect::<String>()
        );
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
            .arg("task-jsonl")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = BufReader::new(process.stdout.take().context("缺少 DCC-CUA 输出")?);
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
        if pixel {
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
            .context("未获得窗口授权")?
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
            bail!("窗口或运行时已变化，请刷新目标");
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
        let v = self.request("dcc_cua_task_call", args).await?;
        let proof = &v["task_context"];
        ensure!(
            proof["task_id"] == self.id
                && proof["provider"] == "dcc-cua"
                && proof["runtime_version"] == VERSION
                && self.target.matches(&proof["target"]),
            "窗口授权失效"
        );
        Ok(v)
    }
    async fn request(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.serial += 1;
        let mut msg =
            serde_json::to_vec(&json!({"id":self.serial,"name":name,"arguments":arguments}))?;
        msg.push(b'\n');
        let stdin = self.process.stdin.as_mut().context("DCC-CUA 连接已关闭")?;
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
        .context("窗口响应超时，请先核对操作结果")??;
        ensure!(line.last() == Some(&b'\n'), "DCC-CUA 回执不完整");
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
            "未确认窗口授权已释放"
        );
        self.id.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_desktop_is_not_a_missing_target_or_a_retry_instruction() {
        let mut wire = json!({"id":1,"result":{"isError":true,"structuredContent":{
            "code":"interactive_desktop_unavailable","details":{"input_sent":"not_sent"}
        }}});
        assert!(
            unwrap_result(&wire, 1)
                .unwrap_err()
                .to_string()
                .contains("未发送")
        );
        wire["result"]["structuredContent"]["details"] = Value::Null;
        assert!(
            !unwrap_result(&wire, 1)
                .unwrap_err()
                .to_string()
                .contains("未发送")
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
