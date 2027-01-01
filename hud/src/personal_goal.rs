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
//!
//!    Note (pinned CueMesh `aad6388d`): `GET /api/v1/user-tasks` and task-detail responses
//!    intentionally omit `alias` and do not expose expired alias bindings, so the
//!    completed-alias guard is currently scoped to the active HUD session. Cross-restart
//!    enforcement after CueMesh's 30-minute alias expiry requires upstream alias-ownership
//!    lookup support.

use std::collections::HashMap;
use std::fmt;

use dcc_skydive::cuemesh::Client;
use personal_agent_core::http_adapter::{
    CueMeshHttpAuthority, HttpAdapterConfig, NotificationMode, RunReceipt, ScheduleRecord,
    ScheduleRequest, ScheduleRunReceipt, UserTaskHint, UserTaskIntent,
};
use personal_agent_core::policy::{self, Decision, Goal, PolicyOutcome, Trigger};
use personal_agent_core::service::ServiceError;
use serde::Serialize;
use serde_json::{Value, json};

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
    /// Local goal identity for HUD-side scope checks; never sent to CueMesh.
    #[serde(skip)]
    pub goal_id: Option<String>,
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
            goal_id: None,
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

/// In-memory session record linking a user-task alias to its authoritative
/// CueMesh `user_task_id` and originating `goal_id`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedAlias {
    pub user_task_id: String,
    pub goal_id: String,
}

/// Operation that owns a cached pre-dispatch `UserTaskHint`. An idempotency key
/// must never replay a hint across different operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HintOperation {
    Submit,
    ResumeOrReopen,
}

/// Pre-dispatch hint claim owned by a single operation, goal, and target task.
#[derive(Clone, Debug)]
pub struct CachedHint {
    operation: HintOperation,
    goal_id: Option<String>,
    target_id: Option<String>,
    hint: UserTaskHint,
    /// Live attempts sharing this claim; eviction only when no attempt is in
    /// flight and none may have been accepted upstream.
    pending: usize,
    may_have_accepted: bool,
}

/// In-session cache of pre-dispatch hint claims shared by HUD goal commands.
pub type HintCache = std::sync::Arc<std::sync::Mutex<HashMap<String, CachedHint>>>;

fn cached_hint_matches(
    entry: &CachedHint,
    operation: HintOperation,
    expected_goal_id: Option<&str>,
    expected_target_id: Option<&str>,
) -> bool {
    entry.operation == operation
        && match expected_goal_id {
            Some(goal) => entry.goal_id.as_deref() == Some(goal),
            None => true,
        }
        && match expected_target_id {
            Some(target) => entry.target_id.as_deref() == Some(target),
            None => true,
        }
}

fn cached_hint_conflict(idempotency_key: &str) -> GoalError {
    GoalError::Upstream(ServiceError::Conflict {
        reason: format!(
            "idempotency key `{idempotency_key}` is already bound to a different operation, goal, or task"
        ),
    })
}

fn lookup_cached_hint(
    hints: &HashMap<String, CachedHint>,
    idempotency_key: &str,
    operation: HintOperation,
    expected_goal_id: Option<&str>,
    expected_target_id: Option<&str>,
) -> Result<Option<UserTaskHint>, GoalError> {
    match hints.get(idempotency_key) {
        Some(entry)
            if cached_hint_matches(entry, operation, expected_goal_id, expected_target_id) =>
        {
            Ok(Some(entry.hint.clone()))
        }
        Some(_) => Err(cached_hint_conflict(idempotency_key)),
        None => Ok(None),
    }
}

/// Account for one attempt's outcome on a cached claim. The entry is evicted only
/// when no attempt is in flight and no attempt may have been accepted upstream
/// (i.e. every attempt was definitively rejected).
fn release_cached_hint(hints: &HintCache, idempotency_key: &str, definitively_rejected: bool) {
    if idempotency_key.is_empty() {
        return;
    }
    let Ok(mut entries) = hints.lock() else {
        return;
    };
    let Some(entry) = entries.get_mut(idempotency_key) else {
        return;
    };
    entry.pending = entry.pending.saturating_sub(1);
    if !definitively_rejected {
        entry.may_have_accepted = true;
    }
    if entry.pending == 0 && !entry.may_have_accepted {
        entries.remove(idempotency_key);
    }
}

/// Thin async-safe adapter over `personal_agent_core::http_adapter::CueMeshHttpAuthority`
/// reusing SkyDive's authenticated loopback `Client`.
#[derive(Clone)]
pub struct GoalAuthority {
    config: HttpAdapterConfig,
    client: Client,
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
        Ok(Self {
            config,
            client: client.clone(),
        })
    }

    fn authority(&self) -> Result<CueMeshHttpAuthority, GoalError> {
        CueMeshHttpAuthority::new(self.config.clone()).map_err(GoalError::from)
    }

    fn schedules_path(&self) -> String {
        let base = self.config.agent_id.trim();
        format!(
            "/api/v1/personal/{}/schedules",
            percent_encode_segment(base)
        )
    }

    async fn resolve_schedule_target_dcc(
        &self,
        schedule_id: &str,
    ) -> Result<Option<String>, GoalError> {
        let path = self.schedules_path();
        let value: Value = self
            .client
            .get(&path)
            .await
            .map_err(|e| GoalError::Runtime(e.to_string()))?;
        let target = value["schedules"].as_array().and_then(|items| {
            items.iter().find_map(|item| {
                if item["id"].as_str() == Some(schedule_id) {
                    item["target_dcc"].as_str().map(str::to_string)
                } else {
                    None
                }
            })
        });
        Ok(target)
    }

    async fn ensure_schedule_revision_capability(&self) -> Result<(), GoalError> {
        let runtime: Value = self
            .client
            .get("/api/v1/runtime")
            .await
            .map_err(|e| GoalError::Runtime(e.to_string()))?;
        match runtime["features"]["schedule_expected_revision"].as_bool() {
            Some(true) => Ok(()),
            Some(false) | None => Err(GoalError::Upstream(ServiceError::UnsupportedCapability {
                capability: "schedule_expected_revision",
                reason: "authority does not advertise schedule_expected_revision".into(),
                applied_id: None,
            })),
        }
    }

    /// In-session alias ownership guard paired with idempotent retry hint replay.
    ///
    /// On pinned CueMesh `aad6388d`, `GET /api/v1/user-tasks` omits `alias` and
    /// expired alias bindings, so alias ownership tracking here protects only the
    /// current HUD session. Idempotent retries with an already-recorded key replay
    /// the original `UserTaskHint` before state-dependent intent normalization so
    /// CueMesh returns the original receipt rather than an idempotency conflict.
    async fn resolve_submit_hint(
        &self,
        goal_id: &str,
        idempotency_key: &str,
        requested: Option<&UserTaskHint>,
        known_aliases: &HashMap<String, ObservedAlias>,
        submitted_hints: &HintCache,
    ) -> Result<Option<UserTaskHint>, GoalError> {
        // Replay the exact hint used for a previous submission under the same key
        // before running state-dependent alias/intent normalization.
        let original = {
            let snapshot = submitted_hints
                .lock()
                .map_err(|_| GoalError::Runtime("submitted hint cache lock poisoned".into()))?;
            lookup_cached_hint(
                &snapshot,
                idempotency_key,
                HintOperation::Submit,
                Some(goal_id),
                None,
            )?
        };
        if let Some(original) = original {
            return Ok(Some(original));
        }
        let Some(hint) = requested else {
            return Ok(None);
        };
        let mut resolved = hint.clone();
        let Some(alias_raw) = hint.alias.as_deref() else {
            return Ok(Some(resolved));
        };
        let alias = alias_raw.trim();
        if alias.is_empty() {
            return Ok(Some(resolved));
        }

        // 1. Check any in-session alias ownership against authoritative CueMesh task status.
        let key = alias.to_ascii_lowercase();
        if let Some(observed) = known_aliases.get(&key).cloned() {
            let this = self.clone();
            let task_id = observed.user_task_id.clone();
            let status = tokio::task::spawn_blocking(move || {
                let auth = this.authority()?;
                auth.get_user_task_status(&task_id).map_err(GoalError::from)
            })
            .await
            .map_err(|e| GoalError::Runtime(e.to_string()))??;
            let is_different_goal = observed.goal_id != goal_id;
            let intent = select_user_task_intent(
                status.as_deref(),
                Some(alias),
                Some(alias),
                is_different_goal,
            )?;
            if matches!(intent, UserTaskIntent::Reopen | UserTaskIntent::Resume)
                && !is_different_goal
            {
                resolved.intent = intent;
                if resolved.target_id.is_none() {
                    resolved.target_id = Some(observed.user_task_id);
                }
            }
        }

        // 2. Forward-compatible paginated lookup across `/api/v1/user-tasks` in case an
        //    upstream authority exposes `alias` on task records. Fails closed on error.
        let page_size: usize = 100;
        let mut offset: usize = 0;
        loop {
            let path = format!("/api/v1/user-tasks?limit={page_size}&offset={offset}");
            let list: Value = self
                .client
                .get(&path)
                .await
                .map_err(|e| GoalError::Runtime(format!("failed to list user tasks: {e}")))?;
            let items = list["items"].as_array().ok_or_else(|| {
                GoalError::Runtime("invalid user-tasks response: missing items array".into())
            })?;
            for item in items {
                let item_alias = item["alias"].as_str().map(str::trim);
                if let Some(existing_alias) = item_alias
                    && existing_alias.eq_ignore_ascii_case(alias)
                {
                    let item_id = item["id"].as_str();
                    let status = item["status"].as_str();
                    let is_different_goal = match (resolved.target_id.as_deref(), item_id) {
                        (Some(target), Some(id)) => target != id,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    let _ = select_user_task_intent(
                        status,
                        Some(existing_alias),
                        Some(alias),
                        is_different_goal,
                    )?;
                }
            }
            if items.len() < page_size {
                break;
            }
            offset = offset.saturating_add(page_size);
        }

        Ok(Some(resolved))
    }

    /// Evaluate policy first, enforce in-session completed-alias ownership (replaying
    /// the original hint for idempotent retries), cache the resolved hint **before**
    /// dispatching upstream so a lost response can still replay cleanly, and submit
    /// the run to CueMesh while preserving `user_task_id`.
    ///
    /// Returns `(receipt, resolved_hint)` so callers record alias ownership from the
    /// hint actually sent rather than from retry input.
    pub async fn submit_goal_checked_with_hints(
        &self,
        req: GoalSubmitRequest,
        known_aliases: &HashMap<String, ObservedAlias>,
        submitted_hints: &HintCache,
    ) -> Result<(GoalReceipt, Option<UserTaskHint>), GoalError> {
        let outcome = evaluate_goal_policy(&req.goal, &req.trigger);
        if outcome.decision != Decision::ProposeDelegation {
            return Err(GoalError::PolicyDenied {
                reason: outcome.reason,
            });
        }
        let expected_target_id = req.user_task.as_ref().and_then(|h| h.target_id.as_deref());
        let user_task = self
            .resolve_submit_hint(
                &req.goal.id,
                &req.trigger.idempotency_key,
                req.user_task.as_ref(),
                known_aliases,
                submitted_hints,
            )
            .await?;
        let (user_task, claimed_key) = claim_or_replay_hint(
            submitted_hints,
            &req.trigger.idempotency_key,
            HintOperation::Submit,
            Some(&req.goal.id),
            expected_target_id,
            user_task,
        )?;
        let hint_for_caller = user_task.clone();
        let this = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            let receipt = auth.submit_personal_run(
                &req.content,
                &req.trigger.idempotency_key,
                Some(req.notification),
                user_task.as_ref(),
            )?;
            let mut receipt = GoalReceipt::from_run_receipt(receipt, None);
            receipt.goal_id = Some(req.goal.id.clone());
            Ok::<_, GoalError>(receipt)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))
        .and_then(|r| r);
        release_cached_hint(
            submitted_hints,
            &claimed_key,
            result.as_ref().err().is_some_and(is_definitive_rejection),
        );
        result.map(|receipt| (receipt, hint_for_caller))
    }

    /// Evaluate policy first, enforce completed-alias ownership, then submit
    /// the run to CueMesh and preserve `user_task_id`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn submit_goal_checked(
        &self,
        req: GoalSubmitRequest,
        known_aliases: &HashMap<String, ObservedAlias>,
    ) -> Result<GoalReceipt, GoalError> {
        let hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (receipt, _) = self
            .submit_goal_checked_with_hints(req, known_aliases, &hints)
            .await?;
        Ok(receipt)
    }

    /// Evaluate policy first, then submit the run to CueMesh and preserve `user_task_id`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn submit_goal(&self, req: GoalSubmitRequest) -> Result<GoalReceipt, GoalError> {
        self.submit_goal_checked(req, &HashMap::new()).await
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

    /// Explicitly pause an authorized durable schedule using optimistic concurrency
    /// while preserving any existing `target_dcc` metadata that the pinned
    /// `personal-agent-core` `ScheduleRequest` omits.
    /// Call hangup / local stop never invokes this.
    pub async fn pause_schedule(
        &self,
        mut schedule: ScheduleRequest,
        expected_revision: u64,
    ) -> Result<ScheduleRecord, GoalError> {
        let expr = validate_cron_5_fields(&schedule.schedule_expr)?.to_string();
        let expected = resolve_expected_revision(false, Some(expected_revision))?
            .ok_or(GoalError::MissingExpectedRevision)?;
        schedule.schedule_expr = expr;
        schedule.enabled = false;

        let existing_target_dcc = self.resolve_schedule_target_dcc(&schedule.id).await?;
        if existing_target_dcc.is_none() {
            return self.save_schedule(schedule, false, Some(expected)).await;
        }

        // Preserve `target_dcc` while keeping CueMesh's `expected_revision` guard
        // and fail-closed capability preflight.
        self.ensure_schedule_revision_capability().await?;
        let url = format!(
            "{}{}",
            self.config.base_url.trim_end_matches('/'),
            self.schedules_path()
        );
        let body = json!({
            "id": schedule.id,
            "name": schedule.name,
            "schedule_expr": schedule.schedule_expr,
            "prompt": schedule.prompt,
            "enabled": false,
            "expected_revision": expected,
            "target_dcc": existing_target_dcc,
        });
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.config.timeout)
            .build()
            .map_err(|e| GoalError::Runtime(e.to_string()))?;
        let resp = http
            .post(&url)
            .bearer_auth(&self.config.bearer_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| GoalError::Runtime(e.to_string()))?;
        let status = resp.status();
        let payload: Value = resp.json().await.unwrap_or(Value::Null);
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(GoalError::Upstream(ServiceError::Unauthorized {
                reason: payload["error"]
                    .as_str()
                    .unwrap_or("unauthorized")
                    .to_string(),
            }));
        }
        if status == reqwest::StatusCode::CONFLICT {
            let current = payload["revision"].as_u64().unwrap_or(0);
            let reason = payload["error"]
                .as_str()
                .unwrap_or("revision conflict")
                .to_string();
            return Err(GoalError::Upstream(ServiceError::RevisionConflict {
                expected,
                current,
                reason,
            }));
        }
        if !status.is_success() {
            return Err(GoalError::Runtime(format!(
                "schedule pause failed with HTTP {status}"
            )));
        }
        parse_schedule_record(&payload, &schedule.id)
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
    /// (falling back to `cancel_run` only on transport/endpoint error, never
    /// when CueMesh explicitly refuses the stop). Call hangup never invokes this.
    pub async fn cancel_run(
        &self,
        run_id: String,
        idempotency_key: Option<String>,
    ) -> Result<Option<String>, GoalError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            match auth.steer_stop(&run_id, idempotency_key.as_deref()) {
                Ok(receipt) => {
                    if receipt.outcome.as_deref() == Some("refused") {
                        let reason = receipt
                            .control
                            .as_ref()
                            .and_then(|c| c.reason.as_deref())
                            .unwrap_or("steer stop refused");
                        return Err(GoalError::Upstream(ServiceError::Conflict {
                            reason: format!("cannot cancel `{run_id}`: {reason}"),
                        }));
                    }
                    Ok(receipt.control.and_then(|c| c.status).or(receipt.outcome))
                }
                Err(
                    ServiceError::Transport { .. }
                    | ServiceError::UnsupportedCapability {
                        applied_id: None, ..
                    },
                ) => {
                    let receipt = auth.cancel_run(&run_id)?;
                    Ok(receipt.status)
                }
                Err(other) => Err(GoalError::Upstream(other)),
            }
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))?
    }

    /// Resume a paused/cancelled task, or explicitly `Reopen` a completed task,
    /// caching the resolved `UserTaskHint` before dispatch so retries under the
    /// same `idempotency_key` replay the original intent even if the task status
    /// changed after an unacknowledged response.
    #[allow(clippy::too_many_arguments)]
    pub async fn resume_or_reopen_with_hints(
        &self,
        goal_id: Option<&str>,
        content: String,
        idempotency_key: String,
        user_task_id: String,
        existing_status: &str,
        alias: Option<String>,
        submitted_hints: &HintCache,
    ) -> Result<(GoalReceipt, UserTaskHint), GoalError> {
        let cached_hint = {
            let hints = submitted_hints
                .lock()
                .map_err(|_| GoalError::Runtime("submitted hint cache lock poisoned".into()))?;
            lookup_cached_hint(
                &hints,
                &idempotency_key,
                HintOperation::ResumeOrReopen,
                None,
                Some(&user_task_id),
            )?
        };
        let candidate_hint = if let Some(original) = cached_hint {
            original
        } else {
            let task_path = format!(
                "/api/v1/user-tasks/{}",
                percent_encode_segment(&user_task_id)
            );
            let task_detail = self.client.get::<Value>(&task_path).await.ok();
            let auth_status = task_detail.as_ref().and_then(|v| {
                v["task"]["status"]
                    .as_str()
                    .or_else(|| v["status"].as_str())
            });
            let auth_alias = task_detail
                .as_ref()
                .and_then(|v| v["task"]["alias"].as_str().or_else(|| v["alias"].as_str()));
            let is_different_goal = match (auth_alias, alias.as_deref()) {
                (Some(existing), Some(requested)) => {
                    !existing.trim().eq_ignore_ascii_case(requested.trim())
                }
                _ => false,
            };
            let intent = select_user_task_intent(
                auth_status.or(Some(existing_status)),
                auth_alias,
                alias.as_deref(),
                is_different_goal,
            )?;
            UserTaskHint {
                intent,
                alias,
                target_id: Some(user_task_id.clone()),
                summary: None,
            }
        };
        // Atomically select the winning cached entry or insert ours before dispatch,
        // rejecting any key already bound to a different task.
        let (selected, claimed_key) = claim_or_replay_hint(
            submitted_hints,
            &idempotency_key,
            HintOperation::ResumeOrReopen,
            None,
            Some(user_task_id.as_str()),
            Some(candidate_hint),
        )?;
        let hint = selected.ok_or_else(|| {
            GoalError::Runtime("resume_or_reopen requires a resolved user task hint".into())
        })?;
        let fallback_task_id = hint.target_id.clone().unwrap_or(user_task_id);
        let hint_for_caller = hint.clone();
        let goal_id = goal_id.map(str::to_string);
        let this = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let auth = this.authority()?;
            let receipt = auth.submit_personal_run(
                &content,
                &idempotency_key,
                Some(NotificationMode::Default),
                Some(&hint),
            )?;
            let mut receipt = GoalReceipt::from_run_receipt(receipt, Some(&fallback_task_id));
            receipt.goal_id = goal_id;
            Ok::<_, GoalError>(receipt)
        })
        .await
        .map_err(|e| GoalError::Runtime(e.to_string()))
        .and_then(|r| r);
        release_cached_hint(
            submitted_hints,
            &claimed_key,
            result.as_ref().err().is_some_and(is_definitive_rejection),
        );
        result.map(|receipt| (receipt, hint_for_caller))
    }

    /// Resume a paused/cancelled task, or explicitly `Reopen` a completed task.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn resume_or_reopen(
        &self,
        content: String,
        idempotency_key: String,
        user_task_id: String,
        existing_status: &str,
        alias: Option<String>,
    ) -> Result<GoalReceipt, GoalError> {
        let hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (receipt, _) = self
            .resume_or_reopen_with_hints(
                None,
                content,
                idempotency_key,
                user_task_id,
                existing_status,
                alias,
                &hints,
            )
            .await?;
        Ok(receipt)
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

/// Atomically select an existing cached hint or insert `candidate` right before
/// dispatch, registering this attempt as pending on the claimed key. A key is
/// bound to its operation, goal, and target task; replay across different
/// operations, goals, or targets fails closed.
fn claim_or_replay_hint(
    submitted_hints: &HintCache,
    idempotency_key: &str,
    operation: HintOperation,
    expected_goal_id: Option<&str>,
    expected_target_id: Option<&str>,
    candidate: Option<UserTaskHint>,
) -> Result<(Option<UserTaskHint>, String), GoalError> {
    if idempotency_key.is_empty() {
        return Ok((candidate, String::new()));
    }
    let mut hints = submitted_hints
        .lock()
        .map_err(|_| GoalError::Runtime("submitted hint cache lock poisoned".into()))?;
    if let Some(existing) = hints.get_mut(idempotency_key) {
        if !cached_hint_matches(existing, operation, expected_goal_id, expected_target_id) {
            return Err(cached_hint_conflict(idempotency_key));
        }
        existing.pending += 1;
        return Ok((Some(existing.hint.clone()), idempotency_key.to_string()));
    }
    if let Some(hint) = candidate {
        hints.insert(
            idempotency_key.to_string(),
            CachedHint {
                operation,
                goal_id: expected_goal_id.map(str::to_string),
                target_id: expected_target_id.map(str::to_string),
                hint: hint.clone(),
                pending: 1,
                may_have_accepted: false,
            },
        );
        return Ok((Some(hint), idempotency_key.to_string()));
    }
    Ok((None, String::new()))
}

/// Returns true when CueMesh definitively rejected the request before creating
/// or mutating a run (so a pre-dispatch cached idempotency hint may be discarded).
fn is_definitive_rejection(err: &GoalError) -> bool {
    matches!(
        err,
        GoalError::MissingAuth(_)
            | GoalError::NonLoopbackEndpoint
            | GoalError::InvalidCron(_)
            | GoalError::MissingExpectedRevision
            | GoalError::CompletedAliasReuse(_)
            | GoalError::PolicyDenied { .. }
            | GoalError::Upstream(
                ServiceError::EmptyField(_)
                    | ServiceError::Unauthorized { .. }
                    | ServiceError::PermissionDenied { .. }
                    | ServiceError::Conflict { .. }
                    | ServiceError::RevisionConflict { .. }
                    | ServiceError::TaskNotFound { .. }
                    | ServiceError::SessionNotFound { .. }
                    | ServiceError::InvalidTransition { .. }
            )
    )
}

fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn parse_schedule_record(payload: &Value, schedule_id: &str) -> Result<ScheduleRecord, GoalError> {
    let item = payload["schedules"]
        .as_array()
        .and_then(|items| items.iter().find(|i| i["id"].as_str() == Some(schedule_id)))
        .ok_or_else(|| {
            GoalError::Runtime(format!(
                "paused schedule `{schedule_id}` missing from response"
            ))
        })?;
    Ok(ScheduleRecord {
        id: item["id"].as_str().unwrap_or(schedule_id).to_string(),
        name: item["name"].as_str().unwrap_or_default().to_string(),
        schedule_expr: item["schedule_expr"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        prompt: item["prompt"].as_str().unwrap_or_default().to_string(),
        enabled: item["enabled"].as_bool().unwrap_or(false),
        revision: item["revision"].as_u64(),
        last_run_id: item["last_run_id"].as_str().map(str::to_string),
        run_count: item["run_count"].as_u64(),
    })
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
            target_dcc: Option<String>,
            run_seq: u64,
            inbox: usize,
            refuse_next_stop: bool,
            conflict_next_stop: bool,
            drop_next_run_response: bool,
            reject_first_run_response_for_key: Option<String>,
            unauthorized_next_run: bool,
            ut1_status: String,
            fallback_cancels: usize,
            runs: std::collections::HashMap<String, (String, String)>,
            idem: std::collections::HashMap<String, (String, serde_json::Value)>,
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            enabled: true,
            target_dcc: Some("blender".into()),
            ut1_status: "completed".into(),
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
                            let req_ut = parsed["user_task"].clone();
                            if let Some((existing_run, existing_ut)) =
                                st.idem.get(&idem_key).cloned()
                            {
                                if existing_ut != req_ut {
                                    (
                                        "409 Conflict",
                                        serde_json::json!({
                                            "error": "idempotency key reused with different user_task"
                                        }),
                                    )
                                } else {
                                    (
                                        "200 OK",
                                        serde_json::json!({
                                            "run_id": existing_run,
                                            "user_task_id": "ut-1",
                                            "session_id": "sess-1",
                                            "status": "completed"
                                        }),
                                    )
                                }
                            } else {
                                if st.unauthorized_next_run {
                                    st.unauthorized_next_run = false;
                                    (
                                        "401 Unauthorized",
                                        serde_json::json!({"error":"unauthorized"}),
                                    )
                                } else {
                                    st.run_seq += 1;
                                    let run_id = format!("run-{}", st.run_seq);
                                    let intent = parsed["user_task"]["intent"]
                                        .as_str()
                                        .unwrap_or("new")
                                        .to_string();
                                    if intent == "reopen" {
                                        st.ut1_status = "queued".into();
                                    }
                                    let silent = parsed["notification"].as_str() == Some("silent");
                                    if !silent {
                                        st.inbox += 1;
                                    }
                                    st.runs.insert(run_id.clone(), (intent, "completed".into()));
                                    if !idem_key.is_empty() {
                                        st.idem.insert(idem_key.clone(), (run_id.clone(), req_ut));
                                    }
                                    if st.drop_next_run_response {
                                        st.drop_next_run_response = false;
                                        // Simulate accepted request whose HTTP response is lost in transit.
                                        drop(stream);
                                        continue;
                                    }
                                    if st.reject_first_run_response_for_key.as_deref()
                                        == Some(&idem_key)
                                    {
                                        st.reject_first_run_response_for_key = None;
                                        (
                                            "500 Internal Server Error",
                                            serde_json::json!({"error":"simulated transient failure"}),
                                        )
                                    } else {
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
                        ("GET", p)
                            if p == "/api/v1/user-tasks"
                                || p.starts_with("/api/v1/user-tasks?") =>
                        {
                            (
                                "200 OK",
                                serde_json::json!({
                                    "items": [{
                                        "id": "ut-1",
                                        "status": "completed"
                                    }],
                                    "limit": 100,
                                    "offset": 0
                                }),
                            )
                        }
                        ("GET", "/api/v1/user-tasks/ut-1") => (
                            "200 OK",
                            serde_json::json!({
                                "task": {"id": "ut-1", "status": st.ut1_status}
                            }),
                        ),
                        ("POST", p) if p.starts_with("/api/v1/runs/") && p.ends_with("/cancel") => {
                            st.fallback_cancels += 1;
                            let run_id = p
                                .trim_start_matches("/api/v1/runs/")
                                .trim_end_matches("/cancel");
                            if let Some(entry) = st.runs.get_mut(run_id) {
                                entry.1 = "cancelled".into();
                            }
                            (
                                "200 OK",
                                serde_json::json!({"run_id": run_id, "status": "cancelled"}),
                            )
                        }
                        ("POST", p)
                            if p.starts_with("/api/v1/personal/codex/runs/")
                                && p.ends_with("/steer") =>
                        {
                            let run_id = p
                                .trim_start_matches("/api/v1/personal/codex/runs/")
                                .trim_end_matches("/steer");
                            if st.conflict_next_stop {
                                st.conflict_next_stop = false;
                                (
                                    "409 Conflict",
                                    serde_json::json!({
                                        "error": "idempotency key reused with different payload"
                                    }),
                                )
                            } else if st.refuse_next_stop {
                                st.refuse_next_stop = false;
                                (
                                    "202 Accepted",
                                    serde_json::json!({
                                        "outcome": "refused",
                                        "cancelled_previous": false,
                                        "control": {
                                            "action": "stop",
                                            "status": "refused",
                                            "run_id": run_id,
                                            "reason": "run already completed"
                                        }
                                    }),
                                )
                            } else {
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
                                    "target_dcc": st.target_dcc,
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
                                // Match CueMesh aad6388d: omitted target_dcc clears stored value.
                                st.target_dcc = parsed["target_dcc"].as_str().map(str::to_string);
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "schedules": [{
                                            "id": "sched-1",
                                            "name": parsed["name"],
                                            "schedule_expr": parsed["schedule_expr"],
                                            "prompt": parsed["prompt"],
                                            "target_dcc": st.target_dcc,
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

        // 1a. Positive control: non-silent completion produces exactly 1 inbox item.
        let mut non_silent_trigger = sample_trigger();
        non_silent_trigger.idempotency_key = "idem-nonsilent".into();
        let r_ctrl = auth_a
            .submit_goal(GoalSubmitRequest {
                goal: sample_goal(),
                trigger: non_silent_trigger,
                content: "initial non-silent check".into(),
                notification: notification_mode_for_evidence(false),
                user_task: None,
            })
            .await
            .unwrap();
        assert_eq!(r_ctrl.run_id, "run-1");
        assert_eq!(auth_a.inbox_count().await.unwrap(), 1);

        // 1b. Submit silent goal -> real receipt + Idempotency-Key dedup + inbox stays at 1.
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
        assert_eq!(r1.run_id, "run-2");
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
        assert_eq!(auth_a.inbox_count().await.unwrap(), 1);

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
        // Seed target_dcc directly on the server (simulating an existing DCC-bound schedule).
        state.lock().unwrap().target_dcc = Some("blender".into());
        let paused = auth_a.pause_schedule(sched.clone(), 1).await.unwrap();
        assert_eq!(paused.revision, Some(2));
        assert!(!paused.enabled);
        assert_eq!(
            state.lock().unwrap().target_dcc.as_deref(),
            Some("blender"),
            "pause_schedule must preserve existing target_dcc"
        );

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

        // 5a. Refused stop returns Conflict error with reason and never falls back to cancel_run.
        state.lock().unwrap().refuse_next_stop = true;
        let refused = auth_b
            .cancel_run(r1.run_id.clone(), Some("stop-refused".into()))
            .await;
        match refused {
            Err(GoalError::Upstream(ServiceError::Conflict { reason })) => {
                assert!(
                    reason.contains("run already completed"),
                    "expected control.reason in error, got: {reason}"
                );
            }
            other => panic!("expected Conflict error for refused stop, got: {other:?}"),
        }
        assert_eq!(state.lock().unwrap().fallback_cancels, 0);

        // 5a-2. Authoritative HTTP 409 Conflict from steer_stop propagates unchanged without fallback.
        state.lock().unwrap().conflict_next_stop = true;
        let conflicted = auth_b
            .cancel_run(r1.run_id.clone(), Some("stop-conflict".into()))
            .await;
        assert!(matches!(
            conflicted,
            Err(GoalError::Upstream(ServiceError::Conflict { .. }))
        ));
        assert_eq!(state.lock().unwrap().fallback_cancels, 0);

        // 5b. Completed-alias guard blocks a different goal at the submit boundary (in-session).
        let mut known_aliases = HashMap::new();
        known_aliases.insert(
            "daily".to_string(),
            ObservedAlias {
                user_task_id: "ut-1".into(),
                goal_id: "goal-1".into(),
            },
        );
        let mut other_goal = sample_goal();
        other_goal.id = "goal-2".into();
        let mut other_trigger = sample_trigger();
        other_trigger.goal_id = "goal-2".into();
        other_trigger.idempotency_key = "idem-alias-reuse".into();
        assert!(matches!(
            auth_b
                .submit_goal_checked(
                    GoalSubmitRequest {
                        goal: other_goal,
                        trigger: other_trigger,
                        content: "unrelated goal".into(),
                        notification: NotificationMode::Default,
                        user_task: Some(UserTaskHint {
                            intent: UserTaskIntent::New,
                            alias: Some("DAILY".into()),
                            target_id: None,
                            summary: None,
                        }),
                    },
                    &known_aliases,
                )
                .await,
            Err(GoalError::CompletedAliasReuse(_))
        ));

        // 5b-2. Idempotent retry preserves the original UserTaskHint before state-dependent rewrite.
        let mut retry_trigger = sample_trigger();
        retry_trigger.idempotency_key = "idem-alias-first".into();
        let first_hint = UserTaskHint {
            intent: UserTaskIntent::New,
            alias: Some("daily".into()),
            target_id: None,
            summary: None,
        };
        let submitted_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        submitted_hints.lock().unwrap().insert(
            retry_trigger.idempotency_key.clone(),
            CachedHint {
                operation: HintOperation::Submit,
                goal_id: Some("goal-1".into()),
                target_id: None,
                hint: first_hint.clone(),
                pending: 0,
                may_have_accepted: false,
            },
        );
        let (retry_receipt, replayed_hint) = auth_b
            .submit_goal_checked_with_hints(
                GoalSubmitRequest {
                    goal: sample_goal(),
                    trigger: retry_trigger,
                    content: "check rig".into(),
                    notification: NotificationMode::Silent,
                    user_task: Some(first_hint.clone()),
                },
                &known_aliases,
                &submitted_hints,
            )
            .await
            .unwrap();
        assert_eq!(replayed_hint.as_ref(), Some(&first_hint));
        assert_eq!(retry_receipt.user_task_id.as_deref(), Some("ut-1"));

        // 5b-3. With an empty session map and a CueMesh-faithful `/api/v1/user-tasks`
        //       list (no `alias` field), the lookup succeeds cleanly without fabricating ownership.
        let mut empty_map_trigger = sample_trigger();
        empty_map_trigger.idempotency_key = "idem-empty-session-map".into();
        let empty_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (empty_map_receipt, _) = auth_b
            .submit_goal_checked_with_hints(
                GoalSubmitRequest {
                    goal: sample_goal(),
                    trigger: empty_map_trigger,
                    content: "new session check".into(),
                    notification: NotificationMode::Silent,
                    user_task: Some(first_hint),
                },
                &HashMap::new(),
                &empty_hints,
            )
            .await
            .unwrap();
        assert_eq!(empty_map_receipt.user_task_id.as_deref(), Some("ut-1"));

        // 5b-4. GoalResume caches the resolved Reopen hint BEFORE dispatch:
        //       first attempt is accepted by CueMesh (flipping ut-1 to queued) but drops the response;
        //       retry sees queued status on the server yet replays Reopen without conflict.
        let resume_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        state.lock().unwrap().ut1_status = "completed".into();
        state.lock().unwrap().drop_next_run_response = true;
        let dropped = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                "idem-reopen-hint".into(),
                "ut-1".into(),
                "completed",
                Some("daily".into()),
                &resume_hints,
            )
            .await;
        assert!(matches!(
            dropped,
            Err(GoalError::Upstream(ServiceError::Transport { .. }))
        ));
        assert_eq!(state.lock().unwrap().ut1_status, "queued");
        let (reopen_retry, retry_hint) = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                "idem-reopen-hint".into(),
                "ut-1".into(),
                "queued",
                Some("daily".into()),
                &resume_hints,
            )
            .await
            .unwrap();
        assert_eq!(retry_hint.intent, UserTaskIntent::Reopen);
        assert_eq!(reopen_retry.user_task_id.as_deref(), Some("ut-1"));

        // 5b-5. Reusing a resume key already bound to ut-1 for a different task (ut-2) fails closed.
        let cross_task = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                "idem-reopen-hint".into(),
                "ut-2".into(),
                "queued",
                Some("daily".into()),
                &resume_hints,
            )
            .await;
        assert!(matches!(
            cross_task,
            Err(GoalError::Upstream(ServiceError::Conflict { .. }))
        ));

        // 5b-6. Overlapping retry across status transition sends the winning cached Reopen hint.
        let race_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        race_hints.lock().unwrap().insert(
            "idem-reopen-hint".into(),
            CachedHint {
                operation: HintOperation::ResumeOrReopen,
                goal_id: None,
                target_id: Some("ut-1".into()),
                pending: 0,
                may_have_accepted: false,
                hint: UserTaskHint {
                    intent: UserTaskIntent::Reopen,
                    alias: Some("daily".into()),
                    target_id: Some("ut-1".into()),
                    summary: None,
                },
            },
        );
        let (race_receipt, race_hint) = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                "idem-reopen-hint".into(),
                "ut-1".into(),
                "queued",
                Some("daily".into()),
                &race_hints,
            )
            .await
            .unwrap();
        assert_eq!(race_hint.intent, UserTaskIntent::Reopen);
        assert_eq!(race_receipt.run_id, reopen_retry.run_id);

        // 5b-7. A definitive rejection can evict a cached key, so a subsequent
        //       resume for a different task with the same key must refuse to replay
        //       the evicted task's Hint (cross-task race after cache eviction).
        let evictable_key = "idem-evict-then-cross-task";
        let evictable_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        state.lock().unwrap().ut1_status = "completed".into();
        state.lock().unwrap().unauthorized_next_run = true;
        let saved_ut1_status = state.lock().unwrap().ut1_status.clone();
        let rejected = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                evictable_key.into(),
                "ut-1".into(),
                "completed",
                Some("daily".into()),
                &evictable_hints,
            )
            .await;
        assert!(matches!(
            rejected,
            Err(GoalError::Upstream(ServiceError::Unauthorized { .. }))
        ));
        assert!(!evictable_hints.lock().unwrap().contains_key(evictable_key));
        let cross_task_after_eviction = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen other task".into(),
                evictable_key.into(),
                "ut-2".into(),
                "completed",
                Some("daily".into()),
                &evictable_hints,
            )
            .await;
        assert!(cross_task_after_eviction.is_ok());
        state.lock().unwrap().ut1_status = saved_ut1_status;

        // 5b-8. Reusing a GoalSubmit key for GoalResume (and vice versa) fails closed,
        //       even when both operations target the same task.
        let mut shared_trigger = sample_trigger();
        shared_trigger.idempotency_key = "idem-shared-across-operations".into();
        let shared_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let resubmit_hint = UserTaskHint {
            intent: UserTaskIntent::New,
            alias: None,
            target_id: Some("ut-1".into()),
            summary: None,
        };
        let (_, submitted_hint) = auth_b
            .submit_goal_checked_with_hints(
                GoalSubmitRequest {
                    goal: sample_goal(),
                    trigger: shared_trigger.clone(),
                    content: "submit task".into(),
                    notification: NotificationMode::Silent,
                    user_task: Some(resubmit_hint),
                },
                &HashMap::new(),
                &shared_hints,
            )
            .await
            .unwrap();
        assert_eq!(submitted_hint.as_ref().unwrap().intent, UserTaskIntent::New);
        let resume_on_submit_key = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                shared_trigger.idempotency_key.clone(),
                "ut-1".into(),
                "completed",
                None,
                &shared_hints,
            )
            .await;
        assert!(matches!(
            resume_on_submit_key,
            Err(GoalError::Upstream(ServiceError::Conflict { .. }))
        ));
        let resume_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (_, resume_cached) = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen task".into(),
                "idem-resume-only".into(),
                "ut-1".into(),
                "completed",
                None,
                &resume_hints,
            )
            .await
            .unwrap();
        assert_eq!(resume_cached.intent, UserTaskIntent::Reopen);
        let resume_entry = resume_hints.lock().unwrap()["idem-resume-only"].clone();
        let submit_on_resume_key = auth_b
            .submit_goal_checked_with_hints(
                GoalSubmitRequest {
                    goal: sample_goal(),
                    trigger: shared_trigger.clone(),
                    content: "submit task".into(),
                    notification: NotificationMode::Silent,
                    user_task: None,
                },
                &HashMap::new(),
                &std::sync::Arc::new(std::sync::Mutex::new(HashMap::from([(
                    shared_trigger.idempotency_key.clone(),
                    resume_entry,
                )]))),
            )
            .await;
        assert!(matches!(
            submit_on_resume_key,
            Err(GoalError::Upstream(ServiceError::Conflict { .. }))
        ));

        // 5b-9. Retrying the same idempotency key under a different goal_id fails closed
        //       instead of assigning the cached task's ownership to the other goal.
        let mut different_goal = sample_goal();
        different_goal.id = "goal-B".into();
        let mut different_trigger = sample_trigger();
        different_trigger.idempotency_key = "idem-goal-bound".into();
        let goal_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        auth_b
            .submit_goal_checked_with_hints(
                GoalSubmitRequest {
                    goal: sample_goal(),
                    trigger: different_trigger.clone(),
                    content: "goal A submission".into(),
                    notification: NotificationMode::Silent,
                    user_task: Some(UserTaskHint {
                        intent: UserTaskIntent::New,
                        alias: None,
                        target_id: None,
                        summary: None,
                    }),
                },
                &HashMap::new(),
                &goal_hints,
            )
            .await
            .unwrap();
        different_goal.scope = "workspace.read".into();
        let mut wrong_trigger = different_trigger.clone();
        wrong_trigger.goal_id = "goal-B".into();
        wrong_trigger.requested_scope = "workspace.read".into();
        let wrong_goal_retry = auth_b
            .submit_goal_checked_with_hints(
                GoalSubmitRequest {
                    goal: different_goal,
                    trigger: wrong_trigger,
                    content: "goal A submission".into(),
                    notification: NotificationMode::Silent,
                    user_task: None,
                },
                &HashMap::new(),
                &goal_hints,
            )
            .await;
        assert!(
            matches!(
                wrong_goal_retry,
                Err(GoalError::Upstream(ServiceError::Conflict { .. }))
            ),
            "wrong-goal replay must fail closed, got {wrong_goal_retry:?}"
        );
        assert_eq!(goal_hints.lock().unwrap().len(), 1);

        // 5b-10. An accepted replay whose response is lost must keep the shared hint
        //        when the initial attempt later fails definitively.
        let overlap_key = "idem-overlap-accepted-replay";
        let overlap_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        state.lock().unwrap().ut1_status = "completed".into();
        state.lock().unwrap().reject_first_run_response_for_key = Some(overlap_key.to_string());
        let initial = auth_b.resume_or_reopen_with_hints(
            None,
            "reopen overlap".into(),
            overlap_key.into(),
            "ut-1".into(),
            "completed",
            Some("daily".into()),
            &overlap_hints,
        );
        let overlapping = auth_b.resume_or_reopen_with_hints(
            None,
            "reopen overlap".into(),
            overlap_key.into(),
            "ut-1".into(),
            "completed",
            Some("daily".into()),
            &overlap_hints,
        );
        let (initial_result, overlapping_result) = tokio::join!(initial, overlapping);
        let results = [initial_result, overlapping_result];
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(GoalError::Upstream(ServiceError::Transport { .. }))))
                .count(),
            1,
            "exactly one overlapping attempt must hit the injected 500: {results:?}"
        );
        let accepted = results
            .iter()
            .find_map(|r| r.as_ref().ok())
            .expect("the other overlapping attempt must be accepted");
        assert_eq!(accepted.1.intent, UserTaskIntent::Reopen);
        assert!(
            overlap_hints.lock().unwrap()[overlap_key].may_have_accepted,
            "accepted attempts must keep the shared hint alive"
        );
        let overlapping_receipt = accepted.0.clone();
        // A fresh key with no cached claim lets us exercise the lost-response path
        // for a Reopen hint that must survive a simultaneous definitive rejection.
        let lost_key = "idem-overlap-lost-response";
        state.lock().unwrap().ut1_status = "completed".into();
        state.lock().unwrap().drop_next_run_response = true;
        let dropped_replay = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen overlap".into(),
                lost_key.into(),
                "ut-1".into(),
                "queued",
                Some("daily".into()),
                &overlap_hints,
            )
            .await;
        assert!(
            matches!(
                dropped_replay,
                Err(GoalError::Upstream(ServiceError::Transport { .. }))
            ),
            "dropped accepted replay must return Transport, got {dropped_replay:?}"
        );
        let (recovered, recovered_hint) = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen overlap".into(),
                lost_key.into(),
                "ut-1".into(),
                "queued",
                Some("daily".into()),
                &overlap_hints,
            )
            .await
            .unwrap();
        assert_eq!(recovered_hint.intent, UserTaskIntent::Reopen);
        assert_eq!(recovered.user_task_id, overlapping_receipt.user_task_id);

        // 5b-11. A definitive rejection (401) followed by an accepted replay under the
        //        same key must keep the cached hint; only all-definitive-rejection evicts.
        let mixed_key = "idem-definitive-rejection-plus-accepted-replay";
        let mixed_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        state.lock().unwrap().ut1_status = "completed".into();
        {
            // Another attempt sharing this claim is still in flight.
            let mut entries = mixed_hints.lock().unwrap();
            entries.insert(
                mixed_key.to_string(),
                CachedHint {
                    operation: HintOperation::ResumeOrReopen,
                    goal_id: None,
                    target_id: Some("ut-1".into()),
                    hint: UserTaskHint {
                        intent: UserTaskIntent::Reopen,
                        alias: Some("daily".into()),
                        target_id: Some("ut-1".into()),
                        summary: None,
                    },
                    pending: 1,
                    may_have_accepted: false,
                },
            );
        }
        state.lock().unwrap().unauthorized_next_run = true;
        let definitive = auth_b
            .resume_or_reopen_with_hints(
                None,
                "reopen mixed".into(),
                mixed_key.into(),
                "ut-1".into(),
                "completed",
                Some("daily".into()),
                &mixed_hints,
            )
            .await;
        assert!(matches!(
            definitive,
            Err(GoalError::Upstream(ServiceError::Unauthorized { .. }))
        ));
        assert!(
            mixed_hints.lock().unwrap().contains_key(mixed_key),
            "definitive rejection must not evict while another attempt is pending"
        );
        assert_eq!(mixed_hints.lock().unwrap()[mixed_key].pending, 1);
        release_cached_hint(&mixed_hints, mixed_key, false);
        assert!(
            mixed_hints.lock().unwrap()[mixed_key].may_have_accepted,
            "accepted/lost-response outcome must keep the shared hint"
        );
        release_cached_hint(&mixed_hints, mixed_key, true);
        assert!(
            mixed_hints.lock().unwrap().contains_key(mixed_key),
            "a single definitive rejection must never evict an accepted claim"
        );

        // All attempts definitively rejected -> cache entry evicted.
        let all_reject_key = "idem-all-definitive-rejections";
        let all_reject_hints = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        state.lock().unwrap().unauthorized_next_run = true;
        assert!(matches!(
            auth_b
                .resume_or_reopen_with_hints(
                    None,
                    "reopen rejected".into(),
                    all_reject_key.into(),
                    "ut-1".into(),
                    "completed",
                    Some("daily".into()),
                    &all_reject_hints,
                )
                .await,
            Err(GoalError::Upstream(ServiceError::Unauthorized { .. }))
        ));
        assert!(
            !all_reject_hints
                .lock()
                .unwrap()
                .contains_key(all_reject_key)
        );

        // 5c. Explicit cancel + reopen generates a new run_id.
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
