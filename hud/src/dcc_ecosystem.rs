//! Proactive live DCC-MCP ecosystem discovery and in-process Streamable HTTP
//! MCP client (zero `dccmcp.exe` sidecar spawn, zero cold-start overhead).
//!
//! Discovers live DCC instances (Maya, Blender, Houdini, 3ds Max, Unreal,
//! Photoshop, Nuke, Godot, etc.) registered on the local `dcc-mcp-gateway`
//! (`http://127.0.0.1:9765`) or in `~/.dcc-mcp/registry-live/`, surfaces them
//! directly into the unified brain's live context, and executes progressive-
//! disclosure MCP tools (`search`, `describe`, `load_skill`, `call`) in
//! milliseconds via pure in-process HTTP/JSON-RPC.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const DEFAULT_GATEWAY_URL: &str = "http://127.0.0.1:9765";
const CACHE_TTL: Duration = Duration::from_secs(12);
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(850);
const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveDccInstance {
    pub instance_id: String,
    pub instance_short: String,
    pub display_id: String,
    pub dcc_type: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub host_pid: Option<u32>,
    #[serde(default)]
    pub mcp_url: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub dispatch_ready: Option<bool>,
    #[serde(default)]
    pub scene: Option<String>,
}

impl LiveDccInstance {
    pub fn effective_pid(&self) -> Option<u32> {
        self.host_pid.or(self.pid)
    }

    pub fn is_ready(&self) -> bool {
        self.dispatch_ready.unwrap_or(false)
            || self.status.eq_ignore_ascii_case("available")
            || self.status.eq_ignore_ascii_case("ready")
    }

    pub fn label(&self) -> String {
        if let Some(name) = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return name.to_owned();
        }
        if let Some(ver) = self
            .version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{} {ver}", self.dcc_type);
        }
        self.display_id.clone()
    }
}

#[derive(Clone, Debug)]
struct SlugHint {
    loaded: bool,
    load_skill_args: Option<Value>,
}

#[derive(Default)]
struct CacheState {
    gateway_online: bool,
    instances: Vec<LiveDccInstance>,
    refreshed_at: Option<Instant>,
    mcp_session_id: Option<String>,
    slug_hints: HashMap<String, SlugHint>,
}

static CACHE: OnceLock<Mutex<CacheState>> = OnceLock::new();
static HTTP: OnceLock<reqwest::Client> = OnceLock::new();

fn cache() -> &'static Mutex<CacheState> {
    CACHE.get_or_init(|| Mutex::new(CacheState::default()))
}

fn http_client() -> &'static reqwest::Client {
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(600))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client")
    })
}

pub fn gateway_base_url() -> String {
    std::env::var("DCC_MCP_GATEWAY_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| s.starts_with("http://127.0.0.1:") || s.starts_with("http://localhost:"))
        .unwrap_or_else(|| DEFAULT_GATEWAY_URL.to_owned())
}

/// Start a non-blocking background probe at HUD startup so live DCC-MCP
/// instances (e.g. Maya, Blender, Houdini) are already warm in cache before the
/// user speaks their first command.
pub fn warm_in_background() {
    tokio::spawn(async {
        let instances = refresh_now().await;
        if !instances.is_empty() {
            let summary: Vec<Value> = instances
                .iter()
                .map(|i| {
                    json!({
                        "dcc": i.dcc_type,
                        "id": i.instance_short,
                        "label": i.label(),
                        "pid": i.effective_pid(),
                        "ready": i.is_ready(),
                    })
                })
                .collect();
            crate::diag::record(
                "dcc_ecosystem.discovered",
                json!({
                    "gateway": gateway_base_url(),
                    "count": instances.len(),
                    "instances": summary,
                }),
            );
        }
    });
}

/// Fast `< 1 us` read of the most recently discovered live DCC instances.
pub fn cached_instances() -> Vec<LiveDccInstance> {
    cache()
        .lock()
        .map(|g| g.instances.clone())
        .unwrap_or_default()
}

/// Refresh the live DCC instance roster if the cache is empty or older than `CACHE_TTL`.
pub async fn refresh_if_stale() -> Vec<LiveDccInstance> {
    let stale = cache()
        .lock()
        .map(|g| g.refreshed_at.is_none_or(|t| t.elapsed() >= CACHE_TTL))
        .unwrap_or(true);
    if !stale {
        return cached_instances();
    }
    refresh_now().await
}

/// Force a bounded, non-throwing discovery pass against the local DCC-MCP gateway.
pub async fn refresh_now() -> Vec<LiveDccInstance> {
    let url = format!("{}/instances", gateway_base_url());
    let fetched = tokio::time::timeout(DISCOVERY_TIMEOUT, async {
        let resp = http_client().get(&url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = resp.json().await.ok()?;
        Some(parse_instances_response(&body))
    })
    .await
    .ok()
    .flatten();

    let (online, instances) = match fetched {
        Some(list) => (true, list),
        None => (false, scan_registry_files_fallback()),
    };

    if let Ok(mut g) = cache().lock() {
        g.gateway_online = online;
        g.instances = instances.clone();
        g.refreshed_at = Some(Instant::now());
        if !online {
            g.mcp_session_id = None;
        }
    }
    instances
}

/// Return true if a live DCC-MCP instance is currently available for `dcc_alias`
/// (e.g. `"maya"`, `"blender"`, `"houdini"`, `"3dsmax"`).
pub fn find_live_instance(dcc_alias: &str) -> Option<LiveDccInstance> {
    let canonical = canonical_dcc_type(dcc_alias)?;
    let list = cached_instances();
    list.iter()
        .find(|i| i.dcc_type.eq_ignore_ascii_case(canonical) && i.is_ready())
        .or_else(|| {
            list.iter()
                .find(|i| i.dcc_type.eq_ignore_ascii_case(canonical))
        })
        .cloned()
}

/// Normalize spoken/process app names to DCC-MCP `dcc_type` identifiers.
pub fn canonical_dcc_type(raw: &str) -> Option<&'static str> {
    let key = raw
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '_', '.'], "");
    match key.as_str() {
        "maya" | "mayaexe" => Some("maya"),
        "blender" | "blenderexe" => Some("blender"),
        "houdini" | "houdinifx" | "houdinicore" | "houdiniexe" => Some("houdini"),
        "3dsmax" | "3dmax" | "max" | "3dsmaxexe" => Some("3dsmax"),
        "unreal" | "unrealengine" | "unrealeditor" | "ue" | "ue5" => Some("unreal"),
        "photoshop" | "ps" | "photoshopexe" => Some("photoshop"),
        "nuke" | "nukex" | "nukeexe" => Some("nuke"),
        "godot" | "godotexe" => Some("godot"),
        "unity" | "unityeditor" => Some("unity"),
        "zbrush" => Some("zbrush"),
        "c4d" | "cinema4d" => Some("c4d"),
        "substancepainter" | "substance3dpainter" => Some("substance3d_painter"),
        "substancedesigner" | "substance3ddesigner" => Some("substance3d_designer"),
        _ => None,
    }
}

/// Format a compact one-line prompt block listing every live DCC-MCP instance
/// currently available on the machine so the unified brain can invoke them
/// directly via `dcc_search` / `dcc_call`.
pub fn format_prompt_line(instances: &[LiveDccInstance]) -> Option<String> {
    if instances.is_empty() {
        return None;
    }
    let parts: Vec<String> = instances
        .iter()
        .take(8)
        .map(|i| {
            let pid_txt = i
                .effective_pid()
                .map(|p| format!("pid={p}, "))
                .unwrap_or_default();
            let scene_txt = i
                .scene
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!(", scene={s}"))
                .unwrap_or_default();
            format!(
                "{} ({}, {}id={}, ready={}{})",
                i.dcc_type,
                i.label(),
                pid_txt,
                i.instance_short,
                i.is_ready(),
                scene_txt
            )
        })
        .collect();
    Some(format!(
        "LIVE_DCC_MCP_INSTANCES (already running & connected via local DCC-MCP gateway — prefer `dcc_search` + `dcc_call` over blind viewport clicks!): {}",
        parts.join(" | ")
    ))
}

/// Parse `GET /instances` JSON from `dcc-mcp-gateway`.
pub fn parse_instances_response(body: &Value) -> Vec<LiveDccInstance> {
    let Some(arr) = body.get("instances").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter(|item| !item.get("stale").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|item| {
            let dcc_type = item.get("dcc_type")?.as_str()?.trim().to_owned();
            if dcc_type.is_empty() {
                return None;
            }
            let instance_id = item
                .get("instance_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let instance_short = item
                .get("instance_short")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| instance_id.chars().take(8).collect());
            let display_id = item
                .get("display_id")
                .and_then(Value::as_str)
                .unwrap_or(&dcc_type)
                .to_owned();
            Some(LiveDccInstance {
                instance_id,
                instance_short,
                display_id,
                dcc_type,
                version: item
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                display_name: item
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                pid: item
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok()),
                host_pid: item
                    .get("host_pid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok()),
                mcp_url: item
                    .get("mcp_url")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                status: item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("available")
                    .to_owned(),
                dispatch_ready: item.get("dispatch_ready").and_then(Value::as_bool),
                scene: item.get("scene").and_then(Value::as_str).map(str::to_owned),
            })
        })
        .collect()
}

/// Parse MCP Streamable HTTP response bodies (supports both `application/json`
/// and `text/event-stream` `data: {...}` frames).
pub fn parse_mcp_http_body(raw: &str) -> Result<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("empty MCP gateway response");
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).context("parse MCP JSON response");
    }
    // Streamable HTTP SSE format: pick the last JSON `data:` payload.
    let mut last_json = None;
    for line in trimmed.lines() {
        if let Some(payload) = line.strip_prefix("data:") {
            let clean = payload.trim();
            if clean.starts_with('{') {
                last_json = Some(clean);
            }
        }
    }
    let slice = last_json.context("MCP SSE response contained no JSON data frame")?;
    serde_json::from_str(slice).context("parse MCP SSE data JSON")
}

async fn ensure_mcp_session() -> Result<String> {
    if let Ok(g) = cache().lock()
        && let Some(ref sid) = g.mcp_session_id
    {
        return Ok(sid.clone());
    }
    let url = format!("{}/mcp", gateway_base_url());
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "dcc-skydive",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    let resp = tokio::time::timeout(
        Duration::from_secs(4),
        http_client()
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&init_req)
            .send(),
    )
    .await
    .context("MCP gateway initialize timeout")?
    .context("MCP gateway unreachable")?;
    ensure!(
        resp.status().is_success(),
        "MCP gateway initialize HTTP {}",
        resp.status()
    );
    let sid = resp
        .headers()
        .get("mcp-session-id")
        .or_else(|| resp.headers().get("Mcp-Session-Id"))
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_default();
    let _ = resp.text().await;
    if let Ok(mut g) = cache().lock() {
        g.mcp_session_id = (!sid.is_empty()).then(|| sid.clone());
        g.gateway_online = true;
    }
    Ok(sid)
}

async fn gateway_mcp_call(tool_name: &str, arguments: Value) -> Result<Value> {
    for attempt in 0..2 {
        let sid = ensure_mcp_session().await?;
        let url = format!("{}/mcp", gateway_base_url());
        let body = json!({
            "jsonrpc": "2.0",
            "id": 2 + attempt,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        });
        let mut req = http_client()
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&body);
        if !sid.is_empty() {
            req = req.header("Mcp-Session-Id", &sid);
        }
        let resp = tokio::time::timeout(TOOL_CALL_TIMEOUT, req.send())
            .await
            .context("MCP gateway call timeout")?
            .context("MCP gateway call failed")?;
        if resp.status().as_u16() == 404 && attempt == 0 {
            if let Ok(mut g) = cache().lock() {
                g.mcp_session_id = None;
            }
            continue;
        }
        let status = resp.status();
        let raw = resp.text().await.unwrap_or_default();
        ensure!(status.is_success(), "MCP gateway HTTP {status}: {raw}");
        let parsed = parse_mcp_http_body(&raw)?;
        if let Some(err) = parsed.get("error") {
            bail!("MCP JSON-RPC error: {err}");
        }
        return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
    }
    bail!("MCP gateway call exhausted retries")
}

fn extract_mcp_text(result: &Value) -> String {
    if let Some(arr) = result.get("content").and_then(Value::as_array) {
        let texts: Vec<&str> = arr
            .iter()
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect();
        if !texts.is_empty() {
            return texts.join("\n");
        }
    }
    serde_json::to_string(result).unwrap_or_default()
}

/// Search live DCC-MCP gateway tools/skills for a DCC (e.g. `"maya"`, `"blender"`)
/// and return a concise, token-efficient summary of matching `tool_slug`s.
/// Caches each hit's exact `next_step` `load_skill` payload so a subsequent
/// `call_tool` can auto-load unloaded skills transparently with zero guesswork.
pub async fn search_tools(dcc: Option<&str>, query: &str) -> Result<String> {
    let mut args = json!({
        "query": query.trim(),
        "kind": "tool",
        "limit": 8,
    });
    if let Some(d) = dcc.and_then(canonical_dcc_type) {
        args["dcc_type"] = json!(d);
    }
    let result = gateway_mcp_call("search", args).await?;
    let raw_text = extract_mcp_text(&result);
    if let Ok(parsed) = serde_json::from_str::<Value>(&raw_text) {
        let (lines, hints) = format_search_hits(&parsed);
        if !hints.is_empty()
            && let Ok(mut g) = cache().lock()
        {
            for (slug, hint) in hints {
                g.slug_hints.insert(slug, hint);
            }
        }
        if !lines.is_empty() {
            return Ok(lines.join("\n"));
        }
    }
    Ok(raw_text.chars().take(1200).collect())
}

fn format_search_hits(parsed: &Value) -> (Vec<String>, Vec<(String, SlugHint)>) {
    let hits = parsed.get("hits").and_then(Value::as_array).or_else(|| {
        parsed
            .get("tools")
            .and_then(|t| t.get("hits"))
            .and_then(Value::as_array)
    });
    let Some(hits) = hits else {
        return (Vec::new(), Vec::new());
    };
    let mut lines = Vec::new();
    let mut hints = Vec::new();
    for hit in hits.iter().take(8) {
        let slug = hit
            .get("tool_slug")
            .or_else(|| hit.get("skill_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if slug.is_empty() {
            continue;
        }
        let desc = hit
            .get("summary")
            .or_else(|| hit.get("description"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let short_desc: String = desc.chars().take(90).collect();
        let loaded = hit.get("loaded").and_then(Value::as_bool).unwrap_or(true);
        let load_tag = if loaded { "" } else { " [auto-load]" };
        lines.push(format!("- {slug}{load_tag}: {short_desc}"));

        let load_skill_args = hit
            .get("next_step")
            .filter(|ns| {
                ns.get("action")
                    .and_then(Value::as_str)
                    .is_some_and(|a| a == "load_skill")
            })
            .and_then(|ns| ns.get("arguments"))
            .cloned();
        hints.push((
            slug.to_owned(),
            SlugHint {
                loaded,
                load_skill_args,
            },
        ));
    }
    (lines, hints)
}

/// Execute a discovered DCC-MCP tool slug directly on the live DCC instance via
/// the local gateway (zero sidecar spawn). Proactively loads the owning skill
/// if cached search metadata shows it is unloaded, or retries with `load_skill`
/// if the gateway reports it is unloaded, and attaches `describe` parameter
/// hints on schema validation failures.
pub async fn call_tool(tool_slug: &str, arguments: Value) -> Result<String> {
    let slug = tool_slug.trim();
    ensure!(
        !slug.is_empty() && slug.len() <= 200 && !slug.chars().any(char::is_control),
        "invalid DCC-MCP tool_slug"
    );
    let args_obj = if arguments.is_object() {
        arguments
    } else {
        json!({})
    };

    // Proactively load the skill before calling if search metadata flagged it unloaded.
    let cached_hint = cache()
        .lock()
        .ok()
        .and_then(|g| g.slug_hints.get(slug).cloned());
    if let Some(hint) = cached_hint.as_ref().filter(|h| !h.loaded) {
        let load_args = hint
            .load_skill_args
            .clone()
            .or_else(|| synthesize_load_skill_args(slug));
        if let Some(mut la) = load_args {
            if let Some(obj) = la.as_object_mut() {
                obj.entry("activate_groups").or_insert(json!(true));
            }
            if gateway_mcp_call("load_skill", la).await.is_ok()
                && let Ok(mut g) = cache().lock()
            {
                g.slug_hints.insert(
                    slug.to_owned(),
                    SlugHint {
                        loaded: true,
                        load_skill_args: None,
                    },
                );
            }
        }
    }

    let result = gateway_mcp_call(
        "call",
        json!({
            "tool_slug": slug,
            "arguments": args_obj,
        }),
    )
    .await?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = extract_mcp_text(&result);
    let low = text.to_ascii_lowercase();
    if is_error
        && (low.contains("load_skill") || low.contains("unloaded") || low.contains("not loaded"))
        && let Some(load_args) = synthesize_load_skill_args(slug)
    {
        let _ = gateway_mcp_call("load_skill", load_args).await;
        let retry = gateway_mcp_call(
            "call",
            json!({
                "tool_slug": slug,
                "arguments": args_obj,
            }),
        )
        .await?;
        let retry_text = extract_mcp_text(&retry);
        let retry_err = retry
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if retry_err {
            bail!("DCC-MCP tool `{slug}` failed: {retry_text}");
        }
        return Ok(retry_text.chars().take(1200).collect());
    }
    if is_error {
        // Attach concise `describe` parameter hints when arguments fail validation.
        if let Ok(desc) = gateway_mcp_call("describe", json!({ "tool_slug": slug })).await {
            let desc_text = extract_mcp_text(&desc);
            if !desc_text.is_empty() {
                let hint: String = desc_text.chars().take(420).collect();
                bail!("DCC-MCP tool `{slug}` failed: {text} | schema={hint}");
            }
        }
        bail!("DCC-MCP tool `{slug}` failed: {text}");
    }
    Ok(text.chars().take(1200).collect())
}

fn synthesize_load_skill_args(slug: &str) -> Option<Value> {
    let mut parts = slug.splitn(3, '.');
    let dcc = parts.next()?.trim();
    let instance_prefix = parts.next()?.trim();
    let tail = parts.next()?;
    let (raw_skill, _tool) = tail.split_once("__")?;
    if raw_skill.is_empty() {
        return None;
    }
    let skill_name = raw_skill.replace('_', "-");
    let mut args = json!({
        "skill_name": skill_name,
        "activate_groups": true,
        "target_tool_slug": slug,
    });
    if let Some(canon) = canonical_dcc_type(dcc) {
        args["dcc"] = json!(canon);
        args["dcc_type"] = json!(canon);
    }
    if !instance_prefix.is_empty() {
        args["instance_id"] = json!(instance_prefix);
    }
    Some(args)
}

/// Fallback: inspect `~/.dcc-mcp/registry-live/services.json` directly when the
/// gateway HTTP port is not listening yet.
fn scan_registry_files_fallback() -> Vec<LiveDccInstance> {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return Vec::new();
    };
    let path = PathBuf::from(home)
        .join(".dcc-mcp")
        .join("registry-live")
        .join("services.json");
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    parse_instances_response(&val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_gateway_instances_and_skips_stale() {
        let payload = json!({
            "total": 3,
            "instances": [
                {
                    "instance_id": "1f14bfbd-7c5e-4bb4-b125-b8dd90416408",
                    "instance_short": "1f14bfbd",
                    "display_id": "maya@2026-1f14bfbd",
                    "dcc_type": "maya",
                    "display_name": "Maya 2026 pid 7464",
                    "pid": 80888,
                    "host_pid": 7464,
                    "mcp_url": "http://127.0.0.1:61794/mcp",
                    "status": "available",
                    "dispatch_ready": true,
                    "stale": false
                },
                {
                    "instance_id": "dead-beef",
                    "instance_short": "deadbeef",
                    "display_id": "houdini@dead",
                    "dcc_type": "houdini",
                    "status": "available",
                    "stale": true
                }
            ]
        });
        let list = parse_instances_response(&payload);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].dcc_type, "maya");
        assert_eq!(list[0].effective_pid(), Some(7464));
        assert!(list[0].is_ready());

        let line = format_prompt_line(&list).unwrap();
        assert!(line.contains("Maya 2026 pid 7464"));
        assert!(line.contains("dcc_search"));
        assert!(line.contains("dcc_call"));
    }

    #[test]
    fn parses_streamable_http_json_and_sse_bodies() {
        let json_body = r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#;
        assert_eq!(
            parse_mcp_http_body(json_body).unwrap()["result"]["ok"],
            true
        );

        let sse_body =
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"hits\":[]}}\n\n";
        assert!(parse_mcp_http_body(sse_body).unwrap()["result"]["hits"].is_array());
    }

    #[test]
    fn synthesizes_hyphenated_skill_and_parses_gateway_v2_search_hits() {
        let args =
            synthesize_load_skill_args("maya.1f14bfbd.maya_primitives__create_sphere").unwrap();
        assert_eq!(args["skill_name"], "maya-primitives");
        assert_eq!(args["dcc"], "maya");
        assert_eq!(args["instance_id"], "1f14bfbd");
        assert_eq!(args["activate_groups"], true);

        let v2_payload = json!({
            "tools": {
                "total": 1,
                "hits": [{
                    "tool_slug": "maya.1f14bfbd.maya_primitives__create_cube",
                    "summary": "Create a polygon cube.",
                    "loaded": false,
                    "next_step": {
                        "action": "load_skill",
                        "arguments": {
                            "skill_name": "maya-primitives",
                            "dcc": "maya",
                            "instance_id": "1f14bfbd-7c5e"
                        }
                    }
                }]
            }
        });
        let (lines, hints) = format_search_hits(&v2_payload);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("maya.1f14bfbd.maya_primitives__create_cube [auto-load]"));
        assert!(lines[0].contains("Create a polygon cube."));
        assert_eq!(hints.len(), 1);
        assert!(!hints[0].1.loaded);
        assert_eq!(
            hints[0].1.load_skill_args.as_ref().unwrap()["skill_name"],
            "maya-primitives"
        );

        assert_eq!(canonical_dcc_type("Maya 2026"), None);
        assert_eq!(canonical_dcc_type("maya.exe"), Some("maya"));
        assert_eq!(canonical_dcc_type("Blender"), Some("blender"));
    }
}
