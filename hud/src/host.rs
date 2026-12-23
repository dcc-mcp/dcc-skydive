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
            agent: std::env::var("DCC_BUDDY_AGENT").unwrap_or_else(|_| "codex".into()),
            model: from("DCC_BUDDY_MODEL"),
            effort: from("DCC_BUDDY_EFFORT"),
            tier: from("DCC_BUDDY_TIER"),
        }
    }
    pub fn run_options(&self) -> Value {
        let mut opts = json!({"permission_mode":"read-only"});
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
}

#[derive(Serialize, Deserialize)]
pub struct Model {
    value: String,
    label: String,
}
/// Only public catalog fields are deserialized. Do not open credential or config files.
fn local_models() -> Vec<Model> {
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
    pub desktop: Option<Arc<Desktop>>,
}
impl Host {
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
                        .context("缺少共享 CueMesh 的授权，请从 DCC Buddy 重新打开")?;
                    Client::new(url, token)?
                }
                Err(_) if std::env::var_os("CUEMESH_TOKEN").is_some() => {
                    Client::new("http://127.0.0.1:7474", std::env::var("CUEMESH_TOKEN")?)?
                }
                Err(_) => owned().await?,
            }
        };
        ensure!(client.is_loopback(), "仅支持本机 CueMesh");
        client.handshake().await?;
        *guard = Some(client.clone());
        Ok(client)
    }
    pub async fn catalog(&self, chosen: &Choice) -> Result<Value> {
        let c = self.connect().await?;
        let id = checked_id(&chosen.agent)?;
        let url = format!("/api/v1/agents/{id}/run-options");
        let (r, o, agents) = tokio::try_join!(
            c.get::<Value>("/api/v1/runtimes"),
            c.get::<Value>(&url),
            c.get::<Value>("/api/v1/agents")
        )?;
        let slots = r["runtimes"]
            .as_array()
            .context("缺少 CueMesh 运行器目录")?;
        let runtimes: Vec<_> = slots
            .iter()
            .filter_map(|entry| {
                let agent = checked_id(entry["agent_id"].as_str()?).ok()?;
                let status = availability(&agents,agent);
                Some(json!({"id":agent,"name":entry["name"],"provider":entry["provider"],"status":status}))
            })
            .collect();
        let mut models = vec![json!({"value":"","label":"使用运行器默认模型"})];
        if let Some(desktop) = &self.desktop
            && desktop.choice.agent == chosen.agent
        {
            for model in &desktop.models {
                if !model.value.is_empty() && model.value != "default" && model.value.len() <= 200 {
                    models.push(json!({"value":model.value,"label":model.label,"provider":id}));
                }
            }
        }
        if self.desktop.is_none()
            && id == "codex"
            && o["models"].as_array().is_some_and(Vec::is_empty)
        {
            for item in local_models() {
                models.push(json!({"value":item.value,"label":item.label,"provider":id}));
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
        Ok(
            json!({"op":"catalog","runtimes":runtimes,"models":models,"efforts":o["efforts"],"tiers":o["tiers"],"choice":chosen}),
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

/// Only poll the read-only discovery endpoint. Session creation is never retried.
pub async fn wait_for_agent(c: &Client, id: &str, emit: &crate::Emit) -> Result<()> {
    checked_id(id)?;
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

async fn owned() -> Result<Client> {
    #[cfg(windows)]
    let exe = crate::cua::verified_exe(
        "cuemesh.exe",
        "6d0b401a6b41d682026ef3d4b596f450055615cffe0ec788d28563cfa9c437ee",
    )?;
    #[cfg(windows)]
    let home = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("找不到本机应用目录")?)
        .join("DccBuddy/Voice/CueMesh");
    #[cfg(target_os = "macos")]
    let exe = crate::cua::verified_exe(
        "cuemesh",
        "d5d08e60e80af3310185f7f550b42d0f8807ce2afb924bd9f38cdfc84bcd8a78",
    )?;
    #[cfg(target_os = "macos")]
    let home = PathBuf::from(std::env::var_os("HOME").context("找不到用户目录")?)
        .join("Library/Application Support/DccBuddy/Voice/CueMesh");
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let owner = std::process::id();
    let mut child = crate::cua::child_process(exe)
        .args([
            "serve",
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
}
