//! Antigravity is a CueMesh ACP runtime. No credentials, shell expansion or
//! account changes. A negotiated live call and an audio attachment are distinct.
use crate::{decision::INSTRUCTIONS, host::Choice};
use anyhow::{Context, Result, ensure};
use dcc_skydive::cuemesh::{Client, checked_id};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Mutex;
use uuid::Uuid;

pub const AGENT: &str = "dcc-skydive-helium";
pub const MODEL: &str = "gemini-helium";
pub const LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];
pub fn selected(choice: &Choice) -> bool {
    choice.agent == AGENT
}
pub fn choice() -> Choice {
    Choice {
        agent: AGENT.into(),
        model: MODEL.into(),
        effort: "low".into(),
        tier: String::new(),
    }
}
pub fn validate(choice: &Choice) -> Result<()> {
    ensure!(
        selected(choice)
            && choice.model == MODEL
            && LEVELS.contains(&choice.effort.as_str())
            && choice.tier.is_empty(),
        "请选择 Gemini Helium 和可用的推理档位"
    );
    Ok(())
}
fn executable() -> Option<PathBuf> {
    #[cfg(windows)]
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("agy/bin/agy.exe");
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let path = PathBuf::from(std::env::var_os("HOME")?).join(".local/bin/agy");
    if path.is_absolute() && path.is_file() {
        return Some(path);
    }
    let env = std::env::var_os("PATH")?;
    std::env::split_paths(&env)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(if cfg!(windows) { "agy.exe" } else { "agy" }))
        .find(|file| file.is_file())
}
pub fn installed() -> bool {
    executable().is_some()
}
fn spec() -> Result<Value> {
    let exe = executable().context("未找到 Antigravity CLI。安装并登录后重试")?;
    Ok(json!({
        "id":AGENT,"name":"Antigravity · Gemini Helium","kind":"acp-cli",
        "direction":"outbound","auth_mode":"inherit_session","enabled":true,
        "chat_enabled":true,"delegate_enabled":false,
        "config":{"command":[exe,"acp","--stdio","--sandbox","--disable-telemetry","--include-default-customizations=false"],
            "instructions":INSTRUCTIONS}
    }))
}
fn verify_spec(entry: &Value, wanted: &Value) -> Result<()> {
    let registered = &entry["spec"];
    ensure!(
        entry["projected_agent"] == true
            && registered["id"] == AGENT
            && registered["enabled"] == true
            && registered["kind"] == "acp-cli"
            && registered["auth_mode"] == "inherit_session"
            && registered["direction"] == "outbound"
            && registered["config"] == wanted["config"],
        "CueMesh 的 Helium 注册与本机不符，未覆盖已有配置"
    );
    Ok(())
}
/// Called only after the user explicitly chooses this runtime, never on startup or catalog browsing.
pub async fn register(client: &Client) -> Result<()> {
    ensure!(
        client.is_loopback() && !crate::host::local_only(),
        "仅限本机，未连接模型"
    );
    let wanted = spec()?;
    let existing: Value = client
        .get("/api/v1/custom-runtimes")
        .await
        .context("CueMesh 未授予本机运行器目录权限")?;
    let list = existing["runtimes"]
        .as_array()
        .context("CueMesh 未提供运行器注册清单")?;
    if let Some(item) = list.iter().find(|v| v["spec"]["id"] == AGENT) {
        return verify_spec(item, &wanted);
    }
    let all: Value = client.get("/api/v1/agents").await?;
    ensure!(
        !all["agents"]
            .as_array()
            .context("无法核对运行器")?
            .iter()
            .any(|a| a["id"] == AGENT),
        "运行器标识已被占用，未写入"
    );
    let added = client
        .register_runtime(wanted.clone())
        .await
        .context("无法添加 Helium 到 CueMesh")?;
    verify_spec(&added, &wanted)
}
fn options(choice: &Choice) -> [(&'static str, &str); 3] {
    [
        ("mode", "plan"),
        ("model", MODEL),
        ("thought_level", &choice.effort),
    ]
}
fn current<'a>(state: &'a Value, key: &str, desired: &str) -> Result<&'a str> {
    let cfg = state["configOptions"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|c| c["id"] == key && c["type"] == "select")
        })
        .context("Antigravity 没有返回可核验的模型设置")?;
    ensure!(
        cfg["options"]
            .as_array()
            .is_some_and(|opts| opts.iter().any(|o| o["value"] == desired)),
        "当前账号不支持 {desired}，未回退到默认模型"
    );
    cfg["currentValue"].as_str().context("未收到当前设置")
}
fn verify_options(state: &Value, choice: &Choice) -> Result<()> {
    for (key, value) in options(choice) {
        ensure!(
            current(state, key, value)? == value,
            "Antigravity 未确认 {key}，未发送任务"
        );
    }
    Ok(())
}
pub async fn configure(client: &Client, sid: &str, choice: &Choice) -> Result<()> {
    validate(choice)?;
    let id = checked_id(sid)?;
    let mut state: Value = client
        .get(&format!("/api/v1/sessions/{id}/acp-options"))
        .await
        .context("无法启动 Antigravity，请核对 agy 登录和版本")?;
    for (key, value) in options(choice) {
        if current(&state, key, value)? != value {
            state = client.set_acp_option(id, key, value).await?;
        }
    }
    verify_options(&state, choice)
}

#[derive(Default, Clone)]
pub struct AudioSession(Arc<Mutex<Option<(String, String, Choice)>>>);

async fn request(client: &Client, method: &str, params: Value) -> Result<Value> {
    let id = Uuid::new_v4().simple().to_string();
    let r = client.acp(AGENT, method, &id, params).await?;
    ensure!(
        r["id"] == id && r.get("error").is_none() && r["result"].is_object(),
        "Antigravity 请求失败或响应不匹配，未执行"
    );
    Ok(r)
}
impl AudioSession {
    async fn acquire(
        client: &Client,
        choice: &Choice,
        previous: Option<(String, String, Choice)>,
    ) -> Result<(String, String)> {
        let account = client.handshake().await?;
        let owner = format!(
            "{}:{}:{}",
            account.runtime.instance_id, account.account.account_id, account.account.subject_id
        );
        register(client).await?;
        // Taking ownership for the duration prevents timed-out turns and late
        // responses from being reused as the next user's answer.
        let sid = if let Some((id, key, old)) = previous
            && old == *choice
        {
            ensure!(key == owner, "CueMesh 身份已改变，未发送录音");
            id
        } else {
            let opened = request(client, "session/new", json!({"mcpServers":[]})).await?;
            let mut state = opened["result"].clone();
            let id = checked_id(state["sessionId"].as_str().context("缺少音频会话")?)?.to_owned();
            for (key, value) in options(choice) {
                if current(&state, key, value)? != value {
                    state = request(
                        client,
                        "session/set_config_option",
                        json!({"sessionId":id,"configId":key,"value":value}),
                    )
                    .await?["result"]
                        .clone();
                }
            }
            verify_options(&state, choice)?;
            id
        };
        Ok((sid, owner))
    }
    // The explicitly selected original-audio mode may prepare its local ACP
    // process during speech. No prompt, recording or screen is sent here.
    pub async fn prepare(&self, host: &crate::host::Host, choice: &Choice) -> Result<()> {
        validate(choice)?;
        let mut slot = self.0.lock().await;
        if slot.is_some() {
            return Ok(());
        }
        let client = host.connect().await?;
        let (id, owner) = Self::acquire(&client, choice, None).await?;
        *slot = Some((id, owner, choice.clone()));
        crate::timing::mark("audio_runtime_prepared");
        Ok(())
    }

    pub async fn plan(&self, client: &Client, choice: &Choice, audio: String) -> Result<String> {
        validate(choice)?;
        ensure!(
            audio.len() <= 1_400_000 && !audio.is_empty(),
            "请缩短语音指令"
        );
        self.turn(client,choice,"The only user request is in this audio. Preserve the spoken language and values. Return one JSON proposal using the desktop decision planner protocol. No tools. If the command is unclear, ask for clarification.",Some(audio),None).await
    }
    pub async fn turn(
        &self,
        client: &Client,
        choice: &Choice,
        prompt: &str,
        wave: Option<String>,
        image: Option<&str>,
    ) -> Result<String> {
        validate(choice)?;
        let mut content = vec![json!({"type":"text","text":prompt})];
        if let Some(wave) = wave {
            ensure!((1..=1_400_000).contains(&wave.len()), "原声指令过长或为空");
            content.push(json!({"type":"audio","mimeType":"audio/wav","data":wave}));
        }
        if let Some(image) = image {
            ensure!(
                (1..=1_400_000).contains(&image.len()),
                "目标窗口画面过大或为空"
            );
            content.push(json!({"type":"image","mimeType":"image/jpeg","data":image}));
        }
        ensure!(content.len() > 1, "没有可分析的音频或画面");
        let mut slot = self.0.lock().await;
        let (sid, owner) = Self::acquire(client, choice, slot.take()).await?;
        crate::timing::mark("audio_agent_ready");
        let reply = request(
            client,
            "session/prompt",
            json!({"sessionId":sid,"prompt":content}),
        )
        .await?;
        ensure!(
            reply["result"]["stopReason"] == "end_turn",
            "Helium 未完成本轮理解"
        );
        let answer = reply["cuemeshText"]
            .as_str()
            .context("未收到 Helium 的决定")?
            .to_owned();
        *slot = Some((sid, owner, choice.clone()));
        crate::timing::mark("audio_agent_received");
        Ok(answer)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_and_level_must_be_actually_selected() {
        let mut state = json!({"configOptions":[
            {"id":"mode","type":"select","currentValue":"plan","options":[{"value":"plan"}]},
            {"id":"model","type":"select","currentValue":MODEL,"options":[{"value":MODEL}]},
            {"id":"thought_level","type":"select","currentValue":"low","options":[{"value":"low"}]}]});
        assert!(verify_options(&state, &choice()).is_ok());
        state["configOptions"][1]["currentValue"] = json!("gemini-4-neon");
        assert!(verify_options(&state, &choice()).is_err());
        state["configOptions"][2]["options"] = json!([]);
        assert!(current(&state, "thought_level", "low").is_err());
    }
    #[test]
    fn reject_replaced_command() {
        let mut v = json!({"projected_agent":true,"spec":{"id":AGENT,"enabled":true,"auth_mode":"inherit_session","direction":"outbound","kind":"acp-cli","config":{"command":["agy","acp","--sandbox"]}}});
        let wanted = v["spec"].clone();
        assert!(verify_spec(&v, &wanted).is_ok());
        v["spec"]["config"]["command"] = json!(["other"]);
        assert!(verify_spec(&v, &wanted).is_err());
    }
}
