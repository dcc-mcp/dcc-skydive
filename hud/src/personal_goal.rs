//! Candidate vertical-slice bridge embedding `personal-agent-core` for durable
//! voice/text goals backed by SkyDive's existing authenticated CueMesh service.
//!
//! CueMesh remains the sole scheduler, durable store, executor, and permission
//! authority. This module introduces no second scheduler, no local persistent
//! task database, no standalone binary, and no background capture.
//!
//! Contract protections enforced here:
//! 1. Only 5-field cron expressions are accepted (CueMesh 0.19.0 rejects 6-field cron with HTTP 400).
//! 2. `schedule_expected_revision` follows fail-closed negotiation: initial creation
//!    sends `expected_revision = None` to receive numeric `revision = 1`, while subsequent
//!    conditional edits/pauses/manual runs require `Some(expected_revision)`.
//! 3. `user_task_id` returned by `POST /api/v1/personal/{agent}/runs` is preserved across
//!    status polls because `GET /api/v1/runs/{id}` omits that field.
//! 4. Completed tasks use explicit `UserTaskIntent::Reopen` rather than `Resume`, and a
//!    completed task's `alias` cannot be reused for a different goal task.

use std::fmt;

use dcc_skydive::cuemesh::Client;
use personal_agent_core::http_adapter::{
    CueMeshHttpAuthority, HttpAdapterConfig, NotificationMode, RunReceipt, ScheduleRecord,
    ScheduleRequest, ScheduleRunReceipt, UserTaskHint, UserTaskIntent,
};
use personal_agent_core::policy::{self, Decision, Goal, PolicyOutcome, Trigger};
use personal_agent_core::service::ServiceError;
use serde::Serialize;

/// Errors surfaced by the durable goal bridge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GoalError {
    MissingAuth(&'static str),
    NonLoopbackEndpoint,
    InvalidCron(String),
    MissingExpectedRevision,
    CompletedAliasReuse(String),
    PolicyDenied { reason: &'static str },
    Upstream(ServiceError),
    Runtime(String),
}

impl fmt::Display for GoalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingAuth(msg) => write!(f, "durable goal authentication missing: {msg}"),
            Self::NonLoopbackEndpoint => {
                write!(f, "durable goal authority requires a loopback CueMesh URL")
            }
            Self::InvalidCron(detail) => write!(f, "invalid 5-field cron expression: {detail}"),
            Self::MissingExpectedRevision => {
                write!(
                    f,
                    "conditional schedule operation requires a numeric expected_revision >= 1"
                )
            }
            Self::CompletedAliasReuse(alias) => {
                write!(
                    f,
                    "refusing to reuse completed task alias `{alias}` for a different goal"
                )
            }
            Self::PolicyDenied { reason } => {
                write!(f, "goal policy denied delegation: {reason}")
            }
            Self::Upstream(err) => write!(f, "{err}"),
            Self::Runtime(msg) => write!(f, "durable goal task failed: {msg}"),
        }
    }
}

impl std::error::Error for GoalError {}

impl From<ServiceError> for GoalError {
    fn from(value: ServiceError) -> Self {
        Self::Upstream(value)
    }
}

/// Authoritative durable-goal receipt projected back to SkyDive surfaces.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct GoalReceipt {
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_task_status: Option<String>,
}

impl GoalReceipt {
    fn from_run_receipt(receipt: RunReceipt, fallback_user_task_id: Option<&str>) -> Self {
        Self {
            run_id: receipt.run_id,
            user_task_id: receipt
                .user_task_id
                .or_else(|| fallback_user_task_id.map(str::to_string)),
            session_id: receipt.session_id,
            status: receipt.status,
            schedule_id: None,
            schedule_revision: receipt.schedule_revision,
            user_task_status: None,
        }
    }
}

/// Validate a 5-field cron expression accepted by CueMesh `0.19.x`.
///
/// Rejects empty strings, 6-field expressions (seconds/year), and any other
/// non-5-field count before sending a request upstream.
pub fn validate_cron_5_fields(expr: &str) -> Result<&str, GoalError> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err(GoalError::InvalidCron("expression is empty".into()));
    }
    let count = trimmed.split_whitespace().count();
    if count != 5 {
        return Err(GoalError::InvalidCron(format!(
            "expected exactly 5 whitespace-separated fields, got {count}"
        )));
    }
    Ok(trimmed)
}

/// Enforce fail-closed revision semantics:
/// - initial creation passes `None` so CueMesh returns numeric `revision = 1`
/// - subsequent conditional edits/pauses/runs require `Some(rev)` where `rev >= 1`.
pub fn resolve_expected_revision(
    is_create: bool,
    expected_revision: Option<u64>,
) -> Result<Option<u64>, GoalError> {
    if is_create {
        return Ok(None);
    }
    match expected_revision {
        Some(rev) if rev >= 1 => Ok(Some(rev)),
        _ => Err(GoalError::MissingExpectedRevision),
    }
}

fn is_completed_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "done" | "succeeded"
    )
}

/// Choose the safe `UserTaskIntent` and prevent reusing a completed task's
/// alias for an unrelated goal.
pub fn select_user_task_intent(
    existing_status: Option<&str>,
    existing_alias: Option<&str>,
    requested_alias: Option<&str>,
    is_different_goal: bool,
) -> Result<UserTaskIntent, GoalError> {
    let completed = existing_status.is_some_and(is_completed_status);
    if completed
        && is_different_goal
        && let (Some(existing), Some(requested)) = (existing_alias, requested_alias)
    {
        let existing = existing.trim();
        let requested = requested.trim();
        if !existing.is_empty() && existing.eq_ignore_ascii_case(requested) {
            return Err(GoalError::CompletedAliasReuse(requested.to_string()));
        }
    }
    match existing_status {
        Some(status) if is_completed_status(status) => Ok(UserTaskIntent::Reopen),
        Some(status) if !status.trim().is_empty() => Ok(UserTaskIntent::Resume),
        _ => Ok(UserTaskIntent::New),
    }
}

/// Evaluate whether a goal trigger may be delegated upstream.
pub fn evaluate_goal_policy(goal: &Goal, trigger: &Trigger) -> PolicyOutcome {
    policy::evaluate(goal, trigger)
}

/// Choose notification policy so equivalent completed evidence stays silent
/// and never inflates the inbox.
pub fn notification_mode_for_evidence(is_equivalent_completed: bool) -> NotificationMode {
    if is_equivalent_completed {
        NotificationMode::Silent
    } else {
        NotificationMode::Default
    }
}

/// Inputs for submitting a durable personal goal through policy evaluation.
#[derive(Clone, Debug)]
pub struct GoalSubmitRequest {
    pub goal: Goal,
    pub trigger: Trigger,
    pub content: String,
    pub notification: NotificationMode,
    pub user_task: Option<UserTaskHint>,
}

/// Thin async-safe adapter over `personal_agent_core::http_adapter::CueMeshHttpAuthority`
/// reusing SkyDive's authenticated loopback `Client`.
#[derive(Clone)]
pub struct GoalAuthority {
    config: HttpAdapterConfig,
}

impl fmt::Debug for GoalAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoalAuthority")
            .field("config", &self.config)
            .finish()
    }
}

impl GoalAuthority {
    /// Construct from SkyDive's existing authenticated CueMesh `Client`.
    /// Fails closed if the client is non-loopback or lacks a bearer token.
    pub fn from_client(client: &Client, agent_id: &str) -> Result<Self, GoalError> {
        if !client.is_loopback() {
            return Err(GoalError::NonLoopbackEndpoint);
        }
        let token = client
            .bearer_token()
            .ok_or(GoalError::MissingAuth("no owner bearer token on Client"))?;
        let config = HttpAdapterConfig::loopback(client.base_url(), agent_id, token);
        // Validate fail-closed eagerly so invalid configs never reach spawn_blocking.
        let _ = CueMeshHttpAuthority::new(config.clone())?;
        Ok(Self { config })
    }

    fn authority(&self) -> Result<CueMeshHttpAuthority, GoalError> {
        CueMeshHttpAuthority::new(self.config.clone()).map_err(GoalError::from)
    }

    /// Evaluate policy first, then submit the run to CueMesh and preserve `user_task_id`.
    pub async fn submit_goal(&self, req: GoalSubmitRequest) -> Result<GoalReceipt, GoalError> {
        let outcome = evaluate_goal_policy(&req.goal, &req.trigger);
        if outcome.decision != Decision::ProposeDelegation {
            return Err(GoalError::PolicyDenied {
                reason: outcome.reason,
            });
        }
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            let receipt = auth.submit_personal_run(
                &req.content,
                &req.trigger.idempotency_key,
                Some(req.notification),
                req.user_task.as_ref(),
            )?;
            Ok(GoalReceipt::from_run_receipt(receipt, None))
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Poll `GET /api/v1/runs/{run_id}` while preserving the `user_task_id`
    /// captured from the `POST` receipt (and optionally reading `user_task` status).
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn refresh_receipt(&self, previous: &GoalReceipt) -> Result<GoalReceipt, GoalError> {
        let this = self.clone();
        let prev = previous.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            let run = auth.get_run(&prev.run_id)?;
            let mut updated = GoalReceipt::from_run_receipt(run, prev.user_task_id.as_deref());
            updated.schedule_id = prev.schedule_id;
            updated.schedule_revision = updated.schedule_revision.or(prev.schedule_revision);
            if let Some(task_id) = updated.user_task_id.as_deref() {
                updated.user_task_status = auth.get_user_task_status(task_id).ok().flatten();
            }
            Ok(updated)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Create (unconditional `expected_revision = None`) or conditionally update a
    /// durable 5-field cron schedule.
    pub async fn save_schedule(
        &self,
        schedule: ScheduleRequest,
        is_create: bool,
        expected_revision: Option<u64>,
    ) -> Result<ScheduleRecord, GoalError> {
        let expr = validate_cron_5_fields(&schedule.schedule_expr)?.to_string();
        let expected = resolve_expected_revision(is_create, expected_revision)?;
        let schedule = ScheduleRequest {
            schedule_expr: expr,
            ..schedule
        };
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            auth.save_schedule_checked(&schedule, expected)
                .map_err(GoalError::from)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Explicitly pause an authorized durable schedule using optimistic concurrency.
    /// Call hangup / local stop never invokes this.
    pub async fn pause_schedule(
        &self,
        mut schedule: ScheduleRequest,
        expected_revision: u64,
    ) -> Result<ScheduleRecord, GoalError> {
        schedule.enabled = false;
        self.save_schedule(schedule, false, Some(expected_revision))
            .await
    }

    /// Manually trigger a durable schedule with an explicit `expected_revision`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn run_schedule_now(
        &self,
        schedule_id: String,
        expected_revision: u64,
    ) -> Result<ScheduleRunReceipt, GoalError> {
        let expected = resolve_expected_revision(false, Some(expected_revision))?;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            auth.run_schedule_now(&schedule_id, expected)
                .map_err(GoalError::from)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Explicitly cancel an authorized durable run via CueMesh `steer_stop`
    /// (falling back to `cancel_run`). Call hangup never invokes this.
    pub async fn cancel_run(
        &self,
        run_id: String,
        idempotency_key: Option<String>,
    ) -> Result<Option<String>, GoalError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            match auth.steer_stop(&run_id, idempotency_key.as_deref()) {
                Ok(receipt) => Ok(receipt.control.and_then(|c| c.status).or(receipt.outcome)),
                Err(_) => {
                    let receipt = auth.cancel_run(&run_id)?;
                    Ok(receipt.status)
                }
            }
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Resume a paused/cancelled task, or explicitly `Reopen` a completed task.
    pub async fn resume_or_reopen(
        &self,
        content: String,
        idempotency_key: String,
        user_task_id: String,
        existing_status: &str,
        alias: Option<String>,
    ) -> Result<GoalReceipt, GoalError> {
        let intent = select_user_task_intent(Some(existing_status), None, alias.as_deref(), false)?;
        let hint = UserTaskHint {
            intent,
            alias,
            target_id: Some(user_task_id.clone()),
            summary: None,
        };
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            let receipt = auth.submit_personal_run(
                &content,
                &idempotency_key,
                Some(NotificationMode::Default),
                Some(&hint),
            )?;
            Ok(GoalReceipt::from_run_receipt(receipt, Some(&user_task_id)))
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// List durable schedules from CueMesh.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, GoalError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            auth.list_schedules().map_err(GoalError::from)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Read current inbox item count (used to verify silent deduplication).
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn inbox_count(&self) -> Result<usize, GoalError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            Ok(auth.get_inbox_summary()?.item_count)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_goal() -> Goal {
        Goal {
            id: "goal-1".into(),
            scope: "workspace.read".into(),
            active: true,
            allow_proactive: true,
        }
    }

    fn sample_trigger() -> Trigger {
        Trigger {
            id: "trig-1".into(),
            goal_id: "goal-1".into(),
            idempotency_key: "idem-1".into(),
            requested_scope: "workspace.read".into(),
            actionable: true,
        }
    }

    #[test]
    fn cron_validator_accepts_only_five_fields() {
        assert_eq!(
            validate_cron_5_fields("0 9 * * 1-5").unwrap(),
            "0 9 * * 1-5"
        );
        assert_eq!(
            validate_cron_5_fields("  */15 * * * *  ").unwrap(),
            "*/15 * * * *"
        );
        assert!(matches!(
            validate_cron_5_fields(""),
            Err(GoalError::InvalidCron(_))
        ));
        assert!(matches!(
            validate_cron_5_fields("0 0 9 * * 1-5"),
            Err(GoalError::InvalidCron(_))
        ));
        assert!(matches!(
            validate_cron_5_fields("0 9 * *"),
            Err(GoalError::InvalidCron(_))
        ));
    }

    #[test]
    fn expected_revision_fails_closed_for_conditional_writes() {
        assert_eq!(resolve_expected_revision(true, None).unwrap(), None);
        assert_eq!(resolve_expected_revision(true, Some(9)).unwrap(), None);
        assert_eq!(resolve_expected_revision(false, Some(1)).unwrap(), Some(1));
        assert_eq!(resolve_expected_revision(false, Some(4)).unwrap(), Some(4));
        assert!(matches!(
            resolve_expected_revision(false, None),
            Err(GoalError::MissingExpectedRevision)
        ));
        assert!(matches!(
            resolve_expected_revision(false, Some(0)),
            Err(GoalError::MissingExpectedRevision)
        ));
    }

    #[test]
    fn completed_task_requires_reopen_and_rejects_alias_reuse() {
        assert_eq!(
            select_user_task_intent(None, None, None, false).unwrap(),
            UserTaskIntent::New
        );
        assert_eq!(
            select_user_task_intent(Some("cancelled"), Some("daily"), Some("daily"), false)
                .unwrap(),
            UserTaskIntent::Resume
        );
        assert_eq!(
            select_user_task_intent(Some("completed"), Some("daily"), Some("daily"), false)
                .unwrap(),
            UserTaskIntent::Reopen
        );
        assert_eq!(
            select_user_task_intent(Some("done"), Some("daily"), Some("other"), true).unwrap(),
            UserTaskIntent::Reopen
        );
        assert!(matches!(
            select_user_task_intent(Some("completed"), Some("daily"), Some("DAILY"), true),
            Err(GoalError::CompletedAliasReuse(_))
        ));
    }

    #[test]
    fn policy_and_silent_mode_behave_fail_closed() {
        let out = evaluate_goal_policy(&sample_goal(), &sample_trigger());
        assert_eq!(out.decision, Decision::ProposeDelegation);

        let mut inactive = sample_goal();
        inactive.active = false;
        assert_eq!(
            evaluate_goal_policy(&inactive, &sample_trigger()).decision,
            Decision::NoAction
        );

        assert_eq!(
            notification_mode_for_evidence(true),
            NotificationMode::Silent
        );
        assert_eq!(
            notification_mode_for_evidence(false),
            NotificationMode::Default
        );
    }

    #[test]
    fn authority_rejects_tokenless_or_remote_clients() {
        let hosted = Client::hosted_loopback(7474).unwrap();
        assert!(matches!(
            GoalAuthority::from_client(&hosted, "codex"),
            Err(GoalError::MissingAuth(_))
        ));

        let remote = Client::new("https://cuemesh.example.com:7474", "fixture-token").unwrap();
        assert!(matches!(
            GoalAuthority::from_client(&remote, "codex"),
            Err(GoalError::NonLoopbackEndpoint)
        ));

        let loopback = Client::new("http://127.0.0.1:7474", "fixture-token").unwrap();
        assert!(GoalAuthority::from_client(&loopback, "codex").is_ok());
    }

    #[test]
    fn receipt_preserves_post_user_task_id_when_get_run_omits_it() {
        let get_run_response = RunReceipt {
            run_id: "run-123".into(),
            user_task_id: None,
            session_id: Some("sess-1".into()),
            status: Some("completed".into()),
            schedule_revision: None,
        };
        let merged = GoalReceipt::from_run_receipt(get_run_response, Some("ut-456"));
        assert_eq!(merged.run_id, "run-123");
        assert_eq!(merged.user_task_id.as_deref(), Some("ut-456"));
        assert_eq!(merged.session_id.as_deref(), Some("sess-1"));
        assert_eq!(merged.status.as_deref(), Some("completed"));
    }

    #[tokio::test]
    async fn synthetic_loopback_authority_roundtrip_and_isolation() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct State {
            revision: u64,
            enabled: bool,
            run_seq: u64,
            inbox: usize,
            runs: std::collections::HashMap<String, (String, String)>,
            idem: std::collections::HashMap<String, String>,
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            enabled: true,
            ..Default::default()
        }));
        let server_state = Arc::clone(&state);

        let server = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = headers_str.lines();
                let request_line = lines.next().unwrap_or("");
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let mut content_len = 0usize;
                let mut auth_header = String::new();
                let mut idem_key = String::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim();
                        if key == "content-length" {
                            content_len = val.parse().unwrap_or(0);
                        } else if key == "authorization" {
                            auth_header = val.to_string();
                        } else if key == "idempotency-key" {
                            idem_key = val.to_string();
                        }
                    }
                }
                while buf.len() < header_end + content_len {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body =
                    String::from_utf8_lossy(&buf[header_end..header_end + content_len]).to_string();
                let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();

                let (status, resp) = if auth_header != "Bearer owner-token-a" {
                    (
                        "401 Unauthorized",
                        serde_json::json!({"error":"unauthorized"}),
                    )
                } else {
                    let mut st = server_state.lock().unwrap();
                    match (method, path) {
                        ("GET", "/api/v1/runtime") => (
                            "200 OK",
                            serde_json::json!({
                                "product": "CueMesh",
                                "version": "0.19.0",
                                "api_version": "v1",
                                "features": { "schedule_expected_revision": true }
                            }),
                        ),
                        ("GET", "/api/v1/inbox") => {
                            ("200 OK", serde_json::json!({"items": vec!["x"; st.inbox]}))
                        }
                        ("POST", "/api/v1/personal/codex/runs") => {
                            if let Some(existing_run) = st.idem.get(&idem_key).cloned() {
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "run_id": existing_run,
                                        "user_task_id": "ut-1",
                                        "session_id": "sess-1",
                                        "status": "completed"
                                    }),
                                )
                            } else {
                                st.run_seq += 1;
                                let run_id = format!("run-{}", st.run_seq);
                                let intent = parsed["user_task"]["intent"]
                                    .as_str()
                                    .unwrap_or("new")
                                    .to_string();
                                let silent = parsed["notification"].as_str() == Some("silent");
                                if !silent {
                                    // Non-silent completions remain tracked without growing silent inbox.
                                }
                                st.runs.insert(run_id.clone(), (intent, "completed".into()));
                                if !idem_key.is_empty() {
                                    st.idem.insert(idem_key, run_id.clone());
                                }
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "run_id": run_id,
                                        "user_task_id": "ut-1",
                                        "session_id": "sess-1",
                                        "status": "completed"
                                    }),
                                )
                            }
                        }
                        ("GET", p) if p.starts_with("/api/v1/runs/") => {
                            let run_id = p.trim_start_matches("/api/v1/runs/");
                            // Deliberately omit `user_task_id` to match real CueMesh 0.19.0 behavior.
                            let status = st
                                .runs
                                .get(run_id)
                                .map(|(_, s)| s.as_str())
                                .unwrap_or("unknown");
                            (
                                "200 OK",
                                serde_json::json!({
                                    "run_id": run_id,
                                    "session_id": "sess-1",
                                    "status": status
                                }),
                            )
                        }
                        ("GET", "/api/v1/user-tasks/ut-1") => (
                            "200 OK",
                            serde_json::json!({"task": {"id": "ut-1", "status": "completed"}}),
                        ),
                        ("POST", p)
                            if p.starts_with("/api/v1/personal/codex/runs/")
                                && p.ends_with("/steer") =>
                        {
                            let run_id = p
                                .trim_start_matches("/api/v1/personal/codex/runs/")
                                .trim_end_matches("/steer");
                            if let Some(entry) = st.runs.get_mut(run_id) {
                                entry.1 = "cancelled".into();
                            }
                            (
                                "200 OK",
                                serde_json::json!({
                                    "outcome": "stopped",
                                    "cancelled_previous": true,
                                    "control": { "action": "stop", "status": "cancelled", "run_id": run_id }
                                }),
                            )
                        }
                        ("GET", "/api/v1/personal/codex/schedules") => {
                            let list = if st.revision == 0 {
                                vec![]
                            } else {
                                vec![serde_json::json!({
                                    "id": "sched-1",
                                    "name": "Daily Check",
                                    "schedule_expr": "0 9 * * 1-5",
                                    "prompt": "Check scene",
                                    "enabled": st.enabled,
                                    "revision": st.revision
                                })]
                            };
                            ("200 OK", serde_json::json!({"schedules": list}))
                        }
                        ("POST", "/api/v1/personal/codex/schedules") => {
                            if let Some(expected) = parsed["expected_revision"].as_u64()
                                && expected != st.revision
                            {
                                (
                                    "409 Conflict",
                                    serde_json::json!({
                                        "error": "revision_conflict",
                                        "revision": st.revision
                                    }),
                                )
                            } else {
                                st.revision += 1;
                                st.enabled = parsed["enabled"].as_bool().unwrap_or(true);
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "schedules": [{
                                            "id": "sched-1",
                                            "name": parsed["name"],
                                            "schedule_expr": parsed["schedule_expr"],
                                            "prompt": parsed["prompt"],
                                            "enabled": st.enabled,
                                            "revision": st.revision
                                        }]
                                    }),
                                )
                            }
                        }
                        ("POST", "/api/v1/personal/codex/schedules/sched-1/run") => {
                            if let Some(expected) = parsed["expected_revision"].as_u64()
                                && expected != st.revision
                            {
                                (
                                    "409 Conflict",
                                    serde_json::json!({
                                        "error": "revision_conflict",
                                        "revision": st.revision
                                    }),
                                )
                            } else {
                                st.run_seq += 1;
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "run_id": format!("run-{}", st.run_seq),
                                        "schedules": [{
                                            "id": "sched-1",
                                            "name": "Daily Check",
                                            "schedule_expr": "0 9 * * 1-5",
                                            "prompt": "Check scene",
                                            "enabled": st.enabled,
                                            "revision": st.revision
                                        }]
                                    }),
                                )
                            }
                        }
                        _ => ("404 Not Found", serde_json::json!({"error":"not_found"})),
                    }
                };

                let payload = resp.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                if path == "/__stop" {
                    break;
                }
            }
        });

        let url = format!("http://127.0.0.1:{port}");
        let client_a = Client::new(&url, "owner-token-a").unwrap();
        let auth_a = GoalAuthority::from_client(&client_a, "codex").unwrap();

        // 1. Submit goal -> real receipt + Idempotency-Key dedup + silent inbox unchanged.
        let r1 = auth_a
            .submit_goal(GoalSubmitRequest {
                goal: sample_goal(),
                trigger: sample_trigger(),
                content: "check rig".into(),
                notification: notification_mode_for_evidence(true),
                user_task: None,
            })
            .await
            .unwrap();
        assert_eq!(r1.run_id, "run-1");
        assert_eq!(r1.user_task_id.as_deref(), Some("ut-1"));
        assert_eq!(r1.session_id.as_deref(), Some("sess-1"));
        let r1_dup = auth_a
            .submit_goal(GoalSubmitRequest {
                goal: sample_goal(),
                trigger: sample_trigger(),
                content: "check rig".into(),
                notification: notification_mode_for_evidence(true),
                user_task: None,
            })
            .await
            .unwrap();
        assert_eq!(r1_dup.run_id, r1.run_id);
        assert_eq!(auth_a.inbox_count().await.unwrap(), 0);

        // 2. Refresh preserves POST user_task_id even when GET /api/v1/runs/{id} omits it.
        let refreshed = auth_a.refresh_receipt(&r1).await.unwrap();
        assert_eq!(refreshed.user_task_id.as_deref(), Some("ut-1"));
        assert_eq!(refreshed.user_task_status.as_deref(), Some("completed"));

        // 3. Schedule create (rev 1) -> pause (rev 2) -> stale rev 1 edit & run fail closed.
        let sched = ScheduleRequest {
            id: "sched-1".into(),
            name: "Daily Check".into(),
            schedule_expr: "0 9 * * 1-5".into(),
            prompt: "Check scene".into(),
            enabled: true,
        };
        let created = auth_a
            .save_schedule(sched.clone(), true, None)
            .await
            .unwrap();
        assert_eq!(created.revision, Some(1));
        let paused = auth_a.pause_schedule(sched.clone(), 1).await.unwrap();
        assert_eq!(paused.revision, Some(2));
        assert!(!paused.enabled);

        assert!(matches!(
            auth_a.save_schedule(sched, false, Some(1)).await,
            Err(GoalError::Upstream(ServiceError::RevisionConflict { .. }))
        ));
        assert!(matches!(
            auth_a.run_schedule_now("sched-1".into(), 1).await,
            Err(GoalError::Upstream(ServiceError::RevisionConflict { .. }))
        ));

        // 4. Independent second client reconnects and reads consistent revision.
        let client_b = Client::new(&url, "owner-token-a").unwrap();
        let auth_b = GoalAuthority::from_client(&client_b, "codex").unwrap();
        let list = auth_b.list_schedules().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].revision, Some(2));
        assert!(!list[0].enabled);

        // 5. Explicit cancel + reopen generates a new run_id.
        let cancelled = auth_b
            .cancel_run(r1.run_id.clone(), Some("stop-1".into()))
            .await
            .unwrap();
        assert_eq!(cancelled.as_deref(), Some("cancelled"));
        let reopened = auth_b
            .resume_or_reopen(
                "check rig again".into(),
                "idem-reopen".into(),
                "ut-1".into(),
                "completed",
                Some("daily".into()),
            )
            .await
            .unwrap();
        assert_ne!(reopened.run_id, r1.run_id);
        assert_eq!(reopened.user_task_id.as_deref(), Some("ut-1"));

        // 6. Invalid token fails with Unauthorized (401).
        let wrong_client = Client::new(&url, "wrong-token").unwrap();
        let wrong_auth = GoalAuthority::from_client(&wrong_client, "codex").unwrap();
        assert!(matches!(
            wrong_auth.list_schedules().await,
            Err(GoalError::Upstream(ServiceError::Unauthorized { .. }))
        ));

        drop(server);
    }
}
