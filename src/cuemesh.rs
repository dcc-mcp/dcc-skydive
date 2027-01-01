//! Client for the CueMesh v1 HTTP API used by the standalone bootstrap.
//!
//! The client talks only to the released service over loopback or a configured
//! URL with an explicit owner token. It never reads credentials from another
//! product's configuration and never starts capture.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use reqwest::redirect;
use serde::Deserialize;
use serde_json::{Value, json};

pub const SUPPORTED_PRODUCT: &str = "CueMesh";
pub const MIN_COMPATIBLE_VERSION: &str = "0.14.0";
pub const MAX_COMPATIBLE_MAJOR: u64 = 0;
const TCP_KEEPALIVE: Duration = Duration::from_secs(20);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no CueMesh owner token configured; set --token or CUEMESH_TOKEN")]
    MissingToken,
    #[error("CueMesh rejected the owner token (401)")]
    Unauthorized,
    #[error("CueMesh version {found} is incompatible; require {minimum} (0.x.y)")]
    IncompatibleVersion {
        found: String,
        minimum: &'static str,
    },
    #[error("unexpected CueMesh product {0}; expected CueMesh")]
    UnexpectedProduct(String),
    #[error("insecure CueMesh endpoint {0}; use HTTPS or a loopback address for plaintext HTTP")]
    InsecureEndpoint(String),
    #[error("invalid CueMesh URL: {0}")]
    InvalidEndpoint(String),
    #[error("CueMesh request path must be a root-relative path on the configured origin")]
    CrossOriginPath,
    #[error("CueMesh request {method} {path} failed: {detail}")]
    Request {
        method: &'static str,
        path: String,
        detail: String,
    },
    #[error("CueMesh returned an invalid response for {path}: {detail}")]
    InvalidResponse { path: String, detail: String },
}

impl Error {
    /// HTTP 409 from CueMesh: the session still has an active or cancelling
    /// run, or it is fenced for reconciliation.
    pub fn is_conflict(&self) -> bool {
        matches!(self, Error::Request { detail, .. } if detail.starts_with("HTTP 409"))
    }
}

#[derive(Clone)]
pub struct Client {
    base: reqwest::Url,
    origin: url::Origin,
    token: String,
    http: reqwest::Client,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.base.as_str())
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct RuntimeInfo {
    pub product: String,
    pub version: String,
    pub api_version: String,
    pub mode: String,
    pub bind: String,
    pub instance_id: String,
    pub database: String,
    pub profile: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AccountInfo {
    pub account_id: String,
    pub subject_id: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    pub auth_method: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProviderSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub configuration_status: String,
    #[serde(default)]
    pub health_status: String,
    #[serde(default)]
    pub auth_status: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct SessionSummary {
    pub id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct ScheduleItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: String,
    pub prompt: String,
    #[serde(default)]
    pub target_app: Option<String>,
    #[serde(default)]
    pub requires_confirm: bool,
    #[serde(default)]
    pub run_at: Option<String>,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub one_shot: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_fired_at: Option<String>,
    #[serde(default)]
    pub fire_count: u64,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct CreateScheduleRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_confirm: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub one_shot: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct Handshake {
    pub runtime: RuntimeInfo,
    pub account: AccountInfo,
    pub providers: Vec<ProviderSummary>,
}

impl Client {
    pub fn base_url(&self) -> &str {
        self.base.as_str()
    }

    /// Returns the configured owner bearer token when present.
    /// Loopback desktop-hosted clients created via [`Self::hosted_loopback`]
    /// carry no token and return `None`.
    pub fn bearer_token(&self) -> Option<&str> {
        (!self.token.is_empty()).then_some(self.token.as_str())
    }

    pub fn is_loopback(&self) -> bool {
        match self.base.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        }
    }

    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self, Error> {
        let token = token.into();
        if token.trim().is_empty() {
            return Err(Error::MissingToken);
        }
        Self::build(base_url.into(), token)
    }

    /// Desktop's embedded service has a tokenless loopback-only mode. This is never
    /// attempted on an authentication failure or when using a user-configured URL.
    pub fn hosted_loopback(port: u16) -> Result<Self, Error> {
        if port == 0 {
            return Err(Error::InvalidEndpoint("invalid local port".into()));
        }
        Self::build(format!("http://127.0.0.1:{port}"), String::new())
    }

    fn build(base_url: String, token: String) -> Result<Self, Error> {
        let base = normalize_endpoint(&base_url)?;
        let origin = base.origin();
        let mut builder = reqwest::Client::builder();
        if matches!(base.host(),Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(base.host(),Some(url::Host::Ipv6(ip)) if ip.is_loopback()||ip.to_ipv4_mapped().is_some_and(|v|v.is_loopback()))
        {
            builder = builder.no_proxy();
        }
        // A total request timeout would tear down every live event stream
        // even when audio is fine. Bound idle reads and connects separately,
        // and enable TCP keepalive + bounded pool idle timeout so flaky NATs
        // or proxies do not leave half-open sockets stalled for 75 s.
        let http = builder
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(75))
            .tcp_keepalive(Some(TCP_KEEPALIVE))
            .tcp_nodelay(true)
            .pool_idle_timeout(Some(POOL_IDLE_TIMEOUT))
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|err| Error::Request {
                method: "BUILD",
                path: String::new(),
                detail: err.to_string(),
            })?;
        Ok(Self {
            base,
            origin,
            token,
            http,
        })
    }

    /// Verify product identity, exact version, API version and authenticated account.
    pub async fn handshake(&self) -> Result<Handshake, Error> {
        let runtime: RuntimeInfo = self.get("/api/v1/runtime").await?;
        if runtime.product != SUPPORTED_PRODUCT {
            return Err(Error::UnexpectedProduct(runtime.product.clone()));
        }
        if runtime.api_version != "v1" {
            return Err(Error::InvalidResponse {
                path: "/api/v1/runtime".into(),
                detail: format!("unsupported API version {}", runtime.api_version),
            });
        }
        check_version(&runtime.version)?;
        let account: AccountInfo = self.get("/api/v1/accounts/me").await?;
        if account.account_id.is_empty() || account.subject_id.is_empty() {
            return Err(Error::InvalidResponse {
                path: "/api/v1/accounts/me".into(),
                detail: "missing account identity".into(),
            });
        }
        let providers = self.providers().await?;
        Ok(Handshake {
            runtime,
            account,
            providers,
        })
    }

    pub async fn providers(&self) -> Result<Vec<ProviderSummary>, Error> {
        let value: Value = self.get("/api/v1/providers").await?;
        let entries = value
            .get("providers")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::InvalidResponse {
                path: "/api/v1/providers".into(),
                detail: "missing providers array".into(),
            })?;
        serde_json::from_value(Value::Array(entries.clone())).map_err(|err| {
            Error::InvalidResponse {
                path: "/api/v1/providers".into(),
                detail: err.to_string(),
            }
        })
    }

    pub async fn sessions(&self) -> Result<Vec<SessionSummary>, Error> {
        let value: Value = self.get("/api/v1/sessions").await?;
        let entries = value
            .get("sessions")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::InvalidResponse {
                path: "/api/v1/sessions".into(),
                detail: "missing sessions array".into(),
            })?;
        serde_json::from_value(Value::Array(entries.clone())).map_err(|err| {
            Error::InvalidResponse {
                path: "/api/v1/sessions".into(),
                detail: err.to_string(),
            }
        })
    }

    /// Reuse an existing conversation by exact id, or create one for an agent.
    pub async fn open_session(
        &self,
        session_id: Option<&str>,
        agent_id: &str,
    ) -> Result<SessionSummary, Error> {
        if let Some(id) = session_id {
            let id = require_selector(id)?;
            let path = session_path(id, "");
            return self.get(&path).await;
        }
        let path = "/api/v1/sessions";
        let value = self
            .request("POST", path, Some(json!({ "agent_id": agent_id })))
            .await?;
        serde_json::from_value(value).map_err(|err| Error::InvalidResponse {
            path: path.into(),
            detail: err.to_string(),
        })
    }

    /// Append one user message to the shared conversation and return its receipt.
    pub async fn post_message(&self, session_id: &str, text: &str) -> Result<Value, Error> {
        let session_id = require_selector(session_id)?;
        let path = session_path(session_id, "/messages");
        self.request(
            "POST",
            &path,
            Some(json!({ "role": "user", "content": text })),
        )
        .await
    }

    pub async fn messages(&self, session_id: &str) -> Result<Value, Error> {
        let session_id = require_selector(session_id)?;
        let path = session_path(session_id, "/messages");
        self.get(&path).await
    }

    /// Enqueue a supported text turn through the CueMesh run API.
    pub async fn create_run(&self, session_id: &str, text: &str) -> Result<Value, Error> {
        let session_id = require_selector(session_id)?;
        let path = session_path(session_id, "/runs");
        self.request("POST", &path, Some(json!({ "content": text })))
            .await
    }

    pub async fn cancel_run(&self, run_id: &str) -> Result<Value, Error> {
        let run_id = require_selector(run_id)?;
        let mut encoded = String::from("/api/v1/runs/");
        append_segment(&mut encoded, run_id);
        encoded.push_str("/cancel");
        self.request("POST", &encoded, None).await
    }

    pub async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        let value = self.request("GET", path, None).await?;
        serde_json::from_value(value).map_err(|err| Error::InvalidResponse {
            path: path.into(),
            detail: err.to_string(),
        })
    }

    pub async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: Value,
    ) -> Result<T, Error> {
        let value = self.request("POST", path, Some(body)).await?;
        serde_json::from_value(value).map_err(|err| Error::InvalidResponse {
            path: path.into(),
            detail: err.to_string(),
        })
    }

    pub async fn attach_view(&self, session: &str, jpeg: &str) -> Result<String, Error> {
        if !self.is_loopback() || jpeg.is_empty() || jpeg.len() > 1_398_104 {
            return Err(Error::InvalidEndpoint("invalid scoped frame".into()));
        }
        let path = session_path(checked_id(session)?, "/images");
        let receipt = self
            .request(
                "POST",
                &path,
                Some(json!({"name":"window.jpg","mime_type":"image/jpeg","data":jpeg})),
            )
            .await?;
        Ok(checked_id(
            receipt["id"]
                .as_str()
                .ok_or_else(|| Error::InvalidResponse {
                    path,
                    detail: "missing image id".into(),
                })?,
        )?
        .to_owned())
    }
    /// Host-owned ACP settings apply to one conversation only.
    pub async fn set_acp_option(
        &self,
        session: &str,
        key: &str,
        value: &str,
    ) -> Result<Value, Error> {
        let id = checked_id(session)?;
        self.request(
            "PUT",
            &format!("/api/v1/sessions/{id}/acp-options"),
            Some(json!({
                "configId":checked_id(key)?,"value":checked_id(value)?
            })),
        )
        .await
    }

    pub async fn register_runtime(&self, spec: Value) -> Result<Value, Error> {
        if !self.is_loopback() {
            return Err(Error::CrossOriginPath);
        }
        self.request("POST", "/api/v1/custom-runtimes", Some(spec))
            .await
    }
    pub async fn acp(
        &self,
        agent: &str,
        method: &str,
        id: &str,
        params: Value,
    ) -> Result<Value, Error> {
        if !self.is_loopback() {
            return Err(Error::CrossOriginPath);
        }
        let agent = checked_id(agent)?;
        let body = json!({"id":checked_id(id)?,"method":method,"params":params,"timeout_ms":65000});
        self.request("POST", &format!("/api/v1/agents/{agent}/acp"), Some(body))
            .await
    }

    /// Stream bounded live event history on this client's authenticated origin.
    pub async fn live_events(&self, call: &str, after: u64) -> Result<reqwest::Response, Error> {
        let path = format!("/api/v1/live/sessions/{}/events", checked_id(call)?);
        let mut req = self
            .http
            .get(self.base.join(&path).map_err(|_| Error::CrossOriginPath)?)
            .query(&[("after", after)]);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        req.header("Accept", "text/event-stream")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| Error::Request {
                method: "GET",
                path,
                detail: e.to_string(),
            })
    }

    /// Stream real-time SSE token deltas and terminal status for a single run.
    pub async fn run_events(&self, run_id: &str, after: i64) -> Result<reqwest::Response, Error> {
        let path = format!("/api/v1/runs/{}/events", checked_id(run_id)?);
        let mut req = self
            .http
            .get(self.base.join(&path).map_err(|_| Error::CrossOriginPath)?)
            .query(&[("after", after)]);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        req.header("Accept", "text/event-stream")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| Error::Request {
                method: "GET",
                path,
                detail: e.to_string(),
            })
    }

    pub async fn list_schedules(&self) -> Result<Vec<ScheduleItem>, Error> {
        let value: Value = self.get("/api/v1/schedules").await?;
        let entries = value
            .get("schedules")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::InvalidResponse {
                path: "/api/v1/schedules".into(),
                detail: "missing schedules array".into(),
            })?;
        serde_json::from_value(Value::Array(entries.clone())).map_err(|err| {
            Error::InvalidResponse {
                path: "/api/v1/schedules".into(),
                detail: err.to_string(),
            }
        })
    }

    pub async fn create_schedule(
        &self,
        req: &CreateScheduleRequest,
    ) -> Result<ScheduleItem, Error> {
        let body = serde_json::to_value(req).map_err(|err| Error::InvalidResponse {
            path: "/api/v1/schedules".into(),
            detail: err.to_string(),
        })?;
        let value: Value = self
            .request("POST", "/api/v1/schedules", Some(body))
            .await?;
        let entry = value
            .get("schedule")
            .cloned()
            .ok_or_else(|| Error::InvalidResponse {
                path: "/api/v1/schedules".into(),
                detail: "missing schedule object".into(),
            })?;
        serde_json::from_value(entry).map_err(|err| Error::InvalidResponse {
            path: "/api/v1/schedules".into(),
            detail: err.to_string(),
        })
    }

    pub async fn delete_schedule(&self, id: &str) -> Result<(), Error> {
        let path = format!("/api/v1/schedules/{}", checked_id(id)?);
        let _: Value = self.request("DELETE", &path, None).await?;
        Ok(())
    }

    pub async fn fire_schedule(&self, id: &str) -> Result<ScheduleItem, Error> {
        let path = format!("/api/v1/schedules/{}/fire", checked_id(id)?);
        let value: Value = self.request("POST", &path, None).await?;
        let entry = value
            .get("schedule")
            .cloned()
            .ok_or_else(|| Error::InvalidResponse {
                path: path.clone(),
                detail: "missing schedule object".into(),
            })?;
        serde_json::from_value(entry).map_err(|err| Error::InvalidResponse {
            path,
            detail: err.to_string(),
        })
    }

    /// Stream real-time SSE schedule snapshots and trigger events.
    pub async fn open_schedule_events(&self) -> Result<reqwest::Response, Error> {
        let path = "/api/v1/schedules/events";
        let mut req = self
            .http
            .get(self.base.join(path).map_err(|_| Error::CrossOriginPath)?);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        req.header("Accept", "text/event-stream")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| Error::Request {
                method: "GET",
                path: path.into(),
                detail: e.to_string(),
            })
    }

    pub async fn negotiate(&self, body: Value) -> Result<Value, Error> {
        let route = if body.get("dccTarget").is_some() {
            "/api/v1/live/dcc-sessions"
        } else {
            "/api/v1/live/sessions"
        };
        self.request("POST", route, Some(body)).await
    }

    /// Best-effort server-side live voice prewarm: warms both the Codex model
    /// catalog cache and a standby `codex app-server` voice process so dialing
    /// avoids cold-start latency.
    pub async fn prewarm_live(&self, agent_id: &str, provider: &str) -> Result<Value, Error> {
        self.request(
            "POST",
            "/api/v1/live/prewarm",
            Some(json!({
                "agentId": agent_id,
                "provider": provider,
            })),
        )
        .await
    }

    pub async fn end_call(&self, call: &str, interrupt: bool) -> Result<Value, Error> {
        let path = format!("/api/v1/live/sessions/{}", checked_id(call)?);
        if interrupt {
            self.request("POST", &format!("{path}/interrupt"), None)
                .await
        } else {
            self.request("DELETE", &path, None).await
        }
    }

    pub async fn utterance(
        &self,
        call: &str,
        text: &str,
        utterance_id: &str,
    ) -> Result<Value, Error> {
        let path = format!("/api/v1/live/sessions/{}/utterances", checked_id(call)?);
        self.request(
            "POST",
            &path,
            Some(json!({"text":text,"utteranceId":utterance_id,"final":true})),
        )
        .await
    }

    pub async fn scoped_run(
        &self,
        session: &str,
        content: &str,
        context: Option<Value>,
        mut options: Value,
    ) -> Result<Value, Error> {
        if !options.is_object() {
            return Err(Error::InvalidEndpoint("invalid run options".into()));
        }
        options["permission_mode"] = json!("read-only");
        let mut body = json!({"content":content,"options":options});
        if let Some(context) = context {
            body["context"] = context;
        }
        self.request(
            "POST",
            &session_path(checked_id(session)?, "/runs"),
            Some(body),
        )
        .await
    }

    async fn request(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Error> {
        if !path.starts_with('/') || path.starts_with("//") || path.starts_with("/\\") {
            return Err(Error::CrossOriginPath);
        }
        let url = self
            .base
            .join(path)
            .map_err(|err| Error::InvalidEndpoint(err.to_string()))?;
        if !url.origin().is_tuple() || url.origin() != self.origin {
            return Err(Error::CrossOriginPath);
        }
        let mut req = match method {
            "GET" => self.http.get(url),
            "POST" => self.http.post(url),
            "PUT" => self.http.put(url),
            "DELETE" => self.http.delete(url),
            _ => unreachable!("unsupported method"),
        }
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(10));
        if path.ends_with("/acp") || path.ends_with("/acp-options") {
            req = req.timeout(Duration::from_secs(72));
        }
        if method == "POST" && matches!(path, "/api/v1/live/sessions" | "/api/v1/live/dcc-sessions")
        {
            // A provider can spend 20 s attaching the runtime and another 25 s
            // negotiating SDP. Keep ordinary requests on the short client deadline.
            req = req.timeout(Duration::from_secs(65));
        }
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let response = req.send().await.map_err(|err| Error::Request {
            method,
            path: path.into(),
            detail: if err.is_timeout() {
                "timed out; verify the current session before retrying".into()
            } else {
                err.to_string()
            },
        })?;
        let status = response.status();
        if status.as_u16() == 401 {
            return Err(Error::Unauthorized);
        }
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        let raw = response.text().await.map_err(|err| Error::Request {
            method,
            path: path.into(),
            detail: err.to_string(),
        })?;
        if !status.is_success() {
            let parsed = serde_json::from_str::<Value>(&raw).unwrap_or_default();
            if status.as_u16() == 412
                && path.starts_with("/api/v1/live/")
                && (parsed["code"] == "codex_outdated"
                    || parsed["error"]["code"] == "codex_outdated"
                    || parsed["error"] == "codex_outdated")
            {
                return Err(Error::Request {
                    method,
                    path: path.to_string(),
                    detail: "HTTP 412 (codex_outdated): the Codex CLI found by CueMesh is too old; update to 0.145.0 or newer and restart the service".into(),
                });
            }
            let code = parsed["code"]
                .as_str()
                .or_else(|| parsed["error"]["code"].as_str())
                .filter(|code| {
                    code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                });
            return Err(Error::Request {
                method,
                path: path.into(),
                detail: code.map_or_else(
                    || format!("HTTP {status}"),
                    |s| format!("HTTP {status} ({s})"),
                ),
            });
        }
        serde_json::from_str(&raw).map_err(|err| Error::InvalidResponse {
            path: path.into(),
            detail: err.to_string(),
        })
    }
}

/// Normalize the configured endpoint and refuse plaintext bearer-token
/// transmission to non-loopback hosts.
fn normalize_endpoint(raw: &str) -> Result<reqwest::Url, Error> {
    let mut url =
        reqwest::Url::parse(raw).map_err(|err| Error::InvalidEndpoint(err.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(Error::InvalidEndpoint(
            "expected http(s):// URL with host".into(),
        ));
    }
    if url.username() != "" || url.password().is_some() {
        return Err(Error::InvalidEndpoint(
            "URL credentials are not allowed".into(),
        ));
    }
    url.set_query(None);
    url.set_fragment(None);
    let trimmed = url.path().trim_end_matches('/').to_string();
    url.set_path(&trimmed);
    if url.scheme() == "https" {
        return Ok(url);
    }

    // `Url` normalizes numeric IPv4 hosts (including decimal/hex/octal forms)
    // to canonical dotted-quad; `[::1]` and IPv4-mapped loopback are also
    // recognized here. A DNS name that resolves to loopback is intentionally
    // not trusted, because DNS answers are not bound at configuration time.
    let host = url.host_str().unwrap_or_default();
    let ip = host.parse::<IpAddr>().ok().or_else(|| {
        host.strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|inner| inner.parse::<Ipv6Addr>().ok())
            .map(IpAddr::V6)
    });
    let loopback = ip.is_some_and(|addr| match addr {
        IpAddr::V4(v4) => v4.octets()[0] == 127,
        IpAddr::V6(v6) => {
            v6 == Ipv6Addr::LOCALHOST || v6.to_ipv4_mapped().is_some_and(|v4| v4.octets()[0] == 127)
        }
    });
    if !loopback {
        return Err(Error::InsecureEndpoint(url.origin().ascii_serialization()));
    }
    Ok(url)
}

pub fn checked_id(value: &str) -> Result<&str, Error> {
    if value.is_empty()
        || value.len() > 256
        || matches!(value, "." | "..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::CrossOriginPath);
    }
    Ok(value)
}

fn require_selector(value: &str) -> Result<&str, Error> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidEndpoint(
            "session or run selector must not be blank".into(),
        ));
    }
    Ok(trimmed)
}

fn session_path(session_id: &str, suffix: &str) -> String {
    let mut path = String::from("/api/v1/sessions/");
    append_segment(&mut path, session_id);
    path.push_str(suffix);
    path
}

/// Percent-encode one dynamic path segment so it cannot introduce separators,
/// query delimiters or a new authority.
fn append_segment(path: &mut String, segment: &str) {
    let mut encoded = reqwest::Url::parse("http://localhost/").expect("static base URL is valid");
    encoded
        .path_segments_mut()
        .expect("static base URL supports path segments")
        .push(segment);
    path.push_str(encoded.path().trim_start_matches('/'));
}

/// Accept released 0.14.x and newer 0.x CueMesh services; reject unknown
/// products and future 1.x breaking series.
pub fn check_version(version: &str) -> Result<(), Error> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3 {
        return Err(Error::IncompatibleVersion {
            found: version.into(),
            minimum: MIN_COMPATIBLE_VERSION,
        });
    }
    let parse = |part: &str| part.parse::<u64>().ok();
    let (Some(major), Some(minor), Some(_patch)) =
        (parse(parts[0]), parse(parts[1]), parse(parts[2]))
    else {
        return Err(Error::IncompatibleVersion {
            found: version.into(),
            minimum: MIN_COMPATIBLE_VERSION,
        });
    };
    let minimum_parts: Vec<u64> = MIN_COMPATIBLE_VERSION
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    let compatible =
        major == MAX_COMPATIBLE_MAJOR && (major, minor) >= (minimum_parts[0], minimum_parts[1]);
    if compatible {
        Ok(())
    } else {
        Err(Error::IncompatibleVersion {
            found: version.into(),
            minimum: MIN_COMPATIBLE_VERSION,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_versions() {
        assert!(check_version("0.14.0").is_ok());
        assert!(check_version("0.14.1").is_ok());
        assert!(check_version("0.17.0").is_ok());
        assert!(check_version("0.18.0").is_ok());
        assert!(check_version("0.20.3").is_ok());
    }

    #[tokio::test]
    async fn old_and_extended_v1_peer_preserve_the_exact_session() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        // Loopback HTTP fixtures, not a real newer MCP server negotiation.
        for version in ["0.17.0", "0.18.0"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                for (path, body) in [
                    (
                        "/api/v1/runtime",
                        json!({"product":"CueMesh","version":version,"api_version":"v1","mode":"local","bind":"127.0.0.1","instance_id":"instance-a","database":"sqlite","profile":"desktop","extraCapabilityRevision":3}),
                    ),
                    (
                        "/api/v1/accounts/me",
                        json!({"account_id":"demo","subject_id":"owner","auth_method":"static_token"}),
                    ),
                    (
                        "/api/v1/providers",
                        json!({"providers":[{"id":"codex","configuration_status":"configured","health_status":"ready"}]}),
                    ),
                    (
                        "/api/v1/sessions/existing-a",
                        json!({"id":"existing-a","agent_id":"codex","title":"demo","extraRevision":7}),
                    ),
                ] {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    assert_eq!(line.trim_end(), format!("GET {path} HTTP/1.1"));
                    let mut authorized = false;
                    loop {
                        line.clear();
                        assert!(reader.read_line(&mut line).unwrap() > 0);
                        if line.trim_end().is_empty() {
                            break;
                        }
                        if line
                            .trim_end()
                            .eq_ignore_ascii_case("authorization: Bearer fixture-only-token")
                        {
                            authorized = true;
                        }
                    }
                    assert!(authorized);
                    drop(reader);
                    let payload = body.to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload).unwrap();
                }
            });
            let client =
                Client::new(format!("http://127.0.0.1:{port}"), "fixture-only-token").unwrap();
            let h = client.handshake().await.unwrap();
            assert_eq!(h.runtime.version, version);
            let session = client
                .open_session(Some("existing-a"), "unused-agent")
                .await
                .unwrap();
            assert_eq!(session.id, "existing-a");
            assert_eq!(session.agent_id, "codex");
            server.join().unwrap();
        }
        assert!(Client::hosted_loopback(8500).unwrap().is_loopback());
        assert!(Client::hosted_loopback(0).is_err());
    }

    #[test]
    fn incompatible_versions() {
        assert!(check_version("0.13.9").is_err());
        assert!(check_version("1.0.0").is_err());
        assert!(check_version("0.14").is_err());
        assert!(check_version("0.14.x").is_err());
    }

    #[test]
    fn token_is_required() {
        assert!(matches!(
            Client::new("http://127.0.0.1:7474", "  "),
            Err(Error::MissingToken)
        ));
        assert!(Client::new("http://127.0.0.1:7474/", "token").is_ok());
    }

    #[test]
    fn loopback_http_and_https_endpoints_are_allowed() {
        for url in [
            "http://127.0.0.1:7474",
            "http://127.0.0.2:7474/",
            "http://[::1]:7474",
            "http://[::ffff:127.0.0.1]:7474",
            "http://2130706433:7474",
            "https://cuemesh.example.com:7474/",
        ] {
            assert!(
                Client::new(url, "token").is_ok(),
                "expected {url} to be allowed"
            );
        }
    }

    #[test]
    fn remote_plaintext_http_is_rejected_before_requests() {
        for url in [
            "http://cuemesh.example.com:7474",
            "http://192.168.1.10:7474",
            "http://10.0.0.5:7474",
            "http://localhost:7474",
            "http://example.com:7474/api/v1",
        ] {
            assert!(
                matches!(Client::new(url, "token"), Err(Error::InsecureEndpoint(_))),
                "expected {url} to be rejected"
            );
        }
        assert!(matches!(
            Client::new("file:///etc/passwd", "token"),
            Err(Error::InvalidEndpoint(_))
        ));
        assert!(matches!(
            Client::new("https://user:pass@example.com", "token"),
            Err(Error::InvalidEndpoint(_))
        ));
    }

    #[test]
    fn debug_output_hides_token() {
        let client = Client::new("http://127.0.0.1:7474", "super-secret-owner-token").unwrap();
        let debug = format!("{client:?}");
        assert!(debug.contains("127.0.0.1:7474"));
        assert!(!debug.contains("super-secret-owner-token"));
    }

    #[test]
    fn insecure_endpoint_error_omits_query_and_fragment() {
        let err = Client::new(
            "http://remote.example:7474/api?token=secret-value#frag",
            "owner-token",
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("remote.example:7474"));
        assert!(!message.contains("secret-value"));
        assert!(!message.contains("frag"));
    }

    #[test]
    fn root_relative_path_joins_on_configured_origin() {
        let client = Client::new("https://cuemesh.example:7474/api/v1/", "token").unwrap();
        let url = client.base.join("/runtime").unwrap();
        assert_eq!(url.as_str(), "https://cuemesh.example:7474/runtime");
    }

    #[tokio::test]
    async fn request_rejects_cross_origin_and_unsafe_paths() {
        let client = Client::new("https://cuemesh.example:7474", "owner-token").unwrap();
        for path in [
            "@evil.example/steal",
            "//evil.example/steal",
            "/\\evil.example/steal",
            "http://evil.example/steal",
            "https://cuemesh.example:8443/api/v1/runtime",
            "http://cuemesh.example:7474/api/v1/runtime",
        ] {
            assert!(
                matches!(client.get::<Value>(path).await, Err(Error::CrossOriginPath)),
                "expected {path} to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn dynamic_selectors_are_encoded_and_blank_rejected() {
        let client = Client::new("http://127.0.0.1:7474", "token").unwrap();
        assert!(matches!(
            client.open_session(Some("   "), "agent").await,
            Err(Error::InvalidEndpoint(_))
        ));
        assert!(matches!(
            client.messages("  ").await,
            Err(Error::InvalidEndpoint(_))
        ));
        assert!(matches!(
            client.cancel_run("").await,
            Err(Error::InvalidEndpoint(_))
        ));
        assert_eq!(
            session_path("@evil.example/steal?x=1", "/messages"),
            "/api/v1/sessions/@evil.example%2Fsteal%3Fx=1/messages"
        );
        assert_eq!(
            session_path("s/../runs", "/messages"),
            "/api/v1/sessions/s%2F..%2Fruns/messages"
        );
    }
}
