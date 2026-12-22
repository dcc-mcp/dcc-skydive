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
    #[error("insecure CueMesh URL {0}; use HTTPS or a loopback address for plaintext HTTP")]
    InsecureEndpoint(String),
    #[error("invalid CueMesh URL: {0}")]
    InvalidEndpoint(String),
    #[error("CueMesh request {method} {path} failed: {detail}")]
    Request {
        method: &'static str,
        path: String,
        detail: String,
    },
    #[error("CueMesh returned an invalid response for {path}: {detail}")]
    InvalidResponse { path: String, detail: String },
}

#[derive(Clone)]
pub struct Client {
    base_url: String,
    token: String,
    http: reqwest::Client,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.base_url)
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

#[derive(Clone, Debug)]
pub struct Handshake {
    pub runtime: RuntimeInfo,
    pub account: AccountInfo,
    pub providers: Vec<ProviderSummary>,
}

impl Client {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self, Error> {
        let token = token.into();
        if token.trim().is_empty() {
            return Err(Error::MissingToken);
        }
        let base_url = normalize_endpoint(&base_url.into())?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|err| Error::Request {
                method: "BUILD",
                path: String::new(),
                detail: err.to_string(),
            })?;
        Ok(Self {
            base_url,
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
        if let Some(id) = session_id.filter(|id| !id.trim().is_empty()) {
            let path = format!("/api/v1/sessions/{id}");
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
        let path = format!("/api/v1/sessions/{session_id}/messages");
        self.request(
            "POST",
            &path,
            Some(json!({ "role": "user", "content": text })),
        )
        .await
    }

    pub async fn messages(&self, session_id: &str) -> Result<Value, Error> {
        let path = format!("/api/v1/sessions/{session_id}/messages");
        self.get(&path).await
    }

    /// Enqueue a supported text turn through the CueMesh run API.
    pub async fn create_run(&self, session_id: &str, text: &str) -> Result<Value, Error> {
        let path = format!("/api/v1/sessions/{session_id}/runs");
        self.request("POST", &path, Some(json!({ "content": text })))
            .await
    }

    pub async fn cancel_run(&self, run_id: &str) -> Result<Value, Error> {
        let path = format!("/api/v1/runs/{run_id}/cancel");
        self.request("POST", &path, None).await
    }

    pub async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        let value = self.request("GET", path, None).await?;
        serde_json::from_value(value).map_err(|err| Error::InvalidResponse {
            path: path.into(),
            detail: err.to_string(),
        })
    }

    async fn request(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Error> {
        let url = format!("{}{}", self.base_url, path);
        let mut req = match method {
            "GET" => self.http.get(url),
            "POST" => self.http.post(url),
            _ => unreachable!("unsupported method"),
        }
        .header("Authorization", format!("Bearer {}", self.token))
        .header("Accept", "application/json");
        if let Some(body) = body {
            req = req.json(&body);
        }
        let response = req.send().await.map_err(|err| Error::Request {
            method,
            path: path.into(),
            detail: err.to_string(),
        })?;
        let status = response.status();
        if status.as_u16() == 401 {
            return Err(Error::Unauthorized);
        }
        let raw = response.text().await.map_err(|err| Error::Request {
            method,
            path: path.into(),
            detail: err.to_string(),
        })?;
        if !status.is_success() {
            return Err(Error::Request {
                method,
                path: path.into(),
                detail: format!("HTTP {status}: {raw}"),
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
fn normalize_endpoint(raw: &str) -> Result<String, Error> {
    let url = reqwest::Url::parse(raw).map_err(|err| Error::InvalidEndpoint(err.to_string()))?;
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
    if url.scheme() == "https" {
        return Ok(normalized_url(url));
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
        return Err(Error::InsecureEndpoint(raw.to_string()));
    }
    Ok(normalized_url(url))
}

fn normalized_url(mut url: reqwest::Url) -> String {
    let trimmed = url.path().trim_end_matches('/').to_string();
    url.set_path(&trimmed);
    url.set_query(None);
    url.set_fragment(None);
    url.as_str().trim_end_matches('/').to_string()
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
        assert!(check_version("0.20.3").is_ok());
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
}
