//! A user-scoped, one-way geometry exchange between two new GUI instances.
//! The model chooses visible steps. Only the caller chooses the applications
//! and a new output file. No host SDK, command prompt, script or plugin call.
use super::{
    Conversation, Destination, Emit, Goal, Lease, Mode, Outcome, Routing, Scope, Target, Turn,
    Updates, cua, decision, parse, running, status, timing,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{OnceCell, watch},
    time::sleep,
};
use uuid::Uuid;

static POLICY: OnceLock<Policy> = OnceLock::new();
static CLAIMED: AtomicBool = AtomicBool::new(false);

struct Policy {
    apps: [String; 2],
    programs: OnceCell<[cua::ExchangeProgram; 2]>,
    file: PathBuf,
    gate: Option<PathBuf>,
}
#[derive(Debug, Copy, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PathPart {
    Full,
    Folder,
    Name,
}

fn check_file(file: &Path) -> Result<()> {
    ensure!(
        file.is_absolute()
            && file.parent().is_some_and(Path::is_dir)
            && !file.try_exists()?
            && fs::symlink_metadata(file).is_err(),
        "{}",
        tr!("computer.exchange_bad_file_location")
    );
    let name = file
        .file_name()
        .and_then(|s| s.to_str())
        .context(tr!("computer.exchange_bad_file_name"))?;
    ensure!(
        name.len() <= 128
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            && !name.contains("..")
            && name.matches('.').count() == 1
            && matches!(
                file.extension().and_then(|e| e.to_str()),
                Some("fbx" | "obj" | "usd" | "glb")
            ),
        "{}",
        tr!("computer.exchange_bad_file_ext")
    );
    let text = file
        .to_str()
        .context(tr!("computer.exchange_bad_file_path"))?;
    ensure!(
        !text.starts_with(r"\\")
            && !text.starts_with("//")
            && !text.chars().any(char::is_control)
            && text.len() < 240,
        "{}",
        tr!("computer.exchange_local_only")
    );
    Ok(())
}

pub(crate) fn configure(source: &str, destination: &str, file: &str, fixture: bool) -> Result<()> {
    ensure!(
        cfg!(windows) && !crate::host::local_only(),
        "{}",
        tr!("computer.exchange_require_windows")
    );
    for name in [source, destination] {
        decision::allowed_application(name)?;
    }
    ensure!(
        !source.eq_ignore_ascii_case(destination),
        "{}",
        tr!("computer.exchange_distinct_apps")
    );
    let file = PathBuf::from(file);
    check_file(&file)?;
    let gate = if fixture {
        std::env::var_os("DCC_BUDDY_RECORD_BARRIER").map(PathBuf::from)
    } else {
        None
    };
    if let Some(dir) = &gate {
        ensure!(
            dir.is_absolute() && dir.is_dir() && !dir.is_symlink(),
            "{}",
            tr!("computer.exchange_bad_recording_dir")
        );
    }
    POLICY
        .set(Policy {
            apps: [source.into(), destination.into()],
            programs: OnceCell::new(),
            file,
            gate,
        })
        .map_err(|_| anyhow::anyhow!("{}", tr!("computer.exchange_locked")))
}

pub(crate) fn enabled() -> bool {
    POLICY.get().is_some()
}

impl Policy {
    async fn programs(&self) -> Result<&[cua::ExchangeProgram; 2]> {
        self.programs
            .get_or_try_init(|| cua::exchange_programs(&self.apps))
            .await
    }
}

/// Resolve only the explicitly supplied pair during startup. No process is
/// launched, foregrounded or observed until an admitted voice task arrives.
pub(crate) async fn prepare_catalog() {
    if let Some(policy) = POLICY.get() {
        let _ = policy.programs().await;
    }
}
pub(crate) fn description() -> Option<String> {
    let p = POLICY.get()?;
    Some(tr!(
        "computer.exchange_description",
        src = p.apps[0],
        dst = p.apps[1],
        file = p.file.file_name()?.to_str()?
    ))
}

fn app_base(label: &str) -> &str {
    label.split_whitespace().next().unwrap_or("")
}

fn validate_request(apps: &[String; 2], text: &str, dest: &Destination) -> Result<()> {
    let words = crate::intent::normalize(text);
    let first = crate::intent::normalize(app_base(&apps[0]));
    let second = crate::intent::normalize(app_base(&apps[1]));
    let from = words
        .find(&first)
        .context(tr!("computer.exchange_source_missing"))?;
    let to = words
        .rfind(&second)
        .context(tr!("computer.exchange_source_missing"))?;
    ensure!(
        !first.is_empty()
            && !second.is_empty()
            && first != second
            && from < to
            && dest.launch
            && dest.ask.is_empty()
            && dest.edit.is_none()
            && dest.controls.is_empty()
            && [first.as_str(), crate::intent::normalize(&apps[0]).as_str()]
                .contains(&decision::process(&dest.app).as_str())
            && ["导出", "传到", "转到", "export", "transfer"] // i18n-allow
                .iter()
                .any(|k| words.contains(k))
            && ![
                "不要打开", // i18n-allow
                "不要导出", // i18n-allow
                "不能导出", // i18n-allow
                "别导出",   // i18n-allow
                "donotexport",
                "?",
                "？" // i18n-allow
            ]
            .iter()
            .any(|k| words.contains(k)),
        "{}",
        tr!("computer.exchange_not_confirmed")
    );
    Ok(())
}

fn is_dialog(title: &str) -> bool {
    let s = title.to_lowercase();
    [
        "export",
        "import",
        "file view",
        "file browser",
        "导出",     // i18n-allow
        "导入",     // i18n-allow
        "文件浏览", // i18n-allow
        "文件视图", // i18n-allow
    ]
    .iter()
    .any(|k| s.contains(k))
}

fn file_ready(file: &Path) -> bool {
    fs::symlink_metadata(file).is_ok_and(|m| m.is_file() && m.len() > 64)
}

fn successor<'a>(old: &Target, windows: &'a [Target], before_input: bool) -> Option<&'a Target> {
    let [only] = windows else { return None };
    (before_input
        && old.pid == only.pid
        && old.app_name == only.app_name
        && old.class_name == only.class_name
        && old.window_id != only.window_id
        && only.owner_window_id.unwrap_or_default() == 0
        && !is_dialog(&only.title)
        && only
            .bounds
            .as_ref()
            .is_some_and(|b| b.width >= 720 && b.height >= 500))
    .then_some(only)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Export,
    Import,
}

pub(super) struct Stage {
    policy: &'static Policy,
    source: Target,
    direction: Direction,
    seen: HashSet<u64>,
    location_used: bool,
}
impl Stage {
    pub(super) fn source_editor(&self, target: &Target) -> bool {
        self.direction == Direction::Export
            && target.pid == self.source.pid
            && target.window_id == self.source.window_id
            && target.app_name == self.source.app_name
            && !is_dialog(&target.title)
    }
    pub(super) async fn bind(
        &mut self,
        t: &Target,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
    ) -> Result<()> {
        ensure!(
            t.pid == self.source.pid && t.app_name == self.source.app_name && t.window_id != 0,
            "{}",
            tr!("computer.exchange_window_not_owned")
        );
        running(mode)?;
        let binding = format!(
            "provider=dcc-cua runtime={} pid={} hwnd={}",
            cua::VERSION,
            t.pid,
            t.window_id
        );
        emit(
            json!({"op":"computer_bound","binding":binding,"name":t.app_name,"pid":t.pid,"window":t.window_id,"bounds":t.bounds}),
        );
        if self.seen.insert(t.window_id)
            && let Some(dir) = &self.policy.gate
        {
            // The fixture recorder can begin only after the exact HWND exists.
            // This barrier confers no input authority and cannot change the binding.
            let nonce = Uuid::new_v4().simple().to_string();
            let request = dir.join(format!("window-{nonce}.json"));
            let ack = dir.join(format!("recording-{nonce}.ready"));
            fs::write(
                request,
                serde_json::to_vec(
                    &json!({"id":nonce,"provider":"dcc-cua","runtime":cua::VERSION,
                "pid":t.pid,"hwnd":t.window_id,"app":t.app_name,"is_dialog":self.source.window_id!=t.window_id}),
                )?,
            )?;
            timing::mark("recorder_wait");
            status(emit, &tr!("computer.exchange_waiting_record"));
            let clock = Instant::now();
            while clock.elapsed() < Duration::from_secs(240) {
                running(mode)?;
                if fs::read_to_string(&ack).is_ok_and(|v| v.trim() == binding) {
                    timing::mark("recorder_ready");
                    return Ok(());
                }
                sleep(Duration::from_millis(150)).await;
            }
            bail!("{}", tr!("computer.exchange_recording_not_ready"))
        }
        Ok(())
    }
    fn can_follow(&self, t: &Target, current: u64) -> bool {
        t.pid == self.source.pid
            && t.app_name == self.source.app_name
            && (t.window_id == self.source.window_id
                || (is_dialog(&t.title)
                    && t.owner_window_id
                        .is_some_and(|v| v != 0 && (v == current || v == self.source.window_id))))
    }
    pub(super) async fn follow(
        &mut self,
        lease: &mut Lease,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        before_input: bool,
    ) -> Result<bool> {
        running(mode)?;
        if let Ok(state) = lease.call("get_window_state", json!({})).await
            && state["state"]["exists"] == true
            && state["state"]["foreground"] == true
        {
            return Ok(false);
        }
        let mut next = None;
        for _ in 0..4 {
            running(mode)?;
            let windows = cua::for_process(self.source.pid).await?;
            if let Some(t) = successor(&self.source, &windows, before_input) {
                next = Some(t.clone());
                self.source = t.clone();
                timing::mark("exchange_startup_rebound");
                break;
            }
            if let Some(candidate) = windows.into_iter().find(|t| t.is_foreground) {
                ensure!(
                    self.can_follow(&candidate, lease.target.window_id),
                    "{}",
                    tr!("computer.exchange_outside_scope")
                );
                next = Some(candidate);
                break;
            }
            sleep(Duration::from_millis(140)).await;
        }
        let t = next.ok_or_else(cua::FocusLeft::default)?;
        if t.window_id == lease.target.window_id {
            return Ok(false);
        }
        lease.stop().await?;
        self.bind(&t, mode, emit).await?;
        running(mode)?;
        *lease = Lease::start(t, Scope::Computer).await?;
        if before_input
            && lease.call("get_window_state", json!({})).await?["state"]["foreground"] != true
        {
            running(mode)?;
            lease
                .call("change_window_state", json!({"operation":"activate"}))
                .await?;
        }
        lease.start_feed().await?;
        timing::mark("exchange_window_changed");
        Ok(true)
    }
    pub(super) fn instruct(&self, prompt: &mut String, t: &Target) -> Result<()> {
        if self.source_editor(t) {
            prompt.push_str(r#"
For repeated object placement prefer the visible toolbar and adjacent number fields. After creating one object, place it before creating another. For 2-4 consecutive visible numeric inputs in Tab order use ONE `R nums "label"=0->2.5 "next"=0->-3 "purpose"` with finite JSON numbers. Copy actual labels in the screenshot language. The host verifies field names, original values and focus, enters numbers and reads back the whole group. Do not use this in a dialog or on a command line."#);
        }
        let stage = match self.direction {
            Direction::Export => {
                "SOURCE. Do ALL requested creation work first in this new scene. Verify count and placement visually, then export only the requested geometry. Use the app's normal file UI. Never overwrite. Once the file is ready and the source result verified, return done for this stage. The host handles the next application."
            }
            Direction::Import => {
                "DESTINATION. The source has already exported the new file. Import that file using the UI. Do not recreate the work or alter unrelated objects. Frame the imported selection, verify all requested objects and their arrangement in the visible scene and outliner. Return done only when verified."
            }
        };
        let name = self
            .policy
            .file
            .file_name()
            .and_then(|v| v.to_str())
            .context(tr!("computer.exchange_bad_file_name"))?;
        prompt.push_str(&format!("\nScoped transfer stage: {stage}\nFile name: {name}. File present: {}. Current surface: {}. Only the host can switch applications. One ordinary export of this new file and importing it into the fresh destination are authorized routine actions. No permission to save over any file, delete user data or run scripts. Avoid set_field. Use the normal shelf, keyboard, fields, and pointer. Use only short, single-line numeric values for transforms. On a file picker, focus its filename field (select all its existing text when necessary), and request `R path full \"purpose\"` to enter the assigned absolute file path. For a separate directory or filename box use `folder` or `name`. Do not invent any other path. For a format search field you can type the file's format name. Do not type commands. If the next app is mentioned in the goal, this stage still belongs to the current app.",file_ready(&self.policy.file),if t.window_id==self.source.window_id {"application"} else {"file dialog"}));
        Ok(())
    }
    pub(super) fn path_input(&mut self, part: PathPart, target: &Target) -> Result<Value> {
        ensure!(
            self.source.pid == target.pid
                && is_dialog(&target.title)
                && self.source.window_id != target.window_id,
            "{}",
            tr!("computer.exchange_dialog_only")
        );
        let path = &self.policy.file;
        match self.direction {
            Direction::Export => check_file(path)?,
            Direction::Import => {
                ensure!(
                    file_ready(path),
                    "{}",
                    tr!("computer.exchange_file_missing")
                )
            }
        }
        let text = match part {
            PathPart::Full => path.to_str(),
            PathPart::Folder => path.parent().and_then(|p| p.to_str()),
            PathPart::Name => path.file_name().and_then(|n| n.to_str()),
        }
        .context(tr!("computer.exchange_bad_format_path"))?
        .replace('\\', "/");
        Ok(
            json!({"action":"type","text":text,"input_kind":"raw_input","delivery_mode":"foreground","intent":"Enter the user-scoped local exchange path into this file dialog"}),
        )
    }
    pub(super) fn note_location(&mut self) {
        self.location_used = true;
    }
    pub(super) fn format_filter(&self, text: &str) -> bool {
        self.policy
            .file
            .extension()
            .is_some_and(|v| v.eq_ignore_ascii_case(text))
    }
}

fn looks_like_startup_window(app: &str, target: &Target) -> bool {
    // Some toolkits reuse the same native class for a splash window and
    // the editor. A bare hyphenated product/version caption can postpone
    // admission, never authorize a different application or window.
    let title = target.title.trim();
    let folded = |s: &str| crate::intent::normalize(&s.replace('-', " "));
    target.class_name.to_lowercase().contains("splash")
        || (title.contains('-')
            && title.chars().any(|c| c.is_ascii_digit())
            && !title.eq_ignore_ascii_case(app)
            && folded(title) == folded(app))
}

async fn new_window(
    app: &str,
    program: &cua::ExchangeProgram,
    mode: &mut watch::Receiver<Mode>,
    emit: &Emit,
) -> Result<Target> {
    running(mode)?;
    status(emit, &tr!("computer.exchange_opening", app = app));
    let pid = cua::launch_exchange(program).await?;
    timing::mark("exchange_launch_accepted");
    let clock = Instant::now();
    let mut stable = None;
    let mut startup = false;
    while clock.elapsed() < Duration::from_secs(150) {
        running(mode)?;
        let windows = cua::for_process(pid).await?;
        let mut eligible = windows.into_iter().filter(|t| {
            t.owner_window_id.unwrap_or_default() == 0
                && t.bounds
                    .as_ref()
                    .is_some_and(|b| b.width >= 720 && b.height >= 500)
                && decision::process(&t.app_name) == decision::process(app_base(app))
                && !looks_like_startup_window(app, t)
        });
        if let Some(t) = eligible.next()
            && eligible.next().is_none()
        {
            if stable == Some(t.window_id) {
                timing::mark("exchange_window_found");
                return Ok(t);
            }
            stable = Some(t.window_id);
        } else {
            if !startup {
                timing::mark("exchange_waiting_for_editor");
                startup = true;
            }
            stable = None;
        }
        tokio::select! {
            _ = mode.changed() => bail!("{}", tr!("computer.exchange_stop_wait")),
            _ = sleep(Duration::from_millis(if stable.is_some() { 160 } else { 450 })) => {}
        }
    }
    bail!("{}", tr!("computer.exchange_new_window_unverified"))
}

pub(crate) async fn run(
    goal: Goal,
    routing: Routing,
    agent: &Conversation,
    updates: Updates,
    mode: &mut watch::Receiver<Mode>,
    emit: &Emit,
) -> Result<Outcome> {
    let policy = POLICY
        .get()
        .context(tr!("computer.exchange_not_authorized"))?;
    ensure!(
        routing.only.is_none() && !crate::host::local_only() && agent.host.desktop.is_none(),
        "{}",
        tr!("computer.exchange_single_instance")
    );
    let Goal::VisualCall { text, route } = goal else {
        bail!("{}", tr!("computer.exchange_require_live"))
    };
    let dest: Destination = parse(&route)?;
    validate_request(&policy.apps, &text, &dest)?;
    check_file(&policy.file)?;
    ensure!(
        !CLAIMED.swap(true, Ordering::AcqRel),
        "{}",
        tr!("computer.exchange_already_used")
    );
    let mut turn = Turn {
        agent,
        emit,
        mode,
        updates,
        audio: false,
        opening_wave: None,
        input_attempted: false,
        focus_recoveries: 0,
        observe_only: false,
        goal: text,
        exchange: None,
        parent_targets: Vec::new(),
    };
    let mut total = 0;
    let mut report = Vec::new();
    let programs = tokio::select! {
        biased;
        _ = turn.mode.changed() => bail!("{}", tr!("computer.exchange_stop_before_launch")),
        resolved = policy.programs() => resolved?,
    };
    for (i, app) in policy.apps.iter().enumerate() {
        turn.updates.wait(turn.mode).await?;
        ensure!(
            !turn.updates.merge(&mut turn.goal),
            "{}",
            tr!("computer.exchange_goal_changed")
        );
        let target = new_window(app, &programs[i], turn.mode, emit).await?;
        turn.input_attempted = false;
        let mut stage = Stage {
            policy,
            source: target.clone(),
            direction: if i == 0 {
                Direction::Export
            } else {
                Direction::Import
            },
            seen: HashSet::new(),
            location_used: false,
        };
        stage.bind(&target, turn.mode, emit).await?;
        let windows = cua::for_process(target.pid).await?;
        if let Some(next) = successor(&target, &windows, true) {
            stage.source = next.clone();
            stage.bind(next, turn.mode, emit).await?;
            timing::mark("exchange_startup_rebound");
        }
        running(turn.mode)?;
        let mut lease = Lease::start(stage.source.clone(), Scope::Computer).await?;
        turn.exchange = Some(stage);
        let mut actions = 0;
        let result = run_editor(&mut turn, &mut lease, &mut actions).await;
        let target = lease.target.clone();
        lease.stop().await?;
        let (message, verified) = result?;
        total += actions;
        if !verified {
            return Ok(Outcome {
                target,
                message,
                observed: false,
                actions: total,
            });
        }
        ensure!(
            turn.exchange
                .as_ref()
                .is_some_and(|stage| stage.location_used)
                && file_ready(&policy.file),
            "{}",
            tr!("computer.exchange_file_unverified")
        );
        report.push(message);
        timing::mark(if i == 0 {
            "exchange_export_checked"
        } else {
            "exchange_import_checked"
        });
        if i == 1 {
            ensure!(
                turn.updates.seal_if_idle(),
                "{}",
                tr!("computer.exchange_task_updated")
            );
            return Ok(Outcome {
                target,
                message: report.join(" · "),
                observed: true,
                actions: total,
            });
        }
    }
    bail!("{}", tr!("computer.exchange_import_incomplete"))
}

async fn run_editor(
    turn: &mut Turn<'_>,
    lease: &mut Lease,
    actions: &mut usize,
) -> Result<(String, bool)> {
    let mut resumed = false;
    let started = Instant::now();
    loop {
        let result = turn.work(lease, actions, resumed).await;
        let Err(error) = &result else { return result };
        if !error.is::<cua::FocusLeft>()
            || *actions == 0
            || started.elapsed() > Duration::from_secs(1200)
            || !turn
                .exchange
                .as_ref()
                .is_some_and(|s| s.source_editor(&lease.target) && !s.location_used)
        {
            return result;
        }
        running(turn.mode)?;
        let exact = Some((lease.target.pid, lease.target.window_id));
        let before = cua::matching_windows(exact)
            .await?
            .pop()
            .context(tr!("computer.exchange_original_closed"))?;
        ensure!(
            before.app_name == lease.target.app_name
                && before.class_name == lease.target.class_name
                && before.owner_window_id.unwrap_or_default() == 0
                && !is_dialog(&before.title),
            "{}",
            tr!("computer.exchange_window_changed")
        );
        turn.updates.review.request(turn.mode, turn.emit).await?;
        ensure!(
            !turn.updates.merge(&mut turn.goal),
            "{}",
            tr!("computer.exchange_goal_changed_no_reuse")
        );
        let current = cua::matching_windows(exact)
            .await?
            .pop()
            .context(tr!("computer.exchange_original_closed"))?;
        ensure!(
            before.same_window(&current)
                && before.bounds == current.bounds
                && current.owner_window_id.unwrap_or_default() == 0,
            "{}",
            tr!("computer.exchange_window_content_changed")
        );
        running(turn.mode)?;
        // Keep the original live lease. This path cannot start a replacement
        // process, substitute a different window, or replay the pending input.
        let state = lease.call("get_window_state", json!({})).await?;
        ensure!(
            state["state"]["exists"] == true && state["state"]["minimized"] != true,
            "{}",
            tr!("computer.exchange_window_unavailable")
        );
        ensure!(
            !turn.updates.merge(&mut turn.goal),
            "{}",
            tr!("computer.exchange_goal_changed_no_reuse")
        );
        resumed = true;
        timing::mark("focus_resume_replan");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splash_caption_cannot_be_mistaken_for_the_document_window() {
        let mut window: Target = serde_json::from_value(json!({"pid":2,"window_id":11,"app_name":"Studio.exe","class_name":"QtWindow","title":"Studio-2025"})).unwrap();
        assert!(looks_like_startup_window("Studio 2025", &window));
        window.title = "Untitled - Studio 2025".into();
        assert!(!looks_like_startup_window("Studio 2025", &window));
        window.title = "Studio 2025".into();
        assert!(!looks_like_startup_window("Studio 2025", &window));
        window.class_name = "WindowSplashScreen".into();
        assert!(looks_like_startup_window("Studio 2025", &window));
    }
    #[test]
    fn startup_successor_must_be_the_only_new_root_before_any_input() {
        let old:Target=serde_json::from_value(json!({"pid":11,"window_id":1,"app_name":"Tool.exe","class_name":"Qt","title":"Tool","bounds":{"width":1000,"height":680}})).unwrap();
        let new = Target {
            window_id: 2,
            ..old.clone()
        };
        assert!(successor(&old, std::slice::from_ref(&new), true).is_some());
        assert!(successor(&old, std::slice::from_ref(&new), false).is_none());
        assert!(successor(&old, &[new.clone(), old.clone()], true).is_none());
        assert!(
            successor(
                &old,
                &[Target {
                    pid: 12,
                    ..new.clone()
                }],
                true
            )
            .is_none()
        );
        assert!(
            successor(
                &old,
                &[Target {
                    owner_window_id: Some(1),
                    ..new
                }],
                true
            )
            .is_none()
        );
    }
    #[test]
    fn a_transfer_is_tied_to_both_named_apps_and_the_full_request() {
        let apps = ["AppOne 3".into(), "AppTwo 5".into()];
        let route: Destination = parse(r#"{"app":"AppOne","launch":true,"goal":"same"}"#).unwrap();
        assert!(validate_request(&apps, "打开 AppOne 创建十个对象并导出到 AppTwo", &route).is_ok());
        for text in [
            "打开 AppOne",
            "打开 AppOne 不要导出到 AppTwo",
            "打开 AppTwo 导出到 AppOne",
            "AppOne 导出到 AppTwo？",
        ] {
            assert!(validate_request(&apps, text, &route).is_err());
        }
        assert!(
            serde_json::from_str::<super::super::Step>(
                r#"{"action":"exchange_path","part":"full","file":"other"}"#
            )
            .is_err()
        );
    }
}
