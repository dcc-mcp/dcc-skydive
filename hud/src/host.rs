//! Standalone startup uses CueMesh's documented owned-service endpoint record.
//! Desktop supplies its loopback port, session and model options through a private pipe.
use anyhow::{Context, Result, bail, ensure};
use dcc_skydive::cuemesh::{Client, checked_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Mutex, time::sleep};
use uuid::Uuid;

mod voice_profile;

pub fn local_only() -> bool {
    std::env::var("DCC_SKYDIVE_LOCAL_ONLY").is_ok_and(|v| {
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
            agent: std::env::var("DCC_SKYDIVE_AGENT")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "codex".into()),
            model: from("DCC_SKYDIVE_MODEL"),
            effort: from("DCC_SKYDIVE_EFFORT"),
            tier: from("DCC_SKYDIVE_TIER"),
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

fn recommendation_for_model(value: &str) -> Option<&'static str> {
    match value.to_ascii_lowercase().as_str() {
        // Current DCC SkyDive policy. The provider catalog does not expose a
        // stable visual-capability field, so this is a product recommendation
        // and is labeled as such in the UI.
        "gpt-6.1-terra" => Some("DCC SkyDive 推荐 · 实时语音/视觉候选 · 低推理"),
        _ => None,
    }
}

fn catalog_model(value: &str, label: &str, provider: &str) -> Value {
    let mut item = json!({"value":value,"label":label,"provider":provider});
    if let Some(reason) = recommendation_for_model(value) {
        item["recommended"] = json!(true);
        item["recommendation"] = json!(reason);
    }
    item
}
/// Only public catalog fields are deserialized. Do not open credential or config files.
pub(crate) fn local_models() -> Vec<Model> {
    #[derive(Deserialize)]
    struct Cache {
        models: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        slug: String,
        display_name: String,
        visibility: String,
    }
    let Some(home) = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|s| PathBuf::from(s).join(".codex"))
        })
    else {
        return vec![];
    };
    let Ok(file) = std::fs::File::open(home.join("models_cache.json")) else {
        return vec![];
    };
    use std::io::Read;
    let Ok(cache) = serde_json::from_reader::<_, Cache>(file.take(8 * 1024 * 1024)) else {
        return vec![];
    };
    cache
        .models
        .into_iter()
        .filter(|m| m.visibility == "list" && !m.slug.is_empty() && m.slug.len() <= 200)
        .take(128)
        .map(|m| Model {
            value: m.slug,
            label: m.display_name,
        })
        .collect()
}

impl Desktop {
    /// Resolve an *already selected* Desktop instance before starting voice.
    /// An unbound Computer Use session never needs a host plugin or registry.
    pub async fn scoped(mut self) -> Result<Self> {
        if let Some(target) = &self.dcc_target {
            ensure!(
                !local_only() && self.session.is_some() && target.pid != 0,
                "桌面实例需要已绑定的会话"
            );
            let client = Client::hosted_loopback(self.port)?;
            let data = client.get("/api/v1/dcc/instances").await?;
            ensure!(
                crate::live_call::one_instance(&data, target.pid)? == serde_json::to_value(target)?,
                "桌面实例已变化，未打开语音"
            );
            let windows = crate::cua::for_process(target.pid).await?;
            let [window] = windows.as_slice() else {
                bail!("桌面实例没有唯一的可见窗口，未打开语音");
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
            "无效的桌面启动参数"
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
        ensure!(!local_only(), "仅限本机，未连接 CueMesh");
        let explicit = [
            "CUEMESH_API_URL",
            "CUEMESH_TOKEN",
            "DCC_SKYDIVE_SESSION",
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
        ensure!(!local_only(), "仅限本机，未连接 CueMesh");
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
                        .context("缺少共享 CueMesh 的授权，请从 DCC SkyDive 重新打开")?;
                    Client::new(url, token)?
                }
                Err(_) if std::env::var_os("CUEMESH_TOKEN").is_some() => {
                    Client::new("http://127.0.0.1:7474", std::env::var("CUEMESH_TOKEN")?)?
                }
                Err(_) => owned(false).await?,
            }
        };
        ensure!(client.is_loopback(), "仅支持本机 CueMesh");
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
        let slots = r["runtimes"]
            .as_array()
            .context("缺少 CueMesh 运行器目录")?;
        let mut runtimes: Vec<_> = slots
            .iter()
            .filter_map(|entry| {
                let agent = checked_id(entry["agent_id"].as_str()?).ok()?;
                let status = availability(&agents,agent);
                Some(json!({"id":agent,"name":entry["name"],"provider":entry["provider"],"status":status}))
            })
            .collect();
        runtimes.retain(|v| v["id"] != helium::AGENT && !hidden_runtime(v));
        runtimes.push(json!({"id":helium::AGENT,"name":"Antigravity · Gemini Helium","status":if helium::installed(){"ready"}else{"unavailable"}}));
        if helium::selected(chosen) {
            return Ok(json!({"op":"catalog","runtimes":runtimes,
                "models":[{"value":helium::MODEL,"label":"Gemini Helium","provider":"Antigravity"}],
                "efforts":helium::LEVELS,"tiers":[],"choice":chosen}));
        }
        let mut models = vec![json!({"value":"","label":"使用运行器默认模型"})];
        let mut response_choice = chosen.clone();
        if hidden_runtime(&json!({"id": chosen.agent, "name": chosen.agent})) {
            response_choice.agent = "codex".into();
            response_choice.model.clear();
            response_choice.effort.clear();
            response_choice.tier.clear();
        }
        if let Some(desktop) = &self.desktop
            && desktop.choice.agent == chosen.agent
        {
            for model in &desktop.models {
                if !model.value.is_empty() && model.value != "default" && model.value.len() <= 200 {
                    models.push(catalog_model(&model.value, &model.label, id));
                }
            }
        }
        if self.desktop.is_none()
            && id == "codex"
            && o["models"].as_array().is_some_and(Vec::is_empty)
        {
            for item in local_models() {
                models.push(catalog_model(&item.value, &item.label, id));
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
            models.push(catalog_model(value, label, id));
        }
        if !chosen.model.is_empty() && !models.iter().any(|m| m["value"] == chosen.model) {
            models.push(catalog_model(&chosen.model, &chosen.model, id));
        }
        let recommended_model = models
            .iter()
            .find(|model| model["value"] == "gpt-6.1-terra")
            .or_else(|| models.iter().find(|model| model["recommended"] == true))
            .and_then(|model| model["value"].as_str())
            .map(str::to_owned);
        if response_choice.model.is_empty()
            && let Some(model) = &recommended_model
        {
            response_choice.model = model.clone();
            if response_choice.effort.is_empty() {
                response_choice.effort = "low".into();
            }
        }
        Ok(
            json!({"op":"catalog","runtimes":runtimes,"models":models,"recommended_model":recommended_model,"efforts":o["efforts"],"tiers":o["tiers"],"choice":response_choice}),
        )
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

fn hidden_runtime(value: &Value) -> bool {
    let id = value["id"].as_str().unwrap_or_default().to_ascii_lowercase();
    let name = value["name"].as_str().unwrap_or_default().to_ascii_lowercase();
    [id, name]
        .iter()
        .any(|text| text.contains("schedule") || text.contains("coroutine"))
}

/// Only poll the read-only discovery endpoint. Session creation is never retried.
pub async fn wait_for_agent(c: &Client, id: &str, emit: &crate::Emit) -> Result<()> {
    checked_id(id)?;
    ensure!(
        !hidden_runtime(&json!({"id": id, "name": id})),
        "该运行器不属于 DCC SkyDive 语音执行链路"
    );
    let mut first = true;
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let agents: Value = c.get("/api/v1/agents").await?;
            match availability(&agents, id) {
                Availability::Ready => return Ok(()),
                Availability::Unavailable => bail!("{id} 暂不可用，请在设置中选择已就绪的运行器"),
                Availability::Checking => {
                    if first {
                        emit(json!({"op":"status","message":format!("正在连接 {id}…")}));
                        first = false;
                    }
                    sleep(Duration::from_millis(300)).await;
                }
            }
        }
    })
    .await
    .context("运行器仍在启动，未创建会话。请稍后再试")?
}

pub fn verify_bundle() -> Result<PathBuf> {
    let name = if cfg!(windows) {
        "cuemesh.exe"
    } else {
        "cuemesh"
    };
    let hash = option_env!("DCC_SKYDIVE_CUEMESH_SHA256")
        .context("当前构建未固定 CueMesh 版本，请使用完整发行包")?;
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
        .context("找不到 Linux 用户目录")
}
fn service_home() -> Result<PathBuf> {
    #[cfg(windows)]
    let home = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("找不到本机应用目录")?)
        .join("DccSkyDive/Voice/CueMesh");
    #[cfg(target_os = "macos")]
    let home = PathBuf::from(std::env::var_os("HOME").context("找不到用户目录")?)
        .join("Library/Application Support/DccSkyDive/Voice/CueMesh");
    #[cfg(target_os = "linux")]
    let home = xdg_home("XDG_STATE_HOME", ".local/state")?.join("DccSkyDive/Voice/CueMesh");
    Ok(home)
}
async fn owned(native: bool) -> Result<Client> {
    let exe = verify_bundle()?;
    let mut home = service_home()?;
    let mut command = crate::cua::child_process(exe);
    command.arg("serve");
    if native {
        home = home.join("native-voice");
        let profile = voice_profile::Profile::create(&home)?;
        command.arg("--dir").arg(&profile.dir);
        crate::timing::mark("native_call_profile");
    }
    // CueMesh leaves a zero-byte single-instance lock after a crash. Remove it
    // only when the matching endpoint is absent, which proves there is no
    // owned service to preserve.
    let run_dir = home.join("run");
    let lock = run_dir.join("cuemesh.service.lock");
    let endpoint = run_dir.join("cuemesh.endpoint.json");
    if lock.is_file() && !endpoint.exists() {
        let _ = fs::remove_file(lock);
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
    while now.elapsed() < Duration::from_secs(18) {
        if let Some(exit) = child.try_wait()? {
            bail!("CueMesh 启动失败（{exit}），请检查是否已有独立窗口在运行")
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
        let endpoint: std::net::SocketAddr =
            record["bind"].as_str().context("缺少本地地址")?.parse()?;
        ensure!(
            endpoint.ip().is_loopback()
                && record["token_required"] == true
                && record["product"] == "CueMesh",
            "CueMesh 身份核对失败"
        );
        let c = Client::new(format!("http://{endpoint}"), token)?;
        let status: Value = c.get("/api/v1/daemon/status").await?;
        let runtime = c.handshake().await?.runtime;
        ensure!(
            status["pid"] == record["pid"] && record["instance_id"] == runtime.instance_id,
            "服务实例不匹配"
        );
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        return Ok(c);
    }
    bail!("等待 CueMesh 超时")
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn terra_is_the_only_policy_recommendation_without_provider_capability_data() {
        let terra = catalog_model("gpt-6.1-terra", "GPT-6.1 Terra", "codex");
        let sol = catalog_model("gpt-6.1-sol", "GPT-6.1-Sol", "codex");
        assert_eq!(terra["recommended"], true);
        assert!(terra["recommendation"].as_str().unwrap().contains("低推理"));
        assert!(sol.get("recommended").is_none());
    }
}
