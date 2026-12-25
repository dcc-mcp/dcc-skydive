//! Antigravity is a CueMesh ACP runtime. No credentials, shell expansion or
//! account changes. A negotiated live call and an audio attachment are distinct.
use crate::{decision::INSTRUCTIONS, host::Choice};
use anyhow::{Context, Result, ensure};
use dcc_skydive::cuemesh::{Client, checked_id};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Mutex;
use uuid::Uuid;

pub const AGENT: &str = "dcc-buddy-helium";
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
        "{}",
        tr!("planner.helium.select_model_level")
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
    let exe = executable().context(tr!("planner.helium.cli_not_found"))?;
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
        "{}",
        tr!("planner.helium.registration_mismatch")
    );
    Ok(())
}
/// Called only after the user explicitly chooses this runtime, never on startup or catalog browsing.
pub async fn register(client: &Client) -> Result<()> {
    ensure!(
        client.is_loopback() && !crate::host::local_only(),
        "{}",
        tr!("planner.helium.local_only")
    );
    let wanted = spec()?;
    let existing: Value = client
        .get("/api/v1/custom-runtimes")
        .await
        .context(tr!("planner.helium.no_runtime_catalog_perm"))?;
    let list = existing["runtimes"]
        .as_array()
        .context(tr!("planner.helium.missing_runtime_registry"))?;
    if let Some(item) = list.iter().find(|v| v["spec"]["id"] == AGENT) {
        return verify_spec(item, &wanted);
    }
    let all: Value = client.get("/api/v1/agents").await?;
    ensure!(
        !all["agents"]
            .as_array()
            .context(tr!("planner.helium.cannot_verify_runtime"))?
            .iter()
            .any(|a| a["id"] == AGENT),
        "{}",
        tr!("planner.helium.runtime_id_taken")
    );
    let added = client
        .register_runtime(wanted.clone())
        .await
        .context(tr!("planner.helium.cannot_add_runtime"))?;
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
        .context(tr!("planner.helium.missing_model_settings"))?;
    ensure!(
        cfg["options"]
            .as_array()
            .is_some_and(|opts| opts.iter().any(|o| o["value"] == desired)),
        "{}",
        tr!("planner.helium.unsupported_option", desired = desired)
    );
    cfg["currentValue"]
        .as_str()
        .context(tr!("planner.helium.missing_current_setting"))
}
fn verify_options(state: &Value, choice: &Choice) -> Result<()> {
    for (key, value) in options(choice) {
        ensure!(
            current(state, key, value)? == value,
            "{}",
            tr!("planner.helium.unconfirmed_option", key = key)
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
        .context(tr!("planner.helium.start_failed"))?;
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
        "{}",
        tr!("planner.helium.request_failed")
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
            ensure!(key == owner, "{}", tr!("planner.helium.identity_changed"));
            id
        } else {
            let opened = request(client, "session/new", json!({"mcpServers":[]})).await?;
            let mut state = opened["result"].clone();
            let id = checked_id(
                state["sessionId"]
                    .as_str()
                    .context(tr!("planner.helium.missing_audio_session"))?,
            )?
            .to_owned();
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
            "{}",
            tr!("planner.helium.shorten_command")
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
            ensure!(
                (1..=1_400_000).contains(&wave.len()),
                "{}",
                tr!("planner.helium.audio_invalid_len")
            );
            content.push(json!({"type":"audio","mimeType":"audio/wav","data":wave}));
        }
        if let Some(image) = image {
            ensure!(
                (1..=1_400_000).contains(&image.len()),
                "{}",
                tr!("planner.helium.frame_invalid_len")
            );
            content.push(json!({"type":"image","mimeType":"image/jpeg","data":image}));
        }
        ensure!(
            content.len() > 1,
            "{}",
            tr!("planner.helium.nothing_to_analyze")
        );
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
            "{}",
            tr!("planner.helium.turn_incomplete")
        );
        let answer = reply["cuemeshText"]
            .as_str()
            .context(tr!("planner.helium.missing_decision"))?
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
