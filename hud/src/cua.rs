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

pub const VERSION: &str = "1.37.1";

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

#[derive(Debug, Default)]
pub(crate) struct HumanTakeover;
impl std::fmt::Display for HumanTakeover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&tr!("computer.human_takeover"))
    }
}
impl std::error::Error for HumanTakeover {}

#[derive(Debug, Default)]
pub(crate) struct SessionInactive;
impl std::fmt::Display for SessionInactive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Computer Use session is not active")
    }
}
impl std::error::Error for SessionInactive {}

#[derive(Debug, Default)]
pub(crate) struct OverlayVerifyNeeded;
impl std::fmt::Display for OverlayVerifyNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&tr!("computer.cua_overlay_verify"))
    }
}
impl std::error::Error for OverlayVerifyNeeded {}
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
    #[cfg(windows)]
    if use_native_sdk() {
        // In-process `dcc-cua-sdk` handles capture, input, app catalog, launch,
        // and window readiness directly without requiring `dcc-cua.exe` or
        // `dcc-cua-uia.exe`. Verify the sibling `dcc_cua_sdk.dll` only if pinned
        // and present on disk.
        let exe = std::env::current_exe()?;
        let sdk_sha = digest(option_env!("DCC_BUDDY_CUA_SDK_SHA256"));
        for cand in [
            exe.with_file_name("dcc_cua_sdk.dll"),
            exe.with_file_name("cua").join("dcc_cua_sdk.dll"),
        ] {
            if cand.is_file() {
                if sdk_sha.len() == 64 {
                    verify_file(&cand, sdk_sha)?;
                }
                return Ok(cand);
            }
        }
        return Ok(exe);
    }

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
#[cfg(windows)]
pub fn use_native_sdk() -> bool {
    !std::env::var("DCC_BUDDY_FORCE_CUA_SIDECAR")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

async fn discover(exact: Option<Binding>, pid: Option<u32>) -> Result<Vec<Target>> {
    #[cfg(windows)]
    if use_native_sdk() {
        let raw = tokio::task::spawn_blocking(move || {
            dcc_cua_sdk::native::list_visible_windows(pid, exact.map(|v| v.1))
        })
        .await?;
        let raw_count = raw.len();
        let raw_sample: Vec<Value> = raw
            .iter()
            .take(4)
            .map(|w| {
                json!({
                    "pid": w.pid,
                    "hwnd": w.window_id,
                    "title": w.title,
                    "class": w.class_name,
                    "minimized": w.minimized,
                    "visible": w.visible,
                })
            })
            .collect();
        let mut items: Vec<Target> = raw
            .into_iter()
            .map(|w| Target {
                pid: w.pid,
                window_id: w.window_id,
                title: w.title,
                app_name: w.app_name,
                class_name: w.class_name,
                owner_window_id: w.owner_window_id,
                bounds: (w.bounds[2] > 0 && w.bounds[3] > 0).then_some(WindowBounds {
                    x: Some(w.bounds[0]),
                    y: Some(w.bounds[1]),
                    width: w.bounds[2] as u32,
                    height: w.bounds[3] as u32,
                }),
                is_foreground: w.is_foreground,
                minimized: w.minimized,
            })
            .collect();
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
        if exact.is_some() && items.len() != 1 {
            crate::diag::record(
                "cua.discover_miss",
                json!({
                    "exact": exact,
                    "pid": pid,
                    "self_pid": std::process::id(),
                    "raw_count": raw_count,
                    "retained_count": items.len(),
                    "raw": raw_sample,
                }),
            );
        }
        ensure!(
            exact.is_none() || items.len() == 1,
            "{}",
            tr!("computer.cua_window_closed")
        );
        return Ok(items);
    }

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

type AppCatalogCache = tokio::sync::Mutex<Option<(std::time::Instant, Vec<Value>)>>;
static APP_CATALOG_CACHE: std::sync::OnceLock<AppCatalogCache> = std::sync::OnceLock::new();
const APP_CATALOG_TTL: Duration = Duration::from_secs(300);

fn app_catalog_cache() -> &'static AppCatalogCache {
    APP_CATALOG_CACHE.get_or_init(|| tokio::sync::Mutex::new(None))
}

async fn fetch_apps_uncached(use_warm_cache: bool) -> Result<Vec<Value>> {
    #[cfg(windows)]
    if use_native_sdk() {
        let catalog = tokio::task::spawn_blocking(move || {
            dcc_cua_sdk::native::list_installed_apps(use_warm_cache)
        })
        .await?;
        let list = catalog
            .apps
            .into_iter()
            .map(|a| {
                let aumid = a
                    .aumid
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let is_uwp = aumid.is_some()
                    || a.launch_path
                        .trim()
                        .to_ascii_lowercase()
                        .starts_with("shell:appsfolder\\");
                let mut launch_path = if is_uwp && a.launch_path.trim().is_empty() {
                    aumid
                        .as_deref()
                        .map(|id| format!("shell:appsfolder\\{id}"))
                        .unwrap_or_default()
                } else {
                    a.launch_path
                };
                let mut process_name = a.process_name;
                if !is_uwp
                    && launch_path.trim().to_ascii_lowercase().ends_with(".lnk")
                    && let Some(resolved_exe) =
                        resolve_windows_lnk_target(std::path::Path::new(launch_path.trim()))
                {
                    if process_name.is_none()
                        && let Some(stem) = windows_exe_stem(&resolved_exe)
                    {
                        let base = strip_launcher_suffix(stem);
                        process_name = Some(format!("{base}.exe"));
                    }
                    launch_path = resolved_exe;
                }
                json!({
                    "name": a.name,
                    "launch_path": launch_path,
                    "aumid": aumid,
                    "process_name": process_name,
                    "source": a.source,
                    "kind": if is_uwp { "uwp" } else { "desktop" },
                })
            })
            .collect();
        return Ok(list);
    }

    let _ = use_warm_cache;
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

pub async fn apps() -> Result<Vec<Value>> {
    let mut cache = app_catalog_cache().lock().await;
    if let Some((at, list)) = cache.as_ref()
        && at.elapsed() < APP_CATALOG_TTL
    {
        return Ok(list.clone());
    }
    let list = fetch_apps_uncached(true).await?;
    *cache = Some((std::time::Instant::now(), list.clone()));
    Ok(list)
}

pub async fn apps_fresh() -> Result<Vec<Value>> {
    let mut cache = app_catalog_cache().lock().await;
    let list = fetch_apps_uncached(false).await?;
    *cache = Some((std::time::Instant::now(), list.clone()));
    Ok(list)
}

pub fn warm_apps_in_background() {
    tokio::spawn(async {
        let _ = apps().await;
    });
}

/// Non-blocking snapshot of up to `limit` user-facing installed desktop app
/// names from the warm OS catalog cache (`0 ms`, never blocks on disk scan).
/// Injected dynamically into the semantic router so the model resolves any
/// installed app on the user's machine (including spoken ASR homophones)
/// without hardcoded per-app prompt rules.
pub fn cached_installed_app_names(limit: usize) -> Vec<String> {
    let Ok(guard) = app_catalog_cache().try_lock() else {
        return Vec::new();
    };
    let Some((_, list)) = guard.as_ref() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(limit.min(list.len()));
    let mut seen = std::collections::HashSet::new();
    for entry in list {
        let Some(name) = entry["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let lower = name.to_lowercase();
        if lower.starts_with("卸载") // i18n-allow
            || lower.contains("uninstall")
            || lower.contains("bugreporter")
            || lower.contains("输入法") // i18n-allow
            || crate::decision::allowed_application(name).is_err()
        {
            continue;
        }
        if seen.insert(lower) {
            out.push(name.to_owned());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Dynamically look up executable stems for `query` from the warm OS catalog
/// cache (Start Menu `.lnk` targets + Registry `App Paths`), so any installed
/// application hidden in the Windows System Tray can be woken by its localized
/// display name without hardcoded per-app alias tables.
pub fn cached_catalog_exe_stems(query: &str) -> Vec<String> {
    let q_norm = crate::intent::normalize(query);
    let q_proc = crate::decision::process(query);
    if q_norm.is_empty() && q_proc.is_empty() {
        return Vec::new();
    }
    let Ok(guard) = app_catalog_cache().try_lock() else {
        return Vec::new();
    };
    let Some((_, list)) = guard.as_ref() else {
        return Vec::new();
    };
    let mut stems = Vec::new();
    for entry in list {
        let name = entry["name"].as_str().unwrap_or_default();
        let name_norm = crate::intent::normalize(name);
        let name_proc = crate::decision::process(name);
        let proc_field = entry["process_name"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches(".exe")
            .to_ascii_lowercase();
        let path_stem = entry["launch_path"]
            .as_str()
            .and_then(extract_windows_exe)
            .as_deref()
            .and_then(windows_exe_stem)
            .map(strip_launcher_suffix)
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let matches_entry = (!q_norm.is_empty() && name_norm == q_norm)
            || (!q_proc.is_empty()
                && (name_proc == q_proc || proc_field == q_proc || path_stem == q_proc));
        if matches_entry {
            for cand in [proc_field, path_stem] {
                if !cand.is_empty() && !stems.contains(&cand) {
                    stems.push(cand);
                }
            }
        }
    }
    stems
}

#[cfg(windows)]
fn surface_hwnd_win32(hwnd_u64: u64) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, SW_RESTORE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowWindow,
    };
    let hwnd = hwnd_u64 as usize as HWND;
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
        BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
    crate::platform::foreground_hwnd() == Some(hwnd_u64)
}

pub async fn activate(target: &Target) -> Result<()> {
    #[cfg(windows)]
    if use_native_sdk() {
        let (pid, hwnd) = (target.pid, target.window_id);
        let fg = tokio::task::spawn_blocking(move || {
            let ok = dcc_cua_sdk::native::activate_window_by_id(pid, hwnd)?;
            if ok || crate::platform::foreground_hwnd() == Some(hwnd) {
                return Ok::<bool, anyhow::Error>(true);
            }
            Ok(surface_hwnd_win32(hwnd))
        })
        .await??;
        if fg || crate::platform::foreground_hwnd() == Some(hwnd) {
            return Ok(());
        }
        bail!("{}", tr!("computer.cua_activate_failed"));
    }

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
        out.status.success(),
        "{}",
        tr!("computer.cua_activate_failed")
    );
    #[cfg(windows)]
    {
        let deadline = std::time::Instant::now() + Duration::from_millis(150);
        loop {
            if crate::platform::foreground_hwnd() == Some(target.window_id) {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
    ensure!(
        windows()
            .await?
            .iter()
            .any(|w| w.pid == target.pid && w.window_id == target.window_id && w.is_foreground),
        "{}",
        tr!("computer.cua_activate_failed")
    );
    Ok(())
}

/// Extract a clean Windows `.exe` path from Start Menu shortcut command lines
/// (quoted paths and/or trailing arguments).
pub(crate) fn extract_windows_exe(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let exe = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        &rest[..end]
    } else if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe") {
        trimmed
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let mut search_from = 0;
        let mut found = None;
        while let Some(rel) = lower[search_from..].find(".exe") {
            let end = search_from + rel + 4;
            if end == trimmed.len()
                || trimmed[end..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
            {
                found = Some(&trimmed[..end]);
                break;
            }
            search_from = end;
        }
        found?
    };
    let exe = exe.trim();
    (exe.len() >= 4 && exe[exe.len() - 4..].eq_ignore_ascii_case(".exe")).then(|| exe.to_owned())
}

/// Extract the filename stem from a Windows `.exe` path, handling both `\` and
/// `/` separators regardless of the host OS.
pub(crate) fn windows_exe_stem(exe: &str) -> Option<&str> {
    let trimmed = exe.trim();
    let file_name = trimmed
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())?;
    let (prefix, ext) = file_name.rsplit_once('.')?;
    (ext.eq_ignore_ascii_case("exe") && !prefix.is_empty()).then_some(prefix)
}

/// Strip a trailing `-launcher` suffix (case-insensitive) when a non-empty
/// base name remains.
pub(crate) fn strip_launcher_suffix(stem: &str) -> &str {
    const SUFFIX: &str = "-launcher";
    let cut = stem.len().saturating_sub(SUFFIX.len());
    if stem.len() > SUFFIX.len()
        && stem.is_char_boundary(cut)
        && stem[cut..].eq_ignore_ascii_case(SUFFIX)
    {
        &stem[..cut]
    } else {
        stem
    }
}

#[cfg(any(windows, test))]
fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

#[cfg(any(windows, test))]
fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

#[cfg(any(windows, test))]
fn read_utf16_nul(bytes: &[u8], start: usize, limit: usize) -> Option<String> {
    let slice = bytes.get(start..limit)?;
    let mut units = Vec::new();
    for pair in slice.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(*pair);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}

#[cfg(any(windows, test))]
fn read_ansi_nul(bytes: &[u8], start: usize, limit: usize) -> Option<String> {
    let slice = bytes.get(start..limit)?;
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    (end > 0).then(|| String::from_utf8_lossy(&slice[..end]).into_owned())
}

#[cfg(any(windows, test))]
fn expand_windows_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find('%') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('%') else {
            out.push('%');
            out.push_str(after);
            return out;
        };
        let key = &after[..close];
        if !key.is_empty()
            && let Some(val) = std::env::vars_os()
                .find(|(k, _)| k.to_str().is_some_and(|ks| ks.eq_ignore_ascii_case(key)))
                .and_then(|(_, v)| v.into_string().ok())
        {
            out.push_str(&val);
        } else {
            out.push('%');
            out.push_str(key);
            out.push('%');
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Parse candidate target paths from a Windows Shell Link (`.lnk`, MS-SHLLINK)
/// binary payload without spawning COM or PowerShell subprocesses.
#[cfg(any(windows, test))]
fn parse_windows_lnk_candidates(bytes: &[u8], lnk_dir: Option<&std::path::Path>) -> Vec<String> {
    const LNK_HEADER_SIZE: u32 = 0x4C;
    const HAS_TARGET_ID_LIST: u32 = 0x01;
    const HAS_LINK_INFO: u32 = 0x02;
    const HAS_NAME: u32 = 0x04;
    const HAS_RELATIVE_PATH: u32 = 0x08;
    const HAS_WORKING_DIR: u32 = 0x10;
    const HAS_ARGUMENTS: u32 = 0x20;
    const HAS_ICON_LOCATION: u32 = 0x40;
    const IS_UNICODE: u32 = 0x80;
    const ENV_VAR_BLOCK_SIG: u32 = 0xA000_0001;

    if bytes.len() < 76 || read_u32_le(bytes, 0) != Some(LNK_HEADER_SIZE) {
        return Vec::new();
    }
    let Some(flags) = read_u32_le(bytes, 20) else {
        return Vec::new();
    };
    let is_unicode = (flags & IS_UNICODE) != 0;
    let mut pos = 76usize;
    let mut out = Vec::new();
    let mut push_candidate = |cand: String| {
        let trimmed = cand.trim();
        if !trimmed.is_empty()
            && !out
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_owned());
        }
    };

    if (flags & HAS_TARGET_ID_LIST) != 0 {
        let Some(id_size) = read_u16_le(bytes, pos) else {
            return out;
        };
        let Some(next) = pos
            .checked_add(2)
            .and_then(|p| p.checked_add(usize::from(id_size)))
        else {
            return out;
        };
        if next > bytes.len() {
            return out;
        }
        pos = next;
    }

    if (flags & HAS_LINK_INFO) != 0 {
        let li_start = pos;
        let Some(li_size) = read_u32_le(bytes, pos).map(|n| n as usize) else {
            return out;
        };
        let Some(li_end) = li_start.checked_add(li_size) else {
            return out;
        };
        if li_size >= 28 && li_end <= bytes.len() {
            let li_hdr_size = read_u32_le(bytes, pos + 4).unwrap_or(0);
            let li_flags = read_u32_le(bytes, pos + 8).unwrap_or(0);
            if (li_flags & 0x01) != 0 {
                if li_hdr_size >= 0x24
                    && li_size >= 36
                    && let Some(u_base_off) = read_u32_le(bytes, pos + 28).map(|n| n as usize)
                    && u_base_off > 0
                    && let Some(base_pos) = li_start.checked_add(u_base_off)
                    && let Some(mut path) = read_utf16_nul(bytes, base_pos, li_end)
                {
                    if let Some(u_suf_off) = read_u32_le(bytes, pos + 32).map(|n| n as usize)
                        && u_suf_off > 0
                        && let Some(suf_pos) = li_start.checked_add(u_suf_off)
                        && let Some(suf) = read_utf16_nul(bytes, suf_pos, li_end)
                    {
                        path.push_str(&suf);
                    }
                    push_candidate(path);
                }
                if let Some(base_off) = read_u32_le(bytes, pos + 16).map(|n| n as usize)
                    && base_off > 0
                    && let Some(base_pos) = li_start.checked_add(base_off)
                    && let Some(mut path) = read_ansi_nul(bytes, base_pos, li_end)
                {
                    if let Some(suf_off) = read_u32_le(bytes, pos + 24).map(|n| n as usize)
                        && suf_off > 0
                        && let Some(suf_pos) = li_start.checked_add(suf_off)
                        && let Some(suf) = read_ansi_nul(bytes, suf_pos, li_end)
                    {
                        path.push_str(&suf);
                    }
                    push_candidate(path);
                }
            }
            pos = li_end;
        } else {
            return out;
        }
    }

    let mut rel_path: Option<String> = None;
    for bit in [
        HAS_NAME,
        HAS_RELATIVE_PATH,
        HAS_WORKING_DIR,
        HAS_ARGUMENTS,
        HAS_ICON_LOCATION,
    ] {
        if (flags & bit) == 0 {
            continue;
        }
        let Some(count) = read_u16_le(bytes, pos).map(usize::from) else {
            break;
        };
        let char_bytes = if is_unicode { 2 } else { 1 };
        let Some(str_start) = pos.checked_add(2) else {
            break;
        };
        let Some(str_end) = count
            .checked_mul(char_bytes)
            .and_then(|n| str_start.checked_add(n))
        else {
            break;
        };
        let Some(raw_slice) = bytes.get(str_start..str_end) else {
            break;
        };
        if bit == HAS_RELATIVE_PATH {
            let decoded = if is_unicode {
                let units: Vec<u16> = raw_slice
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| u16::from_le_bytes(*p))
                    .collect();
                String::from_utf16_lossy(&units)
            } else {
                String::from_utf8_lossy(raw_slice).into_owned()
            };
            if !decoded.trim().is_empty() {
                rel_path = Some(decoded.trim().to_owned());
            }
        }
        pos = str_end;
    }

    while let Some(blk_size) = read_u32_le(bytes, pos).map(|n| n as usize) {
        if blk_size < 4 {
            break;
        }
        let Some(blk_end) = pos.checked_add(blk_size) else {
            break;
        };
        if blk_end > bytes.len() {
            break;
        }
        if blk_size >= 788 && read_u32_le(bytes, pos + 4) == Some(ENV_VAR_BLOCK_SIG) {
            if let Some(u_target) = read_utf16_nul(bytes, pos + 268, blk_end) {
                push_candidate(expand_windows_env_vars(&u_target));
            }
            if let Some(a_target) = read_ansi_nul(bytes, pos + 8, pos + 268) {
                push_candidate(expand_windows_env_vars(&a_target));
            }
        }
        pos = blk_end;
    }

    if let Some(rel) = rel_path
        && let Some(dir) = lnk_dir
    {
        push_candidate(dir.join(rel).to_string_lossy().into_owned());
    }

    out
}

#[cfg(windows)]
fn resolve_windows_lnk_target(lnk_path: &std::path::Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(lnk_path).ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return None;
    }
    let bytes = std::fs::read(lnk_path).ok()?;
    for candidate in parse_windows_lnk_candidates(&bytes, lnk_path.parent()) {
        let Some(exe) = extract_windows_exe(&candidate) else {
            continue;
        };
        let path = std::path::Path::new(&exe);
        if path.is_absolute() && path.is_file() {
            return Some(exe);
        }
    }
    None
}

#[cfg(windows)]
fn is_verified_start_menu_lnk(raw: &str) -> Option<String> {
    let path = std::path::Path::new(raw.trim());
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
    {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    let in_start_menu = [
        ("ProgramData", r"Microsoft\Windows\Start Menu"),
        ("APPDATA", r"Microsoft\Windows\Start Menu"),
    ]
    .iter()
    .filter_map(|(var, suffix)| {
        let base = std::env::var_os(var)?;
        std::fs::canonicalize(PathBuf::from(base).join(suffix)).ok()
    })
    .any(|root| canonical.starts_with(&root));
    in_start_menu.then(|| raw.trim().to_owned())
}

#[cfg(windows)]
fn resolve_direct_windows_exe(exe: &str) -> String {
    if let Some(stem) = windows_exe_stem(exe) {
        let base = strip_launcher_suffix(stem);
        if base.len() < stem.len() {
            let sibling = std::path::Path::new(exe).with_file_name(format!("{base}.exe"));
            if std::fs::symlink_metadata(&sibling).is_ok_and(|m| m.is_file())
                && let Some(s) = sibling.to_str()
            {
                return s.to_owned();
            }
        }
    }
    exe.to_owned()
}

pub(crate) fn expected_launch_proc(item: &Value) -> Option<String> {
    #[cfg(windows)]
    if let Some(raw) = item["launch_path"].as_str()
        && let Some(exe) = extract_windows_exe(raw)
        && let Some(stem) = windows_exe_stem(&exe)
    {
        return Some(crate::decision::process(strip_launcher_suffix(stem)));
    }
    item["name"].as_str().map(crate::decision::process)
}

#[cfg(windows)]
fn wait_for_launched_window(
    launched_pid: Option<u32>,
    expected_proc: Option<&str>,
    before_hwnds: &std::collections::HashSet<u64>,
    timeout_ms: u64,
) -> Option<dcc_cua_sdk::native::NativeWindowInfo> {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let windows = dcc_cua_sdk::native::list_visible_windows(None, None);
        if let Some(pid) = launched_pid
            && let Some(w) = windows.iter().find(|w| w.pid == pid)
        {
            return Some(w.clone());
        }
        if let Some(expected) = expected_proc
            && let Some(w) = windows.iter().find(|w| {
                !before_hwnds.contains(&w.window_id)
                    && crate::decision::process(&w.app_name) == expected
            })
        {
            return Some(w.clone());
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub async fn launch(item: &Value) -> Result<()> {
    #[cfg(windows)]
    if use_native_sdk() {
        let expected = expected_launch_proc(item);
        if let Some(ref proc_name) = expected
            && wake_tray_window(std::slice::from_ref(proc_name))
                .await
                .is_some()
        {
            return Ok(());
        }
        let (option, argument) = windows_launch(item)?;
        let req = dcc_cua_sdk::native::LaunchAppRequest {
            path: (option == "--path").then(|| argument.clone()),
            aumid: (option == "--aumid").then_some(argument),
            ..Default::default()
        };
        tokio::task::spawn_blocking(move || {
            let before_hwnds: std::collections::HashSet<u64> =
                dcc_cua_sdk::native::list_visible_windows(None, None)
                    .into_iter()
                    .map(|w| w.window_id)
                    .collect();
            let launched =
                dcc_cua_sdk::native::launch_app(&req).map_err(|e| anyhow::anyhow!("{e}"))?;
            let _ =
                wait_for_launched_window(launched.pid, expected.as_deref(), &before_hwnds, 12_000);
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        return Ok(());
    }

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
    let expected = expected_launch_proc(item);
    let out = timeout(
        Duration::from_secs(18),
        command()?.args(["launch", option]).arg(argument).output(),
    )
    .await??;
    verify_launch(out, expected.as_deref()).await.map(|_| ())
}
pub async fn launch_for_task(item: &Value) -> Result<u32> {
    #[cfg(windows)]
    if use_native_sdk() {
        let (option, argument) = windows_launch(item)?;
        let expected = expected_launch_proc(item);
        let req = dcc_cua_sdk::native::LaunchAppRequest {
            path: (option == "--path").then(|| argument.clone()),
            aumid: (option == "--aumid").then_some(argument),
            ..Default::default()
        };
        let pid = tokio::task::spawn_blocking(move || {
            let before_hwnds: std::collections::HashSet<u64> =
                dcc_cua_sdk::native::list_visible_windows(None, None)
                    .into_iter()
                    .map(|w| w.window_id)
                    .collect();
            let launched =
                dcc_cua_sdk::native::launch_app(&req).map_err(|e| anyhow::anyhow!("{e}"))?;
            if let Some(pid) = launched.pid {
                return Ok::<u32, anyhow::Error>(pid);
            }
            let win = wait_for_launched_window(None, expected.as_deref(), &before_hwnds, 18_000)
                .context(tr!("computer.cua_launch_missing_id"))?;
            Ok(win.pid)
        })
        .await??;
        return Ok(pid);
    }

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
        command()?.args(["launch", option]).arg(argument).output(),
    )
    .await??;
    launch_receipt(&output)
}

/// Tier-2 Skydive-style cross-platform desktop launcher fallback.
/// Used when an explicitly allowed application is absent from the static OS
/// catalog (e.g. portable `.exe`, Microsoft Store app without `.lnk`, or a
/// custom studio tool):
/// - Windows: `Win` -> single-line Unicode query -> `Enter` via `dcc_cua_sdk`
///   (Explorer automatically owns the spawned process tree).
/// - macOS: LaunchServices `open -a <app>` (covers `/Applications`,
///   `~/Applications`, and Spotlight-indexed bundles).
/// - Linux: desktop launcher lookup via `gtk-launch` / desktop session.
pub async fn launch_via_desktop_launcher(app_name: &str) -> Result<u32> {
    let trimmed = app_name.trim();
    crate::decision::allowed_application(trimmed)?;
    #[cfg(windows)]
    {
        if use_native_sdk() {
            let query = trimmed.to_owned();
            let launched = tokio::task::spawn_blocking(move || {
                dcc_cua_sdk::native::launch_via_start_menu(&query, 14_000)
            })
            .await?
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            let pid = launched
                .pid
                .context(tr!("computer.cua_launch_missing_id"))?;
            crate::diag::record(
                "app.launch_tier",
                json!({
                    "tier": "desktop_launcher_fallback",
                    "os": "windows",
                    "app": trimmed,
                    "pid": pid,
                    "target": launched.target,
                }),
            );
            return Ok(pid);
        }
        bail!("{}", tr!("computer.cua_installed_required"));
    }

    #[cfg(target_os = "macos")]
    {
        let before: std::collections::HashSet<u64> = windows()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.window_id)
            .collect();
        let status = timeout(
            Duration::from_secs(12),
            tokio::process::Command::new("open")
                .args(["-a", trimmed])
                .status(),
        )
        .await??;
        ensure!(
            status.success(),
            "{}",
            tr!("computer.cua_installed_required")
        );
        let wanted = crate::decision::process(trimmed);
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        while std::time::Instant::now() < deadline {
            if let Ok(list) = windows().await
                && let Some(win) = list.into_iter().find(|w| {
                    !before.contains(&w.window_id)
                        && (crate::decision::process(&w.app_name) == wanted
                            || w.title.to_lowercase().contains(&trimmed.to_lowercase()))
                })
            {
                crate::diag::record(
                    "app.launch_tier",
                    json!({
                        "tier": "desktop_launcher_fallback",
                        "os": "macos",
                        "app": trimmed,
                        "pid": win.pid,
                    }),
                );
                return Ok(win.pid);
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        bail!("{}", tr!("computer.cua_launch_missing_id"));
    }

    #[cfg(target_os = "linux")]
    {
        let before: std::collections::HashSet<u64> = windows()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.window_id)
            .collect();
        let desktop_id = format!("{}.desktop", trimmed.to_ascii_lowercase());
        let status = timeout(
            Duration::from_secs(12),
            tokio::process::Command::new("gtk-launch")
                .arg(&desktop_id)
                .status(),
        )
        .await??;
        ensure!(
            status.success(),
            "{}",
            tr!("computer.cua_installed_required")
        );
        let wanted = crate::decision::process(trimmed);
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        while std::time::Instant::now() < deadline {
            if let Ok(list) = windows().await
                && let Some(win) = list.into_iter().find(|w| {
                    !before.contains(&w.window_id)
                        && (crate::decision::process(&w.app_name) == wanted
                            || w.title.to_lowercase().contains(&trimmed.to_lowercase()))
                })
            {
                crate::diag::record(
                    "app.launch_tier",
                    json!({
                        "tier": "desktop_launcher_fallback",
                        "os": "linux",
                        "app": trimmed,
                        "pid": win.pid,
                    }),
                );
                return Ok(win.pid);
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        bail!("{}", tr!("computer.cua_launch_missing_id"));
    }
}

#[derive(Clone, Debug)]
pub struct CloseAppOutcome {
    pub closed: usize,
    pub remaining: usize,
    pub app_name: String,
}

#[derive(Clone, Debug)]
struct ClosableWindow {
    hwnd: u64,
    pid: u32,
    proc_stem: String,
    title: String,
}

fn expand_close_aliases(query: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    let mut push = |s: &str| {
        let norm = crate::intent::normalize(s);
        if !norm.is_empty() && !aliases.contains(&norm) {
            aliases.push(norm);
        }
    };
    let canonical = crate::decision::process(query);
    push(&canonical);
    push(query);
    let extra: &[&str] = match canonical.as_str() {
        "wechat" => &["wechat", "weixin", "微信"], // i18n-allow
        "chrome" => &["chrome", "googlechrome"],
        "msedge" => &["msedge", "edge"],
        "visualstudiocode" => &["visualstudiocode", "code"],
        "unrealengine" => &["unrealengine", "unrealeditor"],
        "obsstudio" => &["obsstudio", "obs64", "obs32"],
        "powerpoint" => &["powerpoint", "powerpnt"],
        "word" => &["word", "winword"],
        "calculator" => &["calculator", "calculatorapp", "calc"],
        "feishu" => &["feishu", "lark", "飞书"], // i18n-allow
        _ => &[],
    };
    for &a in extra {
        push(a);
    }
    aliases
}

fn is_protected_system_proc(proc_norm: &str) -> bool {
    matches!(
        proc_norm,
        "" | "explorer"
            | "dwm"
            | "csrss"
            | "winlogon"
            | "lsass"
            | "searchhost"
            | "shellexperiencehost"
            | "startmenuexperiencehost"
            | "applicationframehost"
            | "textinputhost"
            | "systemsettings"
            | "lockapp"
            | "sihost"
            | "ctfmon"
            | "conhost"
            | "dccskydive"
    )
}

fn matches_close_window(proc_stem: &str, title: &str, aliases: &[String]) -> bool {
    let proc_norm = crate::intent::normalize(proc_stem);
    if is_protected_system_proc(&proc_norm) {
        return false;
    }
    let proc_key = crate::decision::process(proc_stem);
    let title_norm = crate::intent::normalize(title);
    for alias in aliases {
        let alen = alias.chars().count();
        if alen < 2 {
            continue;
        }
        if proc_key == *alias || proc_norm == *alias {
            return true;
        }
        if proc_norm.starts_with(alias.as_str()) {
            return true;
        }
        if alen >= 4 && proc_norm.contains(alias.as_str()) {
            return true;
        }
        if !title_norm.is_empty()
            && (title_norm == *alias
                || (title_norm.contains(alias.as_str()) && (alen >= 3 || !alias.is_ascii())))
        {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn enumerate_closable_windows_sync(self_pid: u32) -> Vec<ClosableWindow> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, TRUE},
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId,
            IsWindowVisible,
        },
    };
    use windows_sys::core::BOOL;

    struct Ctx {
        self_pid: u32,
        out: Vec<ClosableWindow>,
    }

    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let ctx = &mut *(lparam as *mut Ctx);
            if IsWindowVisible(hwnd) == 0 {
                return TRUE;
            }
            if !GetWindow(hwnd, GW_OWNER).is_null() {
                return TRUE;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 || pid == ctx.self_pid {
                return TRUE;
            }
            let mut title_buf = [0u16; 256];
            let title_len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
            let title = if title_len > 0 {
                OsString::from_wide(&title_buf[..title_len as usize])
                    .to_string_lossy()
                    .trim()
                    .to_owned()
            } else {
                String::new()
            };
            let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if proc_handle.is_null() {
                return TRUE;
            }
            let mut path_buf = [0u16; 520];
            let mut path_len = path_buf.len() as u32;
            let ok =
                QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut path_len);
            let _ = CloseHandle(proc_handle);
            if ok == 0 || path_len == 0 {
                return TRUE;
            }
            let full = OsString::from_wide(&path_buf[..path_len as usize])
                .to_string_lossy()
                .into_owned();
            let proc_stem = std::path::Path::new(&full)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if proc_stem.is_empty() {
                return TRUE;
            }
            ctx.out.push(ClosableWindow {
                hwnd: hwnd as usize as u64,
                pid,
                proc_stem,
                title,
            });
            TRUE
        }
    }

    let mut ctx = Ctx {
        self_pid,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(callback), (&mut ctx as *mut Ctx) as LPARAM);
    }
    ctx.out
}

async fn list_closable_windows(self_pid: u32) -> Result<Vec<ClosableWindow>> {
    #[cfg(windows)]
    {
        Ok(tokio::task::spawn_blocking(move || enumerate_closable_windows_sync(self_pid)).await?)
    }
    #[cfg(not(windows))]
    {
        Ok(windows()
            .await?
            .into_iter()
            .filter(|w| w.pid != self_pid)
            .map(|w| ClosableWindow {
                hwnd: w.window_id,
                pid: w.pid,
                proc_stem: w.app_name,
                title: w.title,
            })
            .collect())
    }
}

/// Enumerate all visible desktop windows plus minimized taskbar app windows so
/// the semantic router (`duplex::classify_turn`) always knows apps like
/// Discord, Slack, and Blender are open even when minimized to taskbar.
pub async fn desktop_windows_for_router() -> Result<Vec<Target>> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut visible = matching_windows(None).await.unwrap_or_default();
    #[cfg(windows)]
    {
        let self_pid = std::process::id();
        if let Ok(extra) = list_closable_windows(self_pid).await {
            for w in extra {
                let proc_norm = crate::intent::normalize(&w.proc_stem);
                if is_protected_system_proc(&proc_norm) {
                    continue;
                }
                if !visible.iter().any(|v| v.window_id == w.hwnd) {
                    visible.push(Target {
                        pid: w.pid,
                        window_id: w.hwnd,
                        title: if w.title.is_empty() {
                            w.proc_stem.clone()
                        } else {
                            w.title
                        },
                        app_name: format!("{}.exe", w.proc_stem),
                        class_name: String::new(),
                        owner_window_id: None,
                        bounds: None,
                        is_foreground: false,
                        minimized: true,
                    });
                }
            }
        }
    }
    Ok(visible)
}

/// Gracefully close all top-level windows (including minimized taskbar windows!)
/// of an explicitly allowed application (via native Win32 `WM_CLOSE` on Windows
/// / `osascript` on macOS) and verify within ~950 ms whether the windows closed
/// or popped an unsaved-changes dialog.
pub async fn close_app_windows(query: &str) -> Result<CloseAppOutcome> {
    crate::decision::allowed_application(query)?;
    let aliases = expand_close_aliases(query);
    let self_pid = std::process::id();
    let initial = list_closable_windows(self_pid).await?;
    let mut targets: Vec<ClosableWindow> = Vec::new();
    for w in initial {
        if w.pid != self_pid
            && matches_close_window(&w.proc_stem, &w.title, &aliases)
            && crate::decision::allowed_application(&w.proc_stem).is_ok()
        {
            targets.push(w);
        }
    }
    if targets.is_empty() {
        return Ok(CloseAppOutcome {
            closed: 0,
            remaining: 0,
            app_name: query.to_owned(),
        });
    }
    let app_name = targets[0].proc_stem.clone();
    let target_hwnds: Vec<u64> = targets.iter().map(|w| w.hwnd).collect();
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        for &hwnd in &target_hwnds {
            unsafe {
                let _ = PostMessageW(hwnd as *mut std::ffi::c_void, WM_CLOSE, 0, 0);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let name = app_name.clone();
        let _ = tokio::process::Command::new("osascript")
            .args(["-e", &format!("tell application \"{name}\" to quit")])
            .output()
            .await;
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(950);
    let mut remaining = target_hwnds.len();
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(current) = list_closable_windows(self_pid).await {
            remaining = target_hwnds
                .iter()
                .filter(|&&hwnd| current.iter().any(|w| w.hwnd == hwnd))
                .count();
            if remaining == 0 {
                break;
            }
        }
    }
    let closed = target_hwnds.len().saturating_sub(remaining);
    crate::diag::record(
        "app.close_fast",
        json!({
            "app": app_name,
            "query": query,
            "closed": closed,
            "remaining": remaining,
        }),
    );
    Ok(CloseAppOutcome {
        closed,
        remaining,
        app_name,
    })
}

/// Launch an explicitly allowed application detached in the background
/// (reusing Tier-1 OS catalog highest-version selection with Tier-2 desktop
/// launcher fallback) without stalling the active CUA turn.
pub async fn launch_app_detached(app_label: &str) -> Result<(String, u32)> {
    crate::decision::allowed_application(app_label)?;
    let candidates = vec![app_label.to_owned()];
    match crate::decision::installed_any(&candidates).await {
        Ok(app) => {
            let label = app["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(app_label)
                .to_owned();
            let pid = launch_for_task(&app).await?;
            crate::diag::record(
                "app.launch_bg",
                json!({"tier": "os_catalog", "app": label, "pid": pid}),
            );
            Ok((label, pid))
        }
        Err(_) => {
            let pid = launch_via_desktop_launcher(app_label).await?;
            crate::diag::record(
                "app.launch_bg",
                json!({"tier": "desktop_launcher", "app": app_label, "pid": pid}),
            );
            Ok((app_label.to_owned(), pid))
        }
    }
}

/// Compact interactive UI Automation element surfaced to the unified brain for
/// DPI-proof `click #N` and `type #N "text"` grounding.
#[derive(Clone, Debug)]
pub struct UiElementBrief {
    pub id: u32,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub center: [i32; 2],
    pub editable: bool,
    pub focused: bool,
}

/// Compact UIA element table snapshot for the active target window.
#[derive(Clone, Debug, Default)]
pub struct UiSnapshotBrief {
    pub document_title: Option<String>,
    pub document_url: Option<String>,
    pub elements: Vec<UiElementBrief>,
}

impl UiSnapshotBrief {
    /// Convert element `#id`'s virtual-desktop center pixel to the model's
    /// coordinate space (`upload_dims` on Windows or `[1000, 1000]` normalized).
    pub fn resolve_point_in_space(
        &self,
        id: u32,
        window_rect: [i32; 4],
        space: [u32; 2],
    ) -> Option<[u16; 2]> {
        let el = self.elements.iter().find(|e| e.id == id)?;
        let rw = window_rect[2].max(1) as f64;
        let rh = window_rect[3].max(1) as f64;
        let rx = (f64::from(el.center[0] - window_rect[0]) / rw).clamp(0.0, 0.999);
        let ry = (f64::from(el.center[1] - window_rect[1]) / rh).clamp(0.0, 0.999);
        let x = (rx * f64::from(space[0].saturating_sub(1))).round() as u16;
        let y = (ry * f64::from(space[1].saturating_sub(1))).round() as u16;
        Some([x, y])
    }

    /// Render a compact, token-efficient `UI_ELEMENTS` table for the visual prompt.
    pub fn format_prompt_line(&self, window_rect: [i32; 4], space: [u32; 2]) -> Option<String> {
        if self.elements.is_empty() && self.document_url.is_none() {
            return None;
        }
        let mut lines = Vec::new();
        if let Some(ref url) = self.document_url {
            let title = self.document_title.as_deref().unwrap_or("");
            lines.push(format!("ACTIVE_DOCUMENT: title=\"{title}\" url=\"{url}\""));
        }
        if !self.elements.is_empty() {
            let mut items = Vec::new();
            for el in self.elements.iter().take(32) {
                let Some([x, y]) = self.resolve_point_in_space(el.id, window_rect, space) else {
                    continue;
                };
                let flags = match (el.editable, el.focused) {
                    (true, true) => "*^",
                    (true, false) => "*",
                    (false, true) => "^",
                    (false, false) => "",
                };
                let val = el
                    .value
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("={}", serde_json::to_string(s).unwrap_or_default()))
                    .unwrap_or_default();
                let label = serde_json::to_string(&el.name).unwrap_or_else(|_| "\"\"".to_owned());
                items.push(format!(
                    "#{} [{}{flags}] {label}{val} @({x},{y})",
                    el.id, el.role
                ));
            }
            if !items.is_empty() {
                lines.push(format!(
                    "UI_ELEMENTS (prefer `click #N` / `type #N \"text\"`; *=editable ^=focused): {}",
                    items.join(" | ")
                ));
            }
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// Expand a canonical or user-spoken app name into all Windows executable stems
/// that might own its system-tray-hidden main window (e.g. WeChat 4.0 runs as
/// `Weixin.exe` while older installs run as `WeChat.exe`).
pub fn tray_process_aliases(raw: &str) -> Vec<String> {
    let canonical = crate::decision::process(raw);
    let mut out = Vec::new();
    let mut push = |s: &str| {
        let clean = s.trim().to_ascii_lowercase();
        let stem = clean.strip_suffix(".exe").unwrap_or(&clean);
        if !stem.is_empty() && !out.iter().any(|existing| existing == stem) {
            out.push(stem.to_owned());
        }
    };
    push(raw);
    push(&canonical);
    let extras: &[&str] = match canonical.as_str() {
        "wechat" => &["weixin", "wechat"],
        "qidian" => &["qidian", "qqqidian", "qidianclient"],
        "feishu" => &["feishu", "lark"],
        "dingtalk" => &["dingtalk", "dingtalklauncher"],
        "qq" => &["qq", "qqnt"],
        "telegram" => &["telegram"],
        "discord" => &["discord"],
        "slack" => &["slack"],
        _ => &[],
    };
    for alias in extras {
        push(alias);
    }
    for dynamic_stem in cached_catalog_exe_stems(raw) {
        push(&dynamic_stem);
    }
    out
}

/// Returns `true` when two process/display names belong to the same logical
/// desktop application family (including companion tray/updater processes such
/// as `Weixin.exe` <-> `WeChat.exe` or `QiDian.exe` <-> `QQQiDian.exe`).
pub fn same_app_family(a: &str, b: &str) -> bool {
    let pa = crate::decision::process(a);
    let pb = crate::decision::process(b);
    if !pa.is_empty() && pa == pb {
        return true;
    }
    let aliases_a = tray_process_aliases(a);
    let aliases_b = tray_process_aliases(b);
    aliases_a
        .iter()
        .any(|x| aliases_b.iter().any(|y| !x.is_empty() && x == y))
}

/// Returns `true` when `candidate` is a valid interactive sub-window, modal
/// settings dialog (e.g. WeChat `设置`, Blender `Preferences`), or OS file
/// picker owned by `current` (or returning to one of `ancestors`).
/// Tiny transient tooltip/menu strips (`< 180×120`) return `false` so they stay
/// composited onto the main window frame instead of thrashing the WGC session.
pub fn is_related_subwindow(current: &Target, candidate: &Target, ancestors: &[Target]) -> bool {
    if candidate.window_id == 0
        || candidate.pid == 0
        || candidate.window_id == current.window_id
        || candidate.pid == std::process::id()
        || candidate.minimized
    {
        return false;
    }
    if matches!(
        candidate.class_name.as_str(),
        "ConsoleWindowClass"
            | "Tao Thread Event Target"
            | "Shell_TrayWnd"
            | "Progman"
            | "WorkerW"
            | "tooltips_class32"
            | "#32768"
    ) {
        return false;
    }
    let Some(ref bounds) = candidate.bounds else {
        return false;
    };
    if bounds.width < 180 || bounds.height < 90 {
        return false;
    }
    candidate.pid == current.pid
        || candidate.owner_window_id == Some(current.window_id)
        || same_app_family(&current.app_name, &candidate.app_name)
        || ancestors.iter().any(|a| {
            a.window_id == candidate.window_id
                || a.pid == candidate.pid
                || candidate.owner_window_id == Some(a.window_id)
        })
}

#[cfg(windows)]
fn inspect_hwnd_target_win32(fg_hwnd: u64) -> Option<Target> {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GW_OWNER, GetClassNameW, GetWindow, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    };
    let hwnd = fg_hwnd as usize as HWND;
    if hwnd.is_null() {
        return None;
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut rc) == 0 {
            return None;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut cls_buf = [0u16; 128];
        let cls_len =
            GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32).max(0) as usize;
        let class_name = String::from_utf16_lossy(&cls_buf[..cls_len]);
        let mut title_buf = [0u16; 256];
        let title_len =
            GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32).max(0) as usize;
        let raw_title = String::from_utf16_lossy(&title_buf[..title_len]);
        let owner = GetWindow(hwnd, GW_OWNER);
        let owner_window_id = (!owner.is_null()).then_some(owner as usize as u64);
        let title = if raw_title.trim().is_empty() {
            class_name.clone()
        } else {
            raw_title
        };
        Some(Target {
            pid,
            window_id: fg_hwnd,
            title,
            // Leave app_name empty until `is_related_subwindow` proves a real
            // same-PID or owner-HWND relationship, preventing false matches via
            // `same_app_family`.
            app_name: String::new(),
            class_name,
            owner_window_id,
            bounds: Some(WindowBounds {
                x: Some(rc.left),
                y: Some(rc.top),
                width: w as u32,
                height: h as u32,
            }),
            is_foreground: true,
            minimized: false,
        })
    }
}

/// Inspect the current OS foreground window and return it as a [`Target`] if it
/// is a newly opened sub-window / settings dialog / file picker of `current`
/// (or a parent window in `ancestors` after a sub-window closes).
pub async fn foreground_related_window(current: &Target, ancestors: &[Target]) -> Option<Target> {
    #[cfg(windows)]
    {
        let fg_hwnd = crate::platform::foreground_hwnd()?;
        if fg_hwnd == 0 || fg_hwnd == current.window_id {
            return None;
        }
        if use_native_sdk() {
            let raw = tokio::task::spawn_blocking(move || {
                dcc_cua_sdk::native::list_visible_windows(None, Some(fg_hwnd))
            })
            .await
            .ok()?;
            if let Some(w) = raw
                .into_iter()
                .find(|w| w.window_id == fg_hwnd && w.visible && !w.minimized)
            {
                let title = if w.title.trim().is_empty() {
                    if w.app_name.trim().is_empty() {
                        w.class_name.clone()
                    } else {
                        w.app_name.clone()
                    }
                } else {
                    w.title
                };
                let cand = Target {
                    pid: w.pid,
                    window_id: w.window_id,
                    title,
                    app_name: w.app_name,
                    class_name: w.class_name,
                    owner_window_id: w.owner_window_id,
                    bounds: (w.bounds[2] > 0 && w.bounds[3] > 0).then_some(WindowBounds {
                        x: Some(w.bounds[0]),
                        y: Some(w.bounds[1]),
                        width: w.bounds[2] as u32,
                        height: w.bounds[3] as u32,
                    }),
                    is_foreground: true,
                    minimized: w.minimized,
                };
                return is_related_subwindow(current, &cand, ancestors).then_some(cand);
            }
            // Fallback for owned modal dialogs (e.g. Chrome "New Folder",
            // Win32 `#32770` dialogs) that top-level enumerators may skip.
            let mut cand = tokio::task::spawn_blocking(move || inspect_hwnd_target_win32(fg_hwnd))
                .await
                .ok()??;
            if is_related_subwindow(current, &cand, ancestors) {
                if cand.app_name.is_empty() {
                    cand.app_name = current.app_name.clone();
                }
                return Some(cand);
            }
            return None;
        }
    }
    let all = windows().await.ok()?;
    let fg = all.into_iter().find(|w| w.is_foreground)?;
    is_related_subwindow(current, &fg, ancestors).then_some(fg)
}

/// Inspect the current OS foreground window after `open_url` and return it if
/// the OS protocol handler activated a different interactive application window
/// (works dynamically for any default browser or deep-linked app without a
/// hardcoded browser-name allowlist).
pub async fn foreground_window_after_open_url(old_hwnd: u64) -> Option<Target> {
    let all = windows().await.ok()?;
    all.into_iter().find(|w| {
        w.is_foreground
            && w.window_id != 0
            && w.window_id != old_hwnd
            && w.pid != std::process::id()
            && !w.minimized
            && w.bounds
                .as_ref()
                .is_some_and(|b| b.width >= 320 && b.height >= 220)
            && crate::decision::allowed_application(&w.app_name).is_ok()
    })
}

/// Unhide and restore a running system-tray-hidden main window matching any
/// candidate app alias (e.g. WeChat `Weixin.exe`, Slack, Discord, Feishu, DingTalk)
/// directly in-process via `dcc-cua-sdk` without spawning a dead duplicate stub.
pub async fn wake_tray_window(candidates: &[String]) -> Option<Target> {
    #[cfg(windows)]
    {
        if !use_native_sdk() || candidates.is_empty() {
            return None;
        }
        let mut names = Vec::new();
        for cand in candidates {
            for alias in tray_process_aliases(cand) {
                if !names.contains(&alias) {
                    names.push(alias);
                }
            }
        }
        if names.is_empty() {
            return None;
        }
        let woken = tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            dcc_cua_sdk::native::wake_tray_window(&refs)
        })
        .await
        .ok()??;
        let bounds = (woken.bounds[2] > 0 && woken.bounds[3] > 0).then_some(WindowBounds {
            x: Some(woken.bounds[0]),
            y: Some(woken.bounds[1]),
            width: woken.bounds[2] as u32,
            height: woken.bounds[3] as u32,
        });
        Some(Target {
            pid: woken.pid,
            owner_window_id: woken.owner_window_id,
            bounds,
            window_id: woken.window_id,
            title: woken.title,
            app_name: woken.app_name,
            class_name: woken.class_name,
            is_foreground: woken.is_foreground,
            minimized: woken.minimized,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = candidates;
        None
    }
}

/// Open a validated `http://` or `https://` URL directly in the user's default
/// browser in-process (via `dcc-cua-sdk` `ShellExecuteW` on Windows).
pub async fn open_url(url: &str) -> Result<()> {
    let clean = url.trim().to_owned();
    ensure!(
        clean.starts_with("http://") || clean.starts_with("https://"),
        "only http:// and https:// URLs are allowed"
    );
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || dcc_cua_sdk::native::open_url(&clean))
            .await
            .context("open_url worker panicked")?
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let bin = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let status = Command::new(bin)
            .arg(&clean)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .context("launch browser URL")?;
        ensure!(status.success(), "open URL exited with {status}");
        Ok(())
    }
}

/// Capture a bounded (`<= 320 ms`) in-process UIA interactive element table for
/// `(pid, hwnd)` via `dcc-cua-sdk` so the visual brain can click/type controls
/// by `#id` without pixel guesswork.
pub async fn snapshot_ui_elements(pid: u32, hwnd: u64) -> Option<UiSnapshotBrief> {
    #[cfg(windows)]
    {
        if pid == 0 || hwnd == 0 {
            return None;
        }
        let res = timeout(
            Duration::from_millis(120),
            tokio::task::spawn_blocking(move || {
                dcc_cua_sdk::native::snapshot_ui_elements(pid, hwnd, 120, 6)
            }),
        )
        .await
        .ok()?
        .ok()?
        .ok()?;
        let elements = res
            .elements
            .into_iter()
            .map(|e| UiElementBrief {
                id: e.id,
                role: e.role,
                name: e.name,
                value: e.value,
                center: e.center,
                editable: e.editable,
                focused: e.focused,
            })
            .collect();
        Some(UiSnapshotBrief {
            document_title: res.document_title,
            document_url: res.document_url,
            elements,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, hwnd);
        None
    }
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
    #[cfg(windows)]
    if use_native_sdk() {
        let req = dcc_cua_sdk::native::LaunchAppRequest {
            path: Some(path.to_string_lossy().into_owned()),
            new_instance: true,
            ..Default::default()
        };
        let launched = tokio::task::spawn_blocking(move || dcc_cua_sdk::native::launch_app(&req))
            .await?
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if let Some(pid) = launched.pid {
            return Ok(pid);
        }
    }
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
fn windows_launch(item: &Value) -> Result<(&'static str, String)> {
    const UWP_PREFIX: &str = "shell:appsfolder\\";
    let path = item["launch_path"]
        .as_str()
        .context(tr!("computer.cua_missing_launch_entry"))?
        .trim();
    if path.len() > UWP_PREFIX.len() && path[..UWP_PREFIX.len()].eq_ignore_ascii_case(UWP_PREFIX) {
        let id = &path[UWP_PREFIX.len()..];
        ensure!(
            item["kind"] == "uwp" && !id.contains(['\\', '/', ' ']),
            "{}",
            tr!("computer.cua_launch_unsupported")
        );
        return Ok(("--aumid", id.to_owned()));
    }
    if let Some(extracted) = extract_windows_exe(path) {
        let resolved = resolve_direct_windows_exe(&extracted);
        let file = std::path::Path::new(&resolved);
        ensure!(
            file.is_absolute()
                && file.is_file()
                && file
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
            "{}",
            tr!("computer.cua_installed_required")
        );
        return Ok(("--path", resolved));
    }
    if let Some(lnk) = is_verified_start_menu_lnk(path) {
        if let Some(exe) = resolve_windows_lnk_target(std::path::Path::new(&lnk)) {
            let resolved = resolve_direct_windows_exe(&exe);
            let file = std::path::Path::new(&resolved);
            if file.is_absolute()
                && file.is_file()
                && file
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                return Ok(("--path", resolved));
            }
        }
        return Ok(("--path", lnk));
    }
    bail!("{}", tr!("computer.cua_installed_required"));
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
async fn verify_launch(out: std::process::Output, expected_proc: Option<&str>) -> Result<u32> {
    let pid = launch_receipt(&out)?;
    let wait_ms = if expected_proc.is_some() && !crate::platform::process_alive(pid) {
        "500"
    } else if expected_proc.is_some() {
        "4000"
    } else {
        "16000"
    };
    if let Ok(Ok(check)) = timeout(
        Duration::from_secs(12),
        command()?
            .args([
                "wait-window",
                "--pid",
                &pid.to_string(),
                "--on-screen",
                "--timeout-ms",
                wait_ms,
            ])
            .output(),
    )
    .await
        && let Ok(windows_val) = serde_json::from_slice::<Value>(&check.stdout)
        && windows_val["windows"].as_array().is_some_and(|v| {
            v.iter().any(|w| {
                w["pid"] == pid
                    && w["is_on_screen"] == true
                    && w["title"].as_str().is_some_and(|n| !n.is_empty())
            })
        })
    {
        return Ok(pid);
    }
    if let Some(proc_name) = expected_proc {
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        loop {
            if let Ok(list) = windows().await
                && let Some(found) = list
                    .iter()
                    .find(|w| crate::decision::process(&w.app_name) == proc_name)
            {
                return Ok(found.pid);
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    bail!("{}", tr!("computer.cua_launch_unconfirmed"))
}

#[allow(clippy::large_enum_variant)]
enum LeaseBackend {
    #[cfg(windows)]
    Native {
        session: std::sync::Arc<std::sync::Mutex<dcc_cua_sdk::native::NativeSession>>,
        overlay: Option<crate::guide_overlay::GuideOverlay>,
        obs_seq: u64,
        pending_post: Option<dcc_cua_sdk::native::NativeCapturedFrame>,
    },
    Sidecar {
        process: Child,
        stdout: BufReader<ChildStdout>,
        id: String,
        serial: u64,
    },
}

pub struct Lease {
    backend: LeaseBackend,
    pub target: Target,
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
        if v["code"] == "backend_unavailable"
            && reason
                .to_ascii_lowercase()
                .contains("session is not active")
        {
            crate::diag::record(
                "cua.session_inactive",
                json!({
                    "code": v["code"],
                    "reason": crate::diag::preview(reason, 180),
                }),
            );
            return Err(SessionInactive.into());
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
            if details
                .pointer("/native_input_fence/hit_is_target_or_child")
                .and_then(Value::as_bool)
                == Some(true)
            {
                return Err(OverlayVerifyNeeded.into());
            }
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

#[cfg(windows)]
fn native_pacing_from_env() -> dcc_cua_sdk::native::PointerPacing {
    std::env::var("DCC_BUDDY_PACING")
        .ok()
        .map(|v| dcc_cua_sdk::native::PointerPacing::parse(&v))
        .unwrap_or(dcc_cua_sdk::native::PointerPacing::Fast)
}

#[cfg(windows)]
fn parse_native_button(raw: Option<&str>) -> dcc_cua_sdk::native::WindowsPointerButton {
    match raw.unwrap_or("left") {
        "right" => dcc_cua_sdk::native::WindowsPointerButton::Right,
        "middle" => dcc_cua_sdk::native::WindowsPointerButton::Middle,
        _ => dcc_cua_sdk::native::WindowsPointerButton::Left,
    }
}

#[cfg(windows)]
fn action_json_to_native(action: &Value) -> Result<dcc_cua_sdk::native::NativeAction> {
    use dcc_cua_sdk::native::{CoordinateSpace, NativeAction, WindowsPointerButton};
    let kind = action["action"]
        .as_str()
        .context("missing action name in native dispatch")?;
    let modifiers: Vec<String> = action["modifiers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let coord = |key: &str| -> Result<i32> {
        action[key]
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .with_context(|| format!("missing `{key}` coordinate"))
    };
    match kind {
        "move" => Ok(NativeAction::Move {
            x: coord("x")?,
            y: coord("y")?,
            space: CoordinateSpace::Window,
            pacing: None,
        }),
        "click" => Ok(NativeAction::Click {
            x: coord("x")?,
            y: coord("y")?,
            space: CoordinateSpace::Window,
            button: Some(parse_native_button(action["button"].as_str())),
            count: Some(1),
            modifiers,
            pacing: None,
        }),
        "double_click" => Ok(NativeAction::Click {
            x: coord("x")?,
            y: coord("y")?,
            space: CoordinateSpace::Window,
            button: Some(WindowsPointerButton::Left),
            count: Some(2),
            modifiers,
            pacing: None,
        }),
        "right_click" => Ok(NativeAction::Click {
            x: coord("x")?,
            y: coord("y")?,
            space: CoordinateSpace::Window,
            button: Some(WindowsPointerButton::Right),
            count: Some(1),
            modifiers,
            pacing: None,
        }),
        "drag" => {
            let path = action["path"]
                .as_array()
                .context("drag missing `path` array")?;
            let pts: Vec<[i32; 2]> = path
                .iter()
                .filter_map(|p| {
                    let x = p["x"].as_i64().and_then(|v| i32::try_from(v).ok())?;
                    let y = p["y"].as_i64().and_then(|v| i32::try_from(v).ok())?;
                    Some([x, y])
                })
                .collect();
            ensure!(pts.len() >= 2, "drag requires at least 2 points");
            let duration_ms = action["duration_ms"].as_u64();
            let button = Some(parse_native_button(action["button"].as_str()));
            if pts.len() == 2 {
                Ok(NativeAction::Drag {
                    from_x: pts[0][0],
                    from_y: pts[0][1],
                    to_x: pts[1][0],
                    to_y: pts[1][1],
                    space: CoordinateSpace::Window,
                    button,
                    duration_ms,
                    modifiers,
                    pacing: None,
                })
            } else {
                Ok(NativeAction::Stroke {
                    points: pts,
                    space: CoordinateSpace::Window,
                    button,
                    duration_ms,
                    modifiers,
                    pacing: None,
                })
            }
        }
        "scroll" => Ok(NativeAction::Scroll {
            x: coord("x")?,
            y: coord("y")?,
            space: CoordinateSpace::Window,
            delta_x: action["scroll_x"].as_i64().unwrap_or(0) as i32,
            delta_y: action["scroll_y"].as_i64().unwrap_or(0) as i32,
            modifiers,
            pacing: None,
        }),
        "keypress" | "keyboard_shortcut" => {
            let keys: Vec<String> = action["keys"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Ok(NativeAction::Keypress {
                keys,
                duration_ms: action["duration_ms"].as_u64(),
            })
        }
        "key_sequence" => {
            let chords: Vec<String> = action["keys"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Ok(NativeAction::KeySequence {
                chords,
                delay_ms: action["delay_ms"].as_u64(),
            })
        }
        "type" => Ok(NativeAction::TypeText {
            text: action["text"].as_str().unwrap_or_default().to_owned(),
            cadence: None,
        }),
        other => bail!("unsupported native action `{other}`"),
    }
}

impl Lease {
    pub fn is_native(&self) -> bool {
        #[cfg(windows)]
        {
            matches!(self.backend, LeaseBackend::Native { .. })
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn guide_overlay(&self) -> Option<crate::guide_overlay::GuideOverlay> {
        #[cfg(windows)]
        if let LeaseBackend::Native { overlay, .. } = &self.backend {
            return overlay.clone();
        }
        None
    }

    pub fn human_interrupted(&self) -> bool {
        #[cfg(windows)]
        if let LeaseBackend::Native { session, .. } = &self.backend
            && let Ok(guard) = session.lock()
        {
            return guard.human_interrupted();
        }
        false
    }

    /// Clear the human-interrupt latch so execution can resume cleanly after
    /// the user finishes manual adjustments and clicks Resume / speaks "continue".
    pub fn reset_human_interrupt(&self) {
        #[cfg(windows)]
        if let LeaseBackend::Native { session, .. } = &self.backend
            && let Ok(guard) = session.lock()
        {
            guard.reset_human_interrupt();
        }
    }

    #[cfg(windows)]
    pub async fn grab_native_frame(
        &mut self,
    ) -> Result<(String, String, dcc_cua_sdk::native::NativeCapturedFrame)> {
        let (session, obs_seq, pid, hwnd) = match &mut self.backend {
            LeaseBackend::Native {
                session, obs_seq, ..
            } => (
                std::sync::Arc::clone(session),
                obs_seq,
                self.target.pid,
                self.target.window_id,
            ),
            LeaseBackend::Sidecar { .. } => bail!("grab_native_frame called on sidecar lease"),
        };
        if crate::platform::foreground_hwnd() != Some(hwnd) {
            return Err(FocusLeft {
                input_maybe_sent: false,
            }
            .into());
        }
        let (frame, title) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut sess = session
                .lock()
                .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
            let frame = sess
                .grab_frame(120)
                .map_err(|err| anyhow::anyhow!("native WGC grab_frame failed: {err}"))?;
            let title = sess.window_info().map(|w| w.title).unwrap_or_default();
            Ok((frame, title))
        })
        .await??;
        *obs_seq += 1;
        let obs_id = format!("native-{pid}-{hwnd}-{}", *obs_seq);
        let title = if title.is_empty() {
            self.target.title.clone()
        } else {
            self.target.title = title.clone();
            title
        };
        Ok((obs_id, title, frame))
    }

    /// Grab one WGC frame from the persistent native session without requiring
    /// the target window to hold foreground focus (safe for read-only WebRTC
    /// video streaming; physical input execution still strictly requires focus).
    #[cfg(windows)]
    pub async fn grab_native_frame_passive(
        &self,
        timeout_ms: u32,
    ) -> Result<dcc_cua_sdk::native::NativeCapturedFrame> {
        let session = match &self.backend {
            LeaseBackend::Native { session, .. } => std::sync::Arc::clone(session),
            LeaseBackend::Sidecar { .. } => {
                bail!("grab_native_frame_passive requires native lease")
            }
        };
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut sess = session
                .lock()
                .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
            sess.grab_frame(timeout_ms)
                .map_err(|err| anyhow::anyhow!("native WGC grab_frame failed: {err}"))
        })
        .await?
    }

    /// Execute one typed `NativeAction` directly through the in-process SDK
    /// while streaming live 60fps `TrajectoryEvent` updates to `GuideOverlay`.
    #[cfg(windows)]
    pub async fn execute_native_direct(
        &mut self,
        action: dcc_cua_sdk::native::NativeAction,
    ) -> Result<dcc_cua_sdk::native::NativeActionResult> {
        let (session, overlay, hwnd) = match &self.backend {
            LeaseBackend::Native {
                session, overlay, ..
            } => (
                std::sync::Arc::clone(session),
                overlay.clone(),
                self.target.window_id,
            ),
            LeaseBackend::Sidecar { .. } => bail!("execute_native_direct requires native lease"),
        };
        if crate::platform::foreground_hwnd() != Some(hwnd) {
            return Err(FocusLeft {
                input_maybe_sent: false,
            }
            .into());
        }
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut sess = session
                .lock()
                .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            sess.execute(&action, Some(&mut sink))
                .map_err(|err| anyhow::anyhow!("{err}"))
        })
        .await?
    }

    /// Execute a real-time 60–120 Hz reflex loop directly on one blocking thread
    /// with zero-copy WGC access and guaranteed `ReleaseAllHeld` cleanup on exit.
    #[cfg(windows)]
    pub async fn run_native_reflex<F, T>(&mut self, f: F) -> Result<T>
    where
        F: FnOnce(
                &mut dcc_cua_sdk::native::NativeSession,
                Option<crate::guide_overlay::GuideOverlay>,
                u64,
            ) -> Result<T>
            + Send
            + 'static,
        T: Send + 'static,
    {
        let (session, overlay, hwnd) = match &self.backend {
            LeaseBackend::Native {
                session, overlay, ..
            } => (
                std::sync::Arc::clone(session),
                overlay.clone(),
                self.target.window_id,
            ),
            LeaseBackend::Sidecar { .. } => bail!("run_native_reflex requires native lease"),
        };
        if crate::platform::foreground_hwnd() != Some(hwnd) {
            return Err(FocusLeft {
                input_maybe_sent: false,
            }
            .into());
        }
        tokio::task::spawn_blocking(move || -> Result<T> {
            let mut sess = session
                .lock()
                .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
            let result = f(&mut sess, overlay.clone(), hwnd);
            let _ = sess.execute(&dcc_cua_sdk::native::NativeAction::ReleaseAllHeld, None);
            if let Some(ref ov) = overlay {
                let interrupted = sess.human_interrupted()
                    || result.as_ref().is_err_and(|e| e.is::<HumanTakeover>());
                ov.on_gesture_finished(interrupted);
            }
            result
        })
        .await?
    }

    #[cfg(windows)]
    pub fn take_native_post_frame(
        &mut self,
    ) -> Option<(String, String, dcc_cua_sdk::native::NativeCapturedFrame)> {
        if let LeaseBackend::Native {
            obs_seq,
            pending_post,
            ..
        } = &mut self.backend
            && let Some(frame) = pending_post.take()
        {
            *obs_seq += 1;
            let obs_id = format!(
                "native-{}-{}-{}",
                self.target.pid, self.target.window_id, *obs_seq
            );
            return Some((obs_id, self.target.title.clone(), frame));
        }
        None
    }

    pub async fn start(target: Target, scope: Scope) -> Result<Self> {
        let pixel = matches!(scope, Scope::Pointer | Scope::Computer);
        #[cfg(windows)]
        if pixel && use_native_sdk() {
            let (pid, hwnd) = (target.pid, target.window_id);
            let init_rect = target
                .bounds
                .as_ref()
                .map(|b| {
                    [
                        b.x.unwrap_or(0),
                        b.y.unwrap_or(0),
                        b.width as i32,
                        b.height as i32,
                    ]
                })
                .unwrap_or([0, 0, 1280, 720]);
            let overlay = crate::guide_overlay::GuideOverlay::start(pid, hwnd, init_rect);
            let overlay_pid = overlay.as_ref().map(|o| o.pid());
            let overlay_hwnd = overlay.as_ref().map(|o| o.hwnd()).filter(|&h| h != 0);
            let pacing = native_pacing_from_env();
            let session = tokio::task::spawn_blocking(move || {
                let mut cfg = dcc_cua_sdk::native::NativeSessionConfig {
                    pacing,
                    keyboard_cadence: dcc_cua_sdk::native::KeyboardCadence::Fast,
                    enable_human_takeover_hook: true,
                    enable_persistent_wgc: true,
                    ..Default::default()
                };
                if let Some(opid) = overlay_pid {
                    cfg.trusted_overlay_pids.push(opid);
                }
                if let Some(ohwnd) = overlay_hwnd {
                    cfg.trusted_overlay_hwnds.push(ohwnd);
                }
                if let Some(writer_hwnd) = crate::guide_overlay::desktop_writer_hwnd() {
                    let self_pid = std::process::id();
                    if !cfg.trusted_overlay_pids.contains(&self_pid) {
                        cfg.trusted_overlay_pids.push(self_pid);
                    }
                    if !cfg.trusted_overlay_hwnds.contains(&writer_hwnd) {
                        cfg.trusted_overlay_hwnds.push(writer_hwnd);
                    }
                }
                dcc_cua_sdk::native::NativeSession::open(pid, hwnd, cfg)
            })
            .await??;
            crate::timing::mark("native_sdk_session_ready");
            crate::diag::record(
                "cua.native_session_opened",
                json!({
                    "pid": pid,
                    "hwnd": hwnd,
                    "pacing": pacing.as_str(),
                    "guidekit_overlay": overlay_pid.is_some(),
                }),
            );
            return Ok(Self {
                backend: LeaseBackend::Native {
                    session: std::sync::Arc::new(std::sync::Mutex::new(session)),
                    overlay,
                    obs_seq: 0,
                    pending_post: None,
                },
                target,
            });
        }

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
            backend: LeaseBackend::Sidecar {
                process,
                stdout,
                id: String::new(),
                serial: 0,
            },
        };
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
        let granted_id = grant["task_id"]
            .as_str()
            .context(tr!("computer.cua_missing_window_auth"))?
            .to_owned();
        #[allow(irrefutable_let_patterns)]
        if let LeaseBackend::Sidecar { id, .. } = &mut lease.backend {
            *id = granted_id.clone();
        }
        if grant["ok"] != true
            || grant["status"] != "started"
            || grant["provider"] != "dcc-cua"
            || grant["runtime_version"] != VERSION
            || !lease.target.matches(&grant["target"])
            || grant["target"]["window_title"] != lease.target.title
            || granted_id.is_empty()
        {
            let _ = lease.stop().await;
            bail!("{}", tr!("computer.cua_runtime_changed"));
        }
        Ok(lease)
    }
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        #[cfg(windows)]
        if let LeaseBackend::Native {
            session, overlay, ..
        } = &mut self.backend
        {
            let session = std::sync::Arc::clone(session);
            let overlay = overlay.clone();
            match method {
                "get_window_state" => {
                    let info = tokio::task::spawn_blocking(move || {
                        let sess = session
                            .lock()
                            .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
                        sess.window_info()
                            .map_err(|e| anyhow::anyhow!(e.to_string()))
                    })
                    .await?;
                    return Ok(match info {
                        Ok(w) => json!({
                            "ok": true,
                            "state": {
                                "exists": true,
                                "minimized": w.minimized,
                                "foreground": w.is_foreground,
                                "visible": w.visible,
                            }
                        }),
                        Err(_) => json!({
                            "ok": true,
                            "state": {
                                "exists": false,
                                "minimized": false,
                                "foreground": false,
                                "visible": false,
                            }
                        }),
                    });
                }
                "change_window_state" => {
                    let op = params["operation"].as_str().unwrap_or("");
                    ensure!(
                        op == "activate",
                        "unsupported native window operation `{op}`"
                    );
                    let target_hwnd = self.target.window_id;
                    let fg = tokio::task::spawn_blocking(move || {
                        let sess = session
                            .lock()
                            .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
                        let ok = sess
                            .activate()
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        if ok || crate::platform::foreground_hwnd() == Some(target_hwnd) {
                            return Ok::<bool, anyhow::Error>(true);
                        }
                        Ok(surface_hwnd_win32(target_hwnd))
                    })
                    .await??;
                    return Ok(json!({
                        "ok": fg,
                        "success": fg,
                        "status": if fg { "succeeded" } else { "rejected" },
                    }));
                }
                "live_observation_start" | "live_observation_stop" | "live_observation_state" => {
                    return Ok(json!({"ok": true, "active": true}));
                }
                "execute_action" => {
                    let native_action = action_json_to_native(&params["action"])?;
                    return self
                        .execute_native_action(native_action, overlay, false)
                        .await;
                }
                other => bail!("unsupported native lease method `{other}`"),
            }
        }
        self.scoped(method, params, false).await
    }
    pub async fn frame(&mut self) -> Result<Value> {
        self.scoped("snapshot", json!({}), true).await
    }
    pub async fn start_feed(&mut self) -> Result<()> {
        if self.is_native() {
            crate::timing::mark("window_stream_ready");
            return Ok(());
        }
        self.call(
            "live_observation_start",
            json!({"request":{"fps":30,"max_dimension":4096}}),
        )
        .await?;
        crate::timing::mark("window_stream_ready");
        Ok(())
    }
    pub async fn input_with_frame(&mut self, observation: &str, action: &Value) -> Result<Value> {
        #[cfg(windows)]
        if let LeaseBackend::Native { overlay, .. } = &self.backend {
            let native_action = action_json_to_native(action)?;
            let overlay = overlay.clone();
            return self
                .execute_native_action(native_action, overlay, true)
                .await;
        }
        self.scoped(
            "execute_action",
            json!({
                "observation_id":observation,"action":action,"capture_after":true,
                "post_snapshot_mode":"full","post_snapshot_delay_ms":120
            }),
            true,
        )
        .await
    }

    #[cfg(windows)]
    async fn execute_native_action(
        &mut self,
        native_action: dcc_cua_sdk::native::NativeAction,
        overlay: Option<crate::guide_overlay::GuideOverlay>,
        capture_after: bool,
    ) -> Result<Value> {
        let session = match &self.backend {
            LeaseBackend::Native { session, .. } => std::sync::Arc::clone(session),
            LeaseBackend::Sidecar { .. } => bail!("execute_native_action on sidecar lease"),
        };
        let (res, post_frame) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut sess = session
                .lock()
                .map_err(|_| anyhow::anyhow!("native session lock poisoned"))?;
            let mut cb = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            let exec_res = sess.execute(&native_action, Some(&mut cb));
            if let Some(ref ov) = overlay {
                let interrupted = matches!(
                    exec_res,
                    Err(dcc_cua_sdk::native::NativeSessionError::HumanInterrupted)
                ) || sess.human_interrupted();
                ov.on_gesture_finished(interrupted);
            }
            match exec_res {
                Ok(receipt) => {
                    let post = if capture_after {
                        std::thread::sleep(Duration::from_millis(45));
                        sess.grab_frame(100).ok()
                    } else {
                        None
                    };
                    Ok((Ok(receipt), post))
                }
                Err(err) => Ok((Err(err), None)),
            }
        })
        .await??;

        match res {
            Ok(receipt) => {
                if let LeaseBackend::Native { pending_post, .. } = &mut self.backend {
                    *pending_post = post_frame;
                }
                Ok(json!({
                    "ok": receipt.ok,
                    "success": receipt.ok,
                    "status": if receipt.ok { "succeeded" } else { "rejected" },
                    "elapsed_ms": receipt.elapsed_ms,
                    "events_sent": receipt.events_sent,
                    "native_sdk": true,
                }))
            }
            Err(dcc_cua_sdk::native::NativeSessionError::TargetNotForeground) => {
                crate::timing::mark("focus_left_before_input");
                Err(FocusLeft {
                    input_maybe_sent: false,
                }
                .into())
            }
            Err(dcc_cua_sdk::native::NativeSessionError::HumanInterrupted) => {
                crate::timing::mark("human_cursor_takeover");
                Err(HumanTakeover.into())
            }
            Err(dcc_cua_sdk::native::NativeSessionError::TargetOccluded {
                blocker_pid,
                blocker_hwnd,
            }) => {
                crate::timing::mark("target_occluded");
                crate::diag::record(
                    "cua.native_target_occluded",
                    json!({
                        "blocker_pid": blocker_pid,
                        "blocker_hwnd": blocker_hwnd,
                    }),
                );
                Err(OverlayVerifyNeeded.into())
            }
            Err(err) => bail!(
                "{}",
                tr!("computer.cua_generic_error", reason = err.to_string())
            ),
        }
    }

    async fn scoped(&mut self, method: &str, params: Value, pixels: bool) -> Result<Value> {
        let task_id = match &self.backend {
            LeaseBackend::Sidecar { id, .. } => id.clone(),
            #[cfg(windows)]
            LeaseBackend::Native { .. } => bail!("scoped RPC called on native lease"),
        };
        let mut args = json!({"task_id":task_id,"method":method,"params":params});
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
            proof["task_id"] == task_id
                && proof["provider"] == "dcc-cua"
                && proof["runtime_version"] == VERSION
                && self.target.matches(&proof["target"]),
            "{}",
            tr!("computer.cua_auth_expired")
        );
        Ok(v)
    }
    async fn request(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let (process, stdout, serial) = match &mut self.backend {
            LeaseBackend::Sidecar {
                process,
                stdout,
                serial,
                ..
            } => (process, stdout, serial),
            #[cfg(windows)]
            LeaseBackend::Native { .. } => bail!("sidecar request called on native lease"),
        };
        *serial += 1;
        let current_serial = *serial;
        let mut msg =
            serde_json::to_vec(&json!({"id":current_serial,"name":name,"arguments":arguments}))?;
        msg.push(b'\n');
        let stdin = process
            .stdin
            .as_mut()
            .context(tr!("computer.cua_pipe_closed"))?;
        let mut line = Vec::new();
        timeout(Duration::from_secs(20), async {
            stdin.write_all(&msg).await?;
            stdin.flush().await?;
            stdout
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
        unwrap_result(&serde_json::from_slice(&line)?, current_serial)
    }
    pub async fn stop(&mut self) -> Result<()> {
        #[cfg(windows)]
        if let LeaseBackend::Native { overlay, .. } = &mut self.backend {
            if let Some(ov) = overlay.take() {
                ov.stop();
            }
            return Ok(());
        }
        let task_id = match &self.backend {
            LeaseBackend::Sidecar { id, .. } if !id.is_empty() => id.clone(),
            _ => return Ok(()),
        };
        let v = self
            .request("stop_task", json!({"task_id":task_id}))
            .await?;
        #[allow(irrefutable_let_patterns)]
        if let LeaseBackend::Sidecar { process, id, .. } = &mut self.backend {
            process.stdin.take();
            let _ = timeout(Duration::from_secs(2), process.wait()).await;
            id.clear();
        }
        ensure!(
            v["cleanup"]["success"] == true
                && v["cleanup"]["active"] == false
                && v["cleanup"]["cleanup_pending"] == false,
            "{}",
            tr!("computer.cua_release_unconfirmed")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extract_windows_exe_handles_quoted_shortcuts_args_and_plain_paths() {
        assert_eq!(
            extract_windows_exe(
                r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --source-shortcut-location=start-menu"#
            )
            .as_deref(),
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe")
        );
        assert_eq!(
            extract_windows_exe(
                r#""C:\Program Files\Tencent\Weixin\Weixin.exe" --scene=startmenu"#
            )
            .as_deref(),
            Some(r"C:\Program Files\Tencent\Weixin\Weixin.exe")
        );
        assert_eq!(
            extract_windows_exe(
                r#""D:\Program Files (x86)\autodesk\3ds Max 2027\3dsmax.exe" /Language=PTB"#
            )
            .as_deref(),
            Some(r"D:\Program Files (x86)\autodesk\3ds Max 2027\3dsmax.exe")
        );
        assert_eq!(
            extract_windows_exe(r"C:\App\app.exe").as_deref(),
            Some(r"C:\App\app.exe")
        );
        assert_eq!(
            extract_windows_exe(r"C:\Windows\SysWOW64\msiexec.exe /x {20A53CF5}").as_deref(),
            Some(r"C:\Windows\SysWOW64\msiexec.exe")
        );
        assert!(extract_windows_exe("shell:appsFolder\\App!Id").is_none());
        assert!(extract_windows_exe("C:\\App\\readme.txt").is_none());
        assert!(extract_windows_exe("").is_none());
    }

    #[test]
    fn windows_exe_stem_and_launcher_suffix_are_platform_neutral() {
        assert_eq!(
            windows_exe_stem(
                r"C:\Program Files\Blender Foundation\Blender 5.2\blender-launcher.exe"
            ),
            Some("blender-launcher")
        );
        assert_eq!(
            windows_exe_stem("C:/Program Files/Blender 5.2/blender-LAUNCHER.EXE")
                .map(strip_launcher_suffix),
            Some("blender")
        );
        assert_eq!(
            windows_exe_stem(r"C:\Apps\Mixed/dir\app.v2.exe"),
            Some("app.v2")
        );
        assert_eq!(
            windows_exe_stem(r"C:\Apps\工具-launcher.exe").map(strip_launcher_suffix),
            Some("工具")
        );
        assert_eq!(strip_launcher_suffix("-launcher"), "-launcher");
        assert_eq!(windows_exe_stem(r"C:\Apps\"), None);
        assert_eq!(windows_exe_stem(r"C:\Apps\.exe"), None);
        assert_eq!(windows_exe_stem(r"C:\Apps\readme.txt"), None);
        assert_eq!(windows_exe_stem(""), None);
    }
    #[test]
    fn parse_windows_lnk_candidates_extracts_unicode_linkinfo_and_env_block() {
        let mut bytes = vec![0u8; 76];
        bytes[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        // HAS_LINK_INFO (0x02) | IS_UNICODE (0x80)
        bytes[20..24].copy_from_slice(&(0x02u32 | 0x80u32).to_le_bytes());

        let target_u16: Vec<u8> =
            r"C:\Program Files\Blender Foundation\Blender 5.2\blender-launcher.exe"
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
        let li_hdr_size = 36u32;
        let li_size = li_hdr_size + target_u16.len() as u32;
        let mut li = vec![0u8; li_hdr_size as usize];
        li[0..4].copy_from_slice(&li_size.to_le_bytes());
        li[4..8].copy_from_slice(&li_hdr_size.to_le_bytes());
        li[8..12].copy_from_slice(&1u32.to_le_bytes()); // VolumeIDAndLocalBasePath
        li[28..32].copy_from_slice(&li_hdr_size.to_le_bytes()); // LocalBasePathOffsetUnicode
        bytes.extend_from_slice(&li);
        bytes.extend_from_slice(&target_u16);

        // Append EnvironmentVariableDataBlock (788 bytes, sig 0xA0000001)
        let mut env_blk = vec![0u8; 788];
        env_blk[0..4].copy_from_slice(&788u32.to_le_bytes());
        env_blk[4..8].copy_from_slice(&0xA000_0001u32.to_le_bytes());
        let env_u16: Vec<u8> = r"C:\Windows\System32\mstsc.exe"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        env_blk[268..268 + env_u16.len()].copy_from_slice(&env_u16);
        bytes.extend_from_slice(&env_blk);
        bytes.extend_from_slice(&0u32.to_le_bytes()); // terminal block

        let cands = parse_windows_lnk_candidates(&bytes, None);
        assert_eq!(
            cands.first().map(String::as_str),
            Some(r"C:\Program Files\Blender Foundation\Blender 5.2\blender-launcher.exe")
        );
        assert!(cands.iter().any(|c| c == r"C:\Windows\System32\mstsc.exe"));
    }
    #[cfg(windows)]
    #[test]
    fn windows_launch_rejects_untrusted_lnk_outside_start_menu() {
        let tmp = std::env::temp_dir().join(format!("untrusted-{}.lnk", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, b"not-a-valid-lnk").unwrap();
        let entry = json!({
            "name": "Untrusted",
            "kind": "desktop",
            "launch_path": tmp.to_string_lossy(),
        });
        let res = windows_launch(&entry);
        let _ = std::fs::remove_file(&tmp);
        assert!(res.is_err());
    }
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
    fn inactive_session_maps_to_rebindable_error() {
        let wire = json!({"id":7,"result":{"isError":true,"structuredContent":{
            "code":"backend_unavailable",
            "message":"BackendUnavailable: Computer Use session is not active"
        }}});
        assert!(unwrap_result(&wire, 7).unwrap_err().is::<SessionInactive>());

        let overlay = json!({"id":8,"result":{"isError":true,"structuredContent":{
            "code":"target_unavailable",
            "message":"guarded physical input failed: TargetOccluded",
            "details":{"native_input_fence":{"hit_is_target_or_child":true}}
        }}});
        assert!(
            unwrap_result(&overlay, 8)
                .unwrap_err()
                .is::<OverlayVerifyNeeded>()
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
    #[test]
    fn close_window_matcher_handles_aliases_prefixes_and_blocks_system_shells() {
        let code = expand_close_aliases("visual studio code");
        assert!(matches_close_window("Code", "Visual Studio Code", &code));

        let feishu = expand_close_aliases("飞书"); // i18n-allow
        assert!(matches_close_window("Feishu", "预览", &feishu)); // i18n-allow

        let discord = expand_close_aliases("Discord");
        assert!(matches_close_window("Discord", "Discord - Main", &discord));

        let exp = expand_close_aliases("explorer");
        assert!(!matches_close_window("explorer", "Desktop", &exp));

        let wx = tray_process_aliases("wechat");
        assert!(wx.iter().any(|a| a == "weixin"));
        assert!(wx.iter().any(|a| a == "wechat"));
    }

    use rstest::{fixture, rstest};

    #[fixture]
    fn main_im_window() -> Target {
        Target {
            pid: 4200,
            window_id: 1001,
            title: "微信".into(), // i18n-allow
            app_name: "Weixin.exe".into(),
            class_name: "Qt673QWindowIcon".into(),
            owner_window_id: None,
            bounds: Some(WindowBounds {
                x: Some(120),
                y: Some(80),
                width: 980,
                height: 680,
            }),
            is_foreground: true,
            minimized: false,
        }
    }

    type SubwindowCase<'a> = (
        u32,
        u64,
        &'a str,
        &'a str,
        &'a str,
        Option<u64>,
        (u32, u32),
        bool,
    );

    #[rstest]
    #[case::same_pid_settings_dialog(
        (4200, 1002, "设置", "Weixin.exe", "Qt673QWindowIcon", None, (560, 480), false),
        true
    )]
    #[case::owned_os_file_picker(
        (4200, 1003, "打开", "Weixin.exe", "#32770", Some(1001), (720, 500), false),
        true
    )]
    #[case::companion_family_window(
        (4201, 1004, "图片查看", "WeChat.exe", "ImagePreviewWnd", None, (640, 520), false),
        true
    )]
    #[case::tiny_popup_menu_stays_composited(
        (4200, 1005, "", "Weixin.exe", "Qt673QWindowPopupSaveBits", Some(1001), (132, 196), false),
        false
    )]
    #[case::minimized_dialog_ignored(
        (4200, 1006, "设置", "Weixin.exe", "Qt673QWindowIcon", None, (560, 480), true),
        false
    )]
    #[case::unrelated_foreign_app_rejected(
        (8899, 2001, "无标题 - 记事本", "notepad.exe", "Notepad", None, (800, 600), false),
        false
    )]
    fn related_subwindow_follows_settings_dialogs_and_filters_menus_or_foreign_apps(
        main_im_window: Target,
        #[case] spec: SubwindowCase<'_>,
        #[case] expected: bool,
    ) {
        let (pid, hwnd, title, app_name, class_name, owner, size, minimized) = spec;
        let candidate = Target {
            pid,
            window_id: hwnd,
            title: title.into(),
            app_name: app_name.into(),
            class_name: class_name.into(),
            owner_window_id: owner,
            bounds: Some(WindowBounds {
                x: Some(200),
                y: Some(140),
                width: size.0,
                height: size.1,
            }),
            is_foreground: true,
            minimized,
        };
        assert_eq!(
            is_related_subwindow(&main_im_window, &candidate, &[]),
            expected
        );
    }

    #[rstest]
    #[case::wechat("微信", &["weixin", "wechat"])]
    #[case::qidian("企点", &["qidian", "qqqidian"])]
    #[case::feishu("飞书", &["feishu", "lark"])]
    #[case::dingtalk("钉钉", &["dingtalk", "dingtalklauncher"])]
    #[case::qq("QQ", &["qq", "qqnt"])]
    fn tray_aliases_cover_mainstream_im_families(
        #[case] spoken: &str,
        #[case] expected_stems: &[&str],
    ) {
        let aliases = tray_process_aliases(spoken);
        for stem in expected_stems {
            assert!(
                aliases.iter().any(|a| a == stem),
                "missing stem `{stem}` for `{spoken}` in {aliases:?}"
            );
        }
    }
}
