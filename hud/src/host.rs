//! Standalone startup uses CueMesh's documented owned-service endpoint record.
//! Desktop supplies its loopback port, session and model options through a private pipe.
use anyhow::{Context, Result, bail, ensure};
use dcc_skydive::cuemesh::{Client, checked_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Mutex, time::sleep};
use uuid::Uuid;

mod voice_profile;

pub fn local_only() -> bool {
    std::env::var("DCC_BUDDY_LOCAL_ONLY").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Choice {
    pub agent: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub tier: String,
}
impl Choice {
    pub fn initial() -> Self {
        let from = |k: &str| std::env::var(k).unwrap_or_default();
        Self {
            agent: std::env::var("DCC_BUDDY_AGENT")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "codex".into()),
            model: from("DCC_BUDDY_MODEL"),
            effort: from("DCC_BUDDY_EFFORT"),
            tier: from("DCC_BUDDY_TIER"),
        }
    }
    pub fn run_options(&self) -> Value {
        let mut opts = json!({"permission_mode":"read-only"});
        // Generic ACP model selection is acknowledged by the session options
        // endpoint. CueMesh rejects model/effort in generic run options.
        if crate::helium::selected(self) {
            return opts;
        }
        for (key, val) in [
            ("model", &self.model),
            ("effort", &self.effort),
            ("tier", &self.tier),
        ] {
            if !val.is_empty() {
                opts[key] = json!(val)
            }
        }
        opts
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desktop {
    pub version: u8,
    pub port: u16,
    pub choice: Choice,
    pub session: Option<String>,
    pub models: Vec<Model>,
    pub listen: bool,
    #[serde(default, rename = "dccTarget")]
    pub dcc_target: Option<DesktopTarget>,
    #[serde(skip)]
    pub window: Option<crate::cua::Binding>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopTarget {
    app: String,
    instance_id: String,
    pid: u32,
}

#[derive(Serialize, Deserialize)]
pub struct Model {
    pub(crate) value: String,
    pub(crate) label: String,
}
/// Only public catalog fields are deserialized. Do not open credential or config files.
fn load_model_catalog_file(path: &std::path::Path) -> Vec<Model> {
    #[derive(Deserialize)]
    struct Cache {
        models: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        slug: String,
        #[serde(default)]
        display_name: String,
        #[serde(default)]
        visibility: String,
    }
    let Ok(file) = std::fs::File::open(path) else {
        return vec![];
    };
    use std::io::Read;
    let Ok(cache) = serde_json::from_reader::<_, Cache>(file.take(8 * 1024 * 1024)) else {
        return vec![];
    };
    cache
        .models
        .into_iter()
        .filter(|m| {
            (m.visibility.is_empty() || m.visibility == "list")
                && !m.slug.is_empty()
                && m.slug.len() <= 200
        })
        .take(128)
        .map(|m| Model {
            label: if m.display_name.is_empty() {
                m.slug.clone()
            } else {
                m.display_name
            },
            value: m.slug,
        })
        .collect()
}

pub(crate) fn local_models() -> Vec<Model> {
    let Some(home) = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|s| PathBuf::from(s).join(".codex"))
        })
    else {
        return vec![];
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Prefer custom/gateway desktop catalog (e.g. magpie-desktop-models.json)
    // alongside Codex's default models_cache.json, deduplicating by slug.
    for filename in ["magpie-desktop-models.json", "models_cache.json"] {
        for model in load_model_catalog_file(&home.join(filename)) {
            if seen.insert(model.value.clone()) {
                out.push(model);
            }
        }
    }
    out
}

impl Desktop {
    /// Resolve an *already selected* Desktop instance before starting voice.
    /// An unbound Computer Use session never needs a host plugin or registry.
    pub async fn scoped(mut self) -> Result<Self> {
        if let Some(target) = &self.dcc_target {
            ensure!(
                !local_only() && self.session.is_some() && target.pid != 0,
                "{}",
                tr!("planner.host.desktop_needs_session")
            );
            let client = Client::hosted_loopback(self.port)?;
            let data = client.get("/api/v1/dcc/instances").await?;
            ensure!(
                crate::live_call::one_instance(&data, target.pid)? == serde_json::to_value(target)?,
                "{}",
                tr!("planner.host.desktop_changed")
            );
            let windows = crate::cua::for_process(target.pid).await?;
            let [window] = windows.as_slice() else {
                bail!("{}", tr!("planner.host.desktop_window_ambiguous"));
            };
            self.window = Some((target.pid, window.window_id));
        }
        Ok(self)
    }
    pub fn same_scope(&self, other: &Self) -> bool {
        self.session == other.session
            && self.port == other.port
            && self.dcc_target == other.dcc_target
            && self.window == other.window
    }
    pub fn read() -> Result<Self> {
        use std::io::{BufRead, Read};
        let mut line = String::new();
        std::io::stdin().lock().take(65536).read_line(&mut line)?;
        let d: Self = serde_json::from_str(&line)?;
        ensure!(
            d.version == 1 && d.port > 0 && d.models.len() <= 256,
            "{}",
            tr!("planner.host.desktop_args_invalid")
        );
        checked_id(&d.choice.agent)?;
        if let Some(id) = &d.session {
            checked_id(id)?;
        }
        Ok(d)
    }
}

#[derive(Default, Clone)]
pub struct Host {
    client: Arc<Mutex<Option<Client>>>,
    voice_client: Arc<Mutex<Option<Client>>>,
    pub desktop: Option<Arc<Desktop>>,
}
impl Host {
    /// Only a new standalone Codex Computer Use session can select the
    /// narrow profile. Desktop, existing sessions and external services
    /// keep the endpoint and settings that authorized the conversation.
    pub async fn start_conversation(&self, choice: &Choice, computer: bool) -> Result<Client> {
        ensure!(!local_only(), "{}", tr!("planner.host.local_only"));
        let explicit = [
            "CUEMESH_API_URL",
            "CUEMESH_TOKEN",
            "DCC_BUDDY_SESSION",
            "CUEMESH_DIR",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some());
        if !voice_profile::eligible(&choice.agent, computer, self.desktop.is_some(), explicit)
            || !voice_profile::unconfigured(&service_home()?)
        {
            return self.connect().await;
        }
        let mut primary = self.voice_client.lock().await;
        if let Some(c) = primary.as_ref() {
            return Ok(c.clone());
        }
        let c = owned(true).await?;
        *primary = Some(c.clone());
        Ok(c)
    }
    pub async fn connect(&self) -> Result<Client> {
        ensure!(!local_only(), "{}", tr!("planner.host.local_only"));
        let mut guard = self.client.lock().await;
        if let Some(client) = guard.as_ref() {
            return Ok(client.clone());
        }
        let client = if let Some(d) = &self.desktop {
            Client::hosted_loopback(d.port)?
        } else {
            match std::env::var("CUEMESH_API_URL") {
                Ok(url) => {
                    let token = std::env::var("CUEMESH_TOKEN")
                        .context(tr!("planner.host.missing_shared_auth"))?;
                    Client::new(url, token)?
                }
                Err(_) if std::env::var_os("CUEMESH_TOKEN").is_some() => {
                    Client::new("http://127.0.0.1:7474", std::env::var("CUEMESH_TOKEN")?)?
                }
                Err(_) => owned(false).await?,
            }
        };
        ensure!(
            client.is_loopback(),
            "{}",
            tr!("planner.host.loopback_only")
        );
        client.handshake().await?;
        *guard = Some(client.clone());
        Ok(client)
    }
    pub async fn catalog(&self, chosen: &Choice) -> Result<Value> {
        use crate::helium;
        let c = self.connect().await?;
        let id = checked_id(&chosen.agent)?;
        let url = format!(
            "/api/v1/agents/{}/run-options",
            if helium::selected(chosen) {
                "codex"
            } else {
                id
            }
        );
        let (r, o, agents) = tokio::try_join!(
            c.get::<Value>("/api/v1/runtimes"),
            c.get::<Value>(&url),
            c.get::<Value>("/api/v1/agents")
        )?;
        let capabilities = c.get::<Value>("/api/v1/capabilities").await.ok();
        let slots = r["runtimes"]
            .as_array()
            .context(tr!("planner.host.missing_runtimes"))?;
        let mut runtimes: Vec<_> = slots
            .iter()
            .filter_map(|entry| {
                let agent = checked_id(entry["agent_id"].as_str()?).ok()?;
                let status = availability(&agents, agent);
                Some(json!({"id":agent,"name":entry["name"],"provider":entry["provider"],"status":status}))
            })
            .collect();
        if let Some(discovered) = agents["agents"].as_array() {
            for item in discovered {
                let Some(raw_id) = item["id"].as_str() else {
                    continue;
                };
                let Ok(agent) = checked_id(raw_id) else {
                    continue;
                };
                if agent == helium::AGENT || runtimes.iter().any(|r| r["id"] == agent) {
                    continue;
                };
                let status = availability(&agents, agent);
                if status == Availability::Unavailable && agent != chosen.agent {
                    continue;
                }
                let is_local = matches!(agent, "ollama" | "lm-studio" | "vllm" | "llama-cpp")
                    || item["provider"]
                        .as_str()
                        .is_some_and(|p| p.eq_ignore_ascii_case("local"));
                runtimes.push(json!({
                    "id": agent,
                    "name": item["name"].as_str().unwrap_or(agent),
                    "provider": item["provider"],
                    "status": status,
                    "local": is_local,
                }));
            }
        }
        runtimes.retain(|v| v["id"] != helium::AGENT);
        runtimes.push(json!({"id":helium::AGENT,"name":"Antigravity · Gemini Helium","status":if helium::installed(){"ready"}else{"unavailable"}}));
        if helium::selected(chosen) {
            return Ok(json!({"op":"catalog","runtimes":runtimes,
                "models":[{"value":helium::MODEL,"label":"Gemini Helium","provider":"Antigravity"}],
                "efforts":helium::LEVELS,"tiers":[],"choice":chosen}));
        }
        let mut models = vec![json!({"value":"","label":tr!("planner.host.default_model")})];
        // CueMesh owns model discovery for every frontend. Prefer its unified
        // catalog so this picker matches the desktop app exactly; older CueMesh
        // builds without the endpoint fall back to the per-source merge below.
        let unified = c
            .get::<Value>(&format!("/api/v1/models/catalog?agent={id}"))
            .await
            .ok()
            .filter(|u| u["models"].as_array().is_some_and(|m| !m.is_empty()));
        if let Some(u) = &unified {
            merge_unified_models(&mut models, u, id);
        }
        if let Some(desktop) = &self.desktop
            && desktop.choice.agent == chosen.agent
        {
            for model in &desktop.models {
                if !model.value.is_empty() && model.value != "default" && model.value.len() <= 200 {
                    models.push(json!({"value":model.value,"label":model.label,"provider":id}));
                }
            }
        }
        if self.desktop.is_none() && id == "codex" {
            for item in local_models() {
                if !models.iter().any(|m| m["value"] == item.value) {
                    models.push(json!({"value":item.value,"label":item.label,"provider":id}));
                }
            }
        }
        for item in o["models"].as_array().into_iter().flatten() {
            let Some(value) = item.as_str().or_else(|| item["value"].as_str()) else {
                continue;
            };
            if value.is_empty() || value.len() > 200 || models.iter().any(|m| m["value"] == value) {
                continue;
            }
            let label = item["label"]
                .as_str()
                .or_else(|| o["model_labels"][value].as_str())
                .unwrap_or(value);
            models.push(json!({"value":value,"label":label,"provider":id}));
        }
        if !chosen.model.is_empty() && !models.iter().any(|m| m["value"] == chosen.model) {
            models.push(json!({"value":chosen.model,"label":chosen.model,"provider":id}));
        }
        let pick = |key: &str| -> Value {
            let from_options = &o[key];
            if from_options.as_array().is_some_and(|a| !a.is_empty()) {
                return from_options.clone();
            }
            unified
                .as_ref()
                .map(|u| u[key].clone())
                .unwrap_or(Value::Null)
        };
        Ok(json!({
            "op": "catalog",
            "runtimes": runtimes,
            "models": models,
            "efforts": pick("efforts"),
            "tiers": pick("tiers"),
            "choice": chosen,
            "capabilities": capabilities,
            "catalog_source": if unified.is_some() { "cuemesh_catalog" } else { "run_options" },
        }))
    }
}

/// Append CueMesh unified-catalog models (deduplicated by value), tagging
/// vision-capable entries the same way the picker already renders them.
fn merge_unified_models(models: &mut Vec<Value>, unified: &Value, provider: &str) {
    for item in unified["models"].as_array().into_iter().flatten() {
        let Some(value) = item["value"].as_str().or_else(|| item.as_str()) else {
            continue;
        };
        if value.is_empty() || value.len() > 200 || models.iter().any(|m| m["value"] == value) {
            continue;
        }
        let base = item["label"]
            .as_str()
            .filter(|l| !l.is_empty())
            .unwrap_or(value);
        let vision_tag = tr!("planner.host.vision_tag");
        let label = if item["vision"] == true
            && !base.contains(&vision_tag)
            && !base.contains("[视觉]" /* i18n-allow */)
        {
            format!("{base} {vision_tag}")
        } else {
            base.to_owned()
        };
        models.push(json!({
            "value": value,
            "label": label,
            "provider": item["provider"].as_str().unwrap_or(provider),
            "source": item["source"],
        }));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Ready,
    Checking,
    Unavailable,
}

fn availability(agents: &Value, id: &str) -> Availability {
    let item = agents["agents"]
        .as_array()
        .and_then(|list| list.iter().find(|item| item["id"] == id));
    match item {
        Some(a) if a["can_chat"] == false => Availability::Unavailable,
        // A cached positive result stays usable while a background refresh runs.
        Some(a) if a["available"] == true => Availability::Ready,
        Some(a) if a["available_pending"] == true => Availability::Checking,
        None if agents["discovery_pending"] == true => Availability::Checking,
        _ => Availability::Unavailable,
    }
}

/// Only poll the read-only discovery endpoint. Session creation is never retried.
pub async fn wait_for_agent(c: &Client, id: &str, emit: &crate::Emit) -> Result<()> {
    checked_id(id)?;
    let mut first = true;
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let agents: Value = c.get("/api/v1/agents").await?;
            match availability(&agents, id) {
                Availability::Ready => return Ok(()),
                Availability::Unavailable => {
                    bail!("{}", tr!("planner.host.agent_unavailable", id = id))
                }
                Availability::Checking => {
                    if first {
                        emit(json!({"op":"status","message":tr!("planner.host.connecting_agent", id = id)}));
                        first = false;
                    }
                    sleep(Duration::from_millis(300)).await;
                }
            }
        }
    })
    .await
    .context(tr!("planner.host.agent_starting"))?
}

pub fn verify_bundle() -> Result<PathBuf> {
    let name = if cfg!(windows) {
        "cuemesh.exe"
    } else {
        "cuemesh"
    };
    let hash =
        option_env!("DCC_BUDDY_CUEMESH_SHA256").context(tr!("planner.host.cuemesh_unpinned"))?;
    crate::cua::verified_exe(name, hash)
}

#[cfg(target_os = "linux")]
pub(crate) fn xdg_home(variable: &str, fallback: &str) -> Result<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(fallback))
        })
        .context(tr!("planner.host.linux_home_missing"))
}
fn service_home() -> Result<PathBuf> {
    #[cfg(windows)]
    let home = PathBuf::from(
        std::env::var_os("LOCALAPPDATA").context(tr!("planner.host.local_appdata_missing"))?,
    )
    .join("DccBuddy/Voice/CueMesh");
    #[cfg(target_os = "macos")]
    let home = PathBuf::from(std::env::var_os("HOME").context(tr!("planner.host.home_missing"))?)
        .join("Library/Application Support/DccBuddy/Voice/CueMesh");
    #[cfg(target_os = "linux")]
    let home = xdg_home("XDG_STATE_HOME", ".local/state")?.join("DccBuddy/Voice/CueMesh");
    Ok(home)
}
#[derive(Debug, PartialEq, Eq)]
struct EndpointHolder {
    pid: u32,
    owner_pid: Option<u32>,
    version: String,
}

fn read_endpoint_holder(home: &std::path::Path) -> Option<EndpointHolder> {
    let raw = std::fs::read(home.join("run/cuemesh.endpoint.json")).ok()?;
    let record: Value = serde_json::from_slice(&raw).ok()?;
    let pid = record["pid"].as_u64().and_then(|v| u32::try_from(v).ok())?;
    let owner_pid = record["owner_pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok());
    let version = record["version"].as_str().unwrap_or("unknown").to_owned();
    Some(EndpointHolder {
        pid,
        owner_pid,
        version,
    })
}

/// When a previous standalone DCC Buddy Voice instance was just retired, its
/// owned CueMesh child may still take a few hundred milliseconds to notice
/// `--owner-pid` exit and release `cuemesh.service.lock`. Wait cooperatively
/// while the previous owner is already gone before spawning our replacement.
async fn wait_for_retiring_cuemesh(home: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let self_pid = std::process::id();
    while Instant::now() < deadline {
        let Some(holder) = read_endpoint_holder(home) else {
            return;
        };
        if !crate::platform::process_alive(holder.pid) {
            return;
        }
        let owner_gone = holder
            .owner_pid
            .is_some_and(|op| op != self_pid && !crate::platform::process_alive(op));
        if !owner_gone {
            return;
        }
        sleep(Duration::from_millis(150)).await;
    }
}

async fn owned(native: bool) -> Result<Client> {
    let exe = verify_bundle()?;
    let mut home = service_home()?;
    let profile_dir = if native {
        home = home.join("native-voice");
        let profile = voice_profile::Profile::create(&home)?;
        crate::timing::mark("native_call_profile");
        Some(profile.dir)
    } else {
        None
    };

    wait_for_retiring_cuemesh(&home).await;

    let max_attempts = 3u32;
    for attempt in 1..=max_attempts {
        let mut command = crate::cua::child_process(exe.clone());
        command.arg("serve");
        if let Some(dir) = &profile_dir {
            command.arg("--dir").arg(dir);
        }
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let owner = std::process::id();
        let mut child = command
            .args([
                "--mode",
                "local",
                "--bind",
                "127.0.0.1:0",
                "--owner-pid",
                &owner.to_string(),
            ])
            .env("CUEMESH_HOME", &home)
            .env("CUEMESH_TOKEN", &token)
            .env_remove("CUEMESH_API_URL")
            .env_remove("CUEMESH_DIR")
            .env_remove("CUEMESH_DATABASE_URL")
            .kill_on_drop(true)
            .spawn()?;
        let now = Instant::now();
        let mut lock_retry = false;
        while now.elapsed() < Duration::from_secs(18) {
            if let Some(exit) = child.try_wait()? {
                if exit.code() == Some(75) && attempt < max_attempts {
                    let holder = read_endpoint_holder(&home);
                    let retrying_handoff = holder.as_ref().is_none_or(|h| {
                        !crate::platform::process_alive(h.pid)
                            || h.owner_pid.is_some_and(|op| {
                                op != owner && !crate::platform::process_alive(op)
                            })
                    });
                    if retrying_handoff {
                        crate::diag::record(
                            "cuemesh.lock_retry",
                            json!({"attempt": attempt, "exit": format!("{exit}")}),
                        );
                        sleep(Duration::from_millis(800)).await;
                        wait_for_retiring_cuemesh(&home).await;
                        lock_retry = true;
                        break;
                    }
                }
                let holder_hint = match read_endpoint_holder(&home) {
                    Some(h) if crate::platform::process_alive(h.pid) => {
                        crate::diag::record(
                            "cuemesh.lock_conflict",
                            json!({"pid": h.pid, "owner_pid": h.owner_pid, "version": h.version}),
                        );
                        match h.owner_pid {
                            Some(op) => tr!(
                                "planner.host.lock_held_by_owner",
                                version = h.version,
                                pid = h.pid,
                                owner_pid = op
                            ),
                            None => tr!(
                                "planner.host.lock_held_by_version",
                                version = h.version,
                                pid = h.pid
                            ),
                        }
                    }
                    _ => tr!("planner.host.lock_held_unknown"),
                };
                bail!(
                    "{}",
                    tr!(
                        "planner.host.cuemesh_start_failed",
                        exit = exit,
                        hint = holder_hint
                    )
                )
            }
            sleep(Duration::from_millis(100)).await;
            let Ok(buf) = std::fs::read(home.join("run/cuemesh.endpoint.json")) else {
                continue;
            };
            let Ok(record) = serde_json::from_slice::<Value>(&buf) else {
                continue;
            };
            if record["pid"] != child.id().unwrap_or(0) || record["owner_pid"] != owner {
                continue;
            }
            let endpoint: std::net::SocketAddr = record["bind"]
                .as_str()
                .context(tr!("planner.host.missing_local_addr"))?
                .parse()?;
            ensure!(
                endpoint.ip().is_loopback()
                    && record["token_required"] == true
                    && record["product"] == "CueMesh",
                "{}",
                tr!("planner.host.identity_mismatch")
            );
            let c = Client::new(format!("http://{endpoint}"), token)?;
            let status: Value = c.get("/api/v1/daemon/status").await?;
            let runtime = c.handshake().await?.runtime;
            ensure!(
                status["pid"] == record["pid"] && record["instance_id"] == runtime.instance_id,
                "{}",
                tr!("planner.host.instance_mismatch")
            );
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            return Ok(c);
        }
        if !lock_retry {
            bail!("{}", tr!("planner.host.cuemesh_timeout"));
        }
    }
    bail!("{}", tr!("planner.host.lock_handoff_timeout"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_catalog_models_are_deduplicated_and_vision_tagged() {
        let mut models = vec![
            json!({"value":"","label":"使用运行器默认模型"}),
            json!({"value":"sonnet","label":"Claude Sonnet"}),
        ];
        let unified = json!({"models":[
            {"value":"sonnet","label":"dup","vision":true,"source":"run_options"},
            {"value":"claude-opus-5-5","label":"Claude Opus 5.5","vision":true,"provider":"anthropic","source":"host_config"},
            {"value":"qwen3:8b","label":"","vision":false,"source":"local_service"},
            {"value":""}
        ]});
        merge_unified_models(&mut models, &unified, "claude-code");
        assert_eq!(models.len(), 4);
        assert_eq!(models[1]["label"], "Claude Sonnet");
        assert_eq!(
            models[2]["label"],
            format!("Claude Opus 5.5 {}", tr!("planner.host.vision_tag"))
        );
        assert_eq!(models[2]["provider"], "anthropic");
        assert_eq!(models[3]["label"], "qwen3:8b");
        assert_eq!(models[3]["provider"], "claude-code");
    }

    #[tokio::test]
    async fn catalog_keeps_runtime_defaults_and_explicit_dispatch_identity() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        // The runtime's supported catalog is not a frontend-selected default.
        // An explicit unsupported choice remains explicit for backend validation.
        for (advertised, choice) in [
            (
                vec!["gpt-6.1-terra", "new-runtime-model"],
                Choice {
                    agent: "codex".into(),
                    ..Default::default()
                },
            ),
            (
                vec!["other-model"],
                Choice {
                    agent: "codex".into(),
                    effort: "high".into(),
                    ..Default::default()
                },
            ),
            (
                vec![],
                Choice {
                    agent: "codex".into(),
                    ..Default::default()
                },
            ),
            (
                vec!["arbitrary-supported"],
                Choice {
                    agent: "another-runtime".into(),
                    model: "arbitrary-supported".into(),
                    effort: "medium".into(),
                    tier: "standard".into(),
                },
            ),
            (
                vec!["available-but-not-selected"],
                Choice {
                    agent: "another-runtime".into(),
                    model: "explicit-unlisted".into(),
                    ..Default::default()
                },
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let agent = choice.agent.clone();
            let offered = advertised.clone();
            let server = std::thread::spawn(move || {
                for _ in 0..5 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap().to_owned();
                    loop {
                        line.clear();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                    }
                    drop(reader);
                    let body = match path.as_str() {
                        "/api/v1/runtimes" => json!({"runtimes":[{"agent_id":agent,"name":"Fixture Runtime","provider":"fixture-provider"}]}),
                        "/api/v1/agents" => json!({"agents":[{"id":agent,"can_chat":true,"available":true}]}),
                        "/api/v1/capabilities" => json!({}),
                        p if p == format!("/api/v1/agents/{agent}/run-options") => json!({"models":offered,"efforts":["medium","high"],"tiers":["standard"]}),
                        p if p == format!("/api/v1/models/catalog?agent={agent}") => json!({"models":offered.iter().map(|name| json!({"value":name,"label":name,"provider":"fixture-provider"})).collect::<Vec<_>>() }),
                        _ => panic!("unexpected fixture route: {path}"),
                    }.to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            });
            let desktop = Desktop {
                version: 1,
                port,
                choice: choice.clone(),
                session: Some("fixture-session".into()),
                models: vec![],
                listen: false,
                dcc_target: None,
                window: None,
            };
            let host = Host {
                client: Arc::new(Mutex::new(Some(Client::hosted_loopback(port).unwrap()))),
                desktop: Some(Arc::new(desktop)),
                ..Default::default()
            };
            let catalog = host.catalog(&choice).await.unwrap();
            server.join().unwrap();
            assert_eq!(catalog["choice"], json!(choice));
            assert_eq!(catalog["models"][0]["value"], "");
            assert_eq!(catalog["runtimes"][0]["id"], choice.agent);
            assert_eq!(catalog["runtimes"][0]["provider"], "fixture-provider");
            for name in advertised {
                assert!(catalog["models"].as_array().unwrap().iter().any(|item| item["value"] == name && item["provider"] == "fixture-provider"));
            }
            let options = choice.run_options();
            for (key, value) in [
                ("model", &choice.model),
                ("effort", &choice.effort),
                ("tier", &choice.tier),
            ] {
                if value.is_empty() {
                    assert!(options.get(key).is_none());
                } else {
                    assert_eq!(options[key], *value);
                }
            }
        }
    }

    #[test]
    fn changing_desktop_target_can_never_reuse_an_old_window() {
        let make = |pid| {
            serde_json::from_value::<Desktop>(json!({
            "version":1, "port": 4500,"session":"test","choice":{"agent":"codex"},
            "models":[], "listen":false, "dccTarget":{"app":"test","instanceId":"instance","pid":pid}
        })).unwrap()
        };
        let first = make(10);
        assert!(first.same_scope(&make(10)));
        assert!(!first.same_scope(&make(12)));
        let mut replaced = make(10);
        replaced.window = Some((10, 42));
        assert!(!first.same_scope(&replaced));
        assert!(
            serde_json::from_value::<Desktop>(json!({
                "version":1,"port":4500,"choice":{"agent":"codex"},"models":[],"listen":false,
                "window":[100,42]
            }))
            .is_err()
        );
    }

    #[test]
    fn discovery_does_not_create_or_retry_a_session_while_unavailable() {
        use Availability::*;
        let mut agents = json!({"agents":[{"id":"codex","can_chat":true,"available":false,"available_pending":true}]});
        assert_eq!(availability(&agents, "codex"), Checking);
        agents["agents"][0]["available"] = json!(true);
        assert_eq!(availability(&agents, "codex"), Ready);
        agents["agents"][0]["can_chat"] = json!(false);
        assert_eq!(availability(&agents, "codex"), Unavailable);
        assert_eq!(availability(&agents, "unconfigured"), Unavailable);
    }

    #[test]
    fn model_catalog_loader_parses_gateway_and_hides_private_entries() {
        let dir = std::env::temp_dir().join(format!("dcc-buddy-models-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("magpie-desktop-models.json");
        std::fs::write(
            &file,
            r#"{"models":[
                {"slug":"gpt-6.1-terra","display_name":"GPT-6.1 Terra","visibility":"list"},
                {"slug":"workbuddy/hy4std","display_name":"","visibility":"list"},
                {"slug":"secret-internal","display_name":"Hidden","visibility":"hide"}
            ]}"#,
        )
        .unwrap();
        let loaded = load_model_catalog_file(&file);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].value, "gpt-6.1-terra");
        assert_eq!(loaded[0].label, "GPT-6.1 Terra");
        assert_eq!(loaded[1].value, "workbuddy/hy4std");
        assert_eq!(loaded[1].label, "workbuddy/hy4std");
    }

    #[test]
    fn endpoint_holder_parses_pid_owner_and_version() {
        let dir = std::env::temp_dir().join(format!("dcc-buddy-ep-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::write(
            dir.join("run/cuemesh.endpoint.json"),
            r#"{"pid":85016,"owner_pid":46660,"version":"0.14.1","bind":"127.0.0.1:53896"}"#,
        )
        .unwrap();
        let holder = read_endpoint_holder(&dir).expect("parsed endpoint holder");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            holder,
            EndpointHolder {
                pid: 85016,
                owner_pid: Some(46660),
                version: "0.14.1".into(),
            }
        );
    }
}
