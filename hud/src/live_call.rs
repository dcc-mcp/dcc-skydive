//! One CueMesh conversation across RTC and typed requests. No tokens in the WebView.
use crate::{
    Emit,
    audio_io::{Capture, Speaker, rms},
    voice::Mode,
    webrtc_peer::Peer,
};
use anyhow::{Context, Result, bail, ensure};
use dcc_skydive::cuemesh::{Client, checked_id};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    sync::{Mutex, watch},
    time::{sleep, timeout},
};

mod setup;

#[derive(Clone, Default)]
pub struct Conversation {
    pub host: crate::host::Host,
    pub choice: crate::host::Choice,
    pub audio_session: crate::helium::AudioSession,
    // This only affects the dialled call. A cloned conversation retains the
    // account and session while delegating all physical input to one CUA loop.
    pub computer: bool,
    contract: Arc<Mutex<Option<(String, crate::host::Choice)>>>,
    session: Arc<Mutex<Option<BoundSession>>>,
    router_session: Arc<Mutex<Option<BoundSession>>>,
    visual_session: Arc<Mutex<Option<BoundSession>>>,
    fresh: bool,
}
struct BoundSession {
    id: String,
    account: String,
    client: Client,
    computer_profile: bool,
    verified_at: Instant,
    dirty: bool,
}

const CHIME_BLANK_FRAMES: usize = 24;
const HANDSHAKE_TTL: Duration = Duration::from_secs(60);

fn explicit_cuemesh_env() -> bool {
    [
        "CUEMESH_API_URL",
        "CUEMESH_TOKEN",
        "DCC_BUDDY_SESSION",
        "CUEMESH_DIR",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

fn should_skip_warm_session(
    choice: &crate::host::Choice,
    computer: bool,
    desktop: bool,
    explicit_env: bool,
) -> bool {
    !computer && choice.agent == "codex" && !desktop && !explicit_env
}

fn chime_blank_frames(sounds_enabled: bool, output_muted: bool) -> usize {
    if sounds_enabled && !output_muted {
        CHIME_BLANK_FRAMES
    } else {
        0
    }
}

pub(crate) fn one_instance(data: &Value, pid: u32) -> Result<Value> {
    let targets: Vec<_> = data["instances"]
        .as_array()
        .context(tr!("voice.call.dcc_registry_missing"))?
        .iter()
        .filter(|i| i["host_pid"] == pid && i["instance_type"] == "gui")
        .collect();
    ensure!(
        pid > 0 && targets.len() == 1,
        "{}",
        tr!("voice.call.dcc_instance_missing")
    );
    let target = targets[0];
    let app = checked_id(
        target["app"]
            .as_str()
            .context(tr!("voice.call.dcc_target_app_missing"))?,
    )?;
    let id = checked_id(
        target["id"]
            .as_str()
            .context(tr!("voice.call.dcc_target_id_missing"))?,
    )?;
    Ok(json!({"app":app,"instanceId":id,"pid":pid}))
}

fn validate_answer(
    answer: &Value,
    session: &str,
    target: &Option<Value>,
    call: &str,
) -> Result<String> {
    ensure!(
        answer["sessionId"] == session && answer.get("dccTarget") == target.as_ref(),
        "{}",
        tr!("voice.call.answer_mismatch")
    );
    ensure!(
        answer["eventsUrl"] == format!("/api/v1/live/sessions/{call}/events"),
        "{}",
        tr!("voice.call.events_path_invalid")
    );
    let sdp = answer["sdp"]
        .as_str()
        .context(tr!("voice.call.answer_missing"))?;
    ensure!(
        sdp.starts_with("v=0") && sdp.contains("m=audio"),
        "{}",
        tr!("voice.call.answer_invalid")
    );
    Ok(sdp.to_owned())
}

#[derive(Default)]
struct PlaybackGate {
    interrupted: bool,
    heard_new_speech: bool,
    last_response: Option<String>,
    generating: bool,
}

impl PlaybackGate {
    fn interrupt(&mut self) {
        self.interrupted = true;
        self.heard_new_speech = false;
    }
    fn cancel_target(&mut self) -> Option<&str> {
        if !std::mem::take(&mut self.generating) {
            return None;
        }
        self.last_response.as_deref()
    }
    fn admit(&mut self, event: &Value) -> bool {
        match event["type"].as_str() {
            Some("input_audio_buffer.speech_started") => self.heard_new_speech = true,
            Some("response.done")
                if self.last_response.as_deref() == event["response"]["id"].as_str() =>
            {
                self.generating = false;
            }
            Some("response.created") => {
                let Some(id) = event["response"]["id"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 256)
                else {
                    return false;
                };
                if self.last_response.as_deref() == Some(id)
                    || (self.interrupted && !self.heard_new_speech)
                {
                    return false;
                }
                self.last_response = Some(id.to_owned());
                self.generating = true;
                self.interrupted = false;
                self.heard_new_speech = false;
                return true;
            }
            _ => {}
        }
        false
    }
}

impl Conversation {
    pub fn new_chat(&mut self) {
        self.contract = Arc::default();
        self.session = Arc::default();
        self.router_session = Arc::default();
        self.visual_session = Arc::default();
        self.audio_session = Default::default();
        self.fresh = true;
    }
    pub fn choose(&mut self, choice: crate::host::Choice) {
        let agent_changed = self.choice.agent != choice.agent;
        if self.choice != choice {
            self.contract = Arc::default();
            // Keep the active CueMesh session alive when only switching model /
            // effort / tier within the same runtime so conversation memory is
            // preserved and the next turn incurs zero session-creation stall.
            if agent_changed {
                self.session = Arc::default();
                self.router_session = Arc::default();
                self.visual_session = Arc::default();
                self.audio_session = Default::default();
            }
        }
        self.choice = choice;
    }

    /// Pre-warm the CueMesh daemon connection and runtime session asynchronously
    /// (on partial speech or right after changing settings) so handoff latency
    /// is hidden before the user finishes speaking.
    pub fn warm_in_background(&self) {
        if crate::host::local_only() || crate::helium::selected(&self.choice) {
            return;
        }
        // Standalone Codex without explicit service overrides may later dial a
        // Computer Use call that requires the dedicated native planner profile.
        // Avoid pre-binding the ordinary service here when `computer` is unset.
        if should_skip_warm_session(
            &self.choice,
            self.computer,
            self.host.desktop.is_some(),
            explicit_cuemesh_env(),
        ) {
            return;
        }
        let clone = self.clone();
        tokio::spawn(async move {
            let silent: Emit = Arc::new(|_| {});
            let _ = tokio::join!(
                clone.attach(None, &silent),
                clone.attach_router(&silent),
                clone.attach_visual(&silent),
            );
        });
    }

    /// Forget a fenced router session so the next classification opens a new one.
    pub async fn drop_router_session(&self) {
        *self.router_session.lock().await = None;
    }

    /// Reuse a clean pre-warmed visual session without cold-start latency; only
    /// drop it when a previous visual task already consumed it.
    pub async fn prepare_fresh_visual_session(&self) {
        let mut slot = self.visual_session.lock().await;
        match slot.as_mut() {
            Some(active) if !active.dirty => active.dirty = true,
            _ => *slot = None,
        }
    }

    /// Replace a consumed visual session in the background so the next task
    /// begins on an already-warm, clean context.
    pub fn recycle_visual_session_in_background(&self) {
        if crate::host::local_only()
            || crate::helium::selected(&self.choice)
            || !self.computer
            || self.host.desktop.is_some()
            || std::env::var_os("DCC_BUDDY_SESSION").is_some()
        {
            return;
        }
        let clone = self.clone();
        tokio::spawn(async move {
            let should_recycle = {
                let mut slot = clone.visual_session.lock().await;
                if slot.as_ref().is_some_and(|s| s.dirty) {
                    *slot = None;
                    true
                } else {
                    false
                }
            };
            if should_recycle {
                let silent: Emit = Arc::new(|_| {});
                let _ = clone.attach_visual(&silent).await;
            }
        });
    }

    /// Dedicated CueMesh session for visual Computer Use steps so image turns
    /// never bloat the live-call session, drift its JSON setup contract, or
    /// collide with voice turns via HTTP 409.
    pub async fn attach_visual(&self, emit: &Emit) -> Result<(Client, String)> {
        if self.host.desktop.is_some()
            || std::env::var_os("DCC_BUDDY_SESSION").is_some()
            || crate::helium::selected(&self.choice)
        {
            let (client, id, _) = self.attach(None, emit).await?;
            return Ok((client, id));
        }
        let want_computer = self.computer;
        let mut slot = self.visual_session.lock().await;
        let reusable = slot
            .as_ref()
            .is_some_and(|active| !want_computer || active.computer_profile);
        if reusable
            && let Some(active) = slot.as_ref()
            && active.verified_at.elapsed() < HANDSHAKE_TTL
        {
            return Ok((active.client.clone(), active.id.clone()));
        }
        let client = if reusable {
            slot.as_ref()
                .expect("reusable visual session")
                .client
                .clone()
        } else {
            self.host
                .start_conversation(&self.choice, want_computer)
                .await?
        };
        let identity = client.handshake().await?;
        let account = format!(
            "{}:{}",
            identity.account.account_id, identity.account.subject_id
        );
        if let Some(active) = slot.as_mut().filter(|_| reusable) {
            ensure!(
                active.account == account,
                "{}",
                tr!("voice.call.account_changed")
            );
            active.verified_at = Instant::now();
            return Ok((client, active.id.clone()));
        }
        let agent = self.choice.agent.clone();
        crate::host::wait_for_agent(&client, &agent, emit).await?;
        let session = client.open_session(None, &agent).await?;
        ensure!(
            session.agent_id.is_empty() || session.agent_id == agent,
            "{}",
            tr!("voice.call.session_wrong_agent")
        );
        checked_id(&session.id)?;
        *slot = Some(BoundSession {
            id: session.id.clone(),
            account,
            client: client.clone(),
            computer_profile: want_computer,
            verified_at: Instant::now(),
            dirty: false,
        });
        Ok((client, session.id))
    }

    /// Dedicated lightweight session for full-duplex semantic turn routing so
    /// mid-execution speech classification never blocks behind an active VLM turn.
    pub async fn attach_router(&self, emit: &Emit) -> Result<(Client, String)> {
        if crate::helium::selected(&self.choice) {
            let (client, id, _) = self.attach(None, emit).await?;
            return Ok((client, id));
        }
        let mut slot = self.router_session.lock().await;
        if let Some(active) = slot.as_ref()
            && active.verified_at.elapsed() < HANDSHAKE_TTL
        {
            return Ok((active.client.clone(), active.id.clone()));
        }
        let client = match slot.as_ref() {
            Some(active) => active.client.clone(),
            None => {
                self.host
                    .start_conversation(&self.choice, self.computer)
                    .await?
            }
        };
        let identity = client.handshake().await?;
        let account = format!(
            "{}:{}",
            identity.account.account_id, identity.account.subject_id
        );
        if let Some(active) = slot.as_mut() {
            ensure!(
                active.account == account,
                "{}",
                tr!("voice.call.account_changed")
            );
            active.verified_at = Instant::now();
            return Ok((client, active.id.clone()));
        }
        let agent = self.choice.agent.clone();
        crate::host::wait_for_agent(&client, &agent, emit).await?;
        let session = client.open_session(None, &agent).await?;
        ensure!(
            session.agent_id.is_empty() || session.agent_id == agent,
            "{}",
            tr!("voice.call.router_wrong_agent")
        );
        checked_id(&session.id)?;
        *slot = Some(BoundSession {
            id: session.id.clone(),
            account,
            client: client.clone(),
            computer_profile: self.computer,
            verified_at: Instant::now(),
            dirty: false,
        });
        Ok((client, session.id))
    }
    pub async fn attach(
        &self,
        pid: Option<u32>,
        emit: &Emit,
    ) -> Result<(Client, String, Option<Value>)> {
        let want_computer = self.computer && pid.is_none();
        let mut slot = self.session.lock().await;
        let reusable = slot
            .as_ref()
            .is_some_and(|active| !want_computer || active.computer_profile);
        let client = if reusable {
            slot.as_ref()
                .expect("reusable bound session")
                .client
                .clone()
        } else {
            self.host
                .start_conversation(&self.choice, want_computer)
                .await?
        };
        let identity = client.handshake().await?;
        if crate::helium::selected(&self.choice) {
            crate::helium::register(&client).await?;
        }
        let account = format!(
            "{}:{}",
            identity.account.account_id, identity.account.subject_id
        );
        let id = if let Some(active) = slot.as_ref().filter(|_| reusable) {
            ensure!(
                active.account == account,
                "{}",
                tr!("voice.call.account_changed")
            );
            active.id.clone()
        } else {
            let agent = self.choice.agent.clone();
            let requested = if self.fresh {
                None
            } else {
                match &self.host.desktop {
                    Some(d) if d.choice.agent == agent => d.session.clone(),
                    Some(_) => None,
                    None => (agent == crate::host::Choice::initial().agent)
                        .then(|| std::env::var("DCC_BUDDY_SESSION").ok())
                        .flatten(),
                }
            };
            if let Some(ref value) = requested {
                checked_id(value)?;
            } else {
                crate::host::wait_for_agent(&client, &agent, emit).await?;
            }
            let session = client.open_session(requested.as_deref(), &agent).await?;
            ensure!(
                session.agent_id.is_empty() || session.agent_id == agent,
                "{}",
                tr!("voice.call.session_wrong_agent")
            );
            checked_id(&session.id)?;
            ensure!(
                requested.is_none_or(|s| s == session.id),
                "{}",
                tr!("voice.call.session_mismatch")
            );
            *slot = Some(BoundSession {
                id: session.id.clone(),
                account,
                client: client.clone(),
                computer_profile: want_computer,
                verified_at: Instant::now(),
                dirty: false,
            });
            session.id
        };
        if crate::helium::selected(&self.choice) {
            crate::helium::configure(&client, &id, &self.choice).await?;
            emit(json!({
                "op": "status",
                "message": tr!("voice.call.helium_confirmed", effort = self.choice.effort)
            }));
        }
        emit(json!({"op":"session","id":id}));
        let target = if let Some(pid) = pid {
            Some(one_instance(
                &client.get("/api/v1/dcc/instances").await?,
                pid,
            )?)
        } else {
            None
        };
        Ok((client, id, target))
    }

    pub async fn text(
        &self,
        pid: Option<u32>,
        prompt: String,
        mut mode: watch::Receiver<Mode>,
        emit: &Emit,
    ) -> Result<()> {
        let (client, session, target) = self.attach(pid, emit).await?;
        let context = if let Some(t) = target {
            let id = t["instanceId"].as_str().unwrap();
            let ctx: Value = client
                .get(&format!("/api/v1/dcc/context?instance_id={id}"))
                .await?;
            ensure!(
                ctx["app"] == t["app"]
                    && ctx["attrs"]["gateway_session"] == id
                    && ctx["attrs"]["pid"] == t["pid"],
                "{}",
                tr!("voice.call.dcc_changed")
            );
            Some(ctx)
        } else {
            None
        };
        if mode.has_changed().unwrap_or(true) {
            return Ok(());
        }
        let run = client
            .scoped_run(&session, &prompt, context, self.choice.run_options())
            .await?;
        let id = checked_id(
            run["id"]
                .as_str()
                .context(tr!("voice.call.run_receipt_missing"))?,
        )?;
        ensure!(
            run["session_id"] == session,
            "{}",
            tr!("voice.call.run_session_mismatch")
        );
        emit(json!({"op":"status","message":format!("CueMesh · {id}")}));
        let began = Instant::now();
        let mut consecutive_errors = 0u32;
        loop {
            let wait = crate::decision::poll_delay(began.elapsed(), consecutive_errors);
            tokio::select! {
                biased;
                _=mode.changed()=>{
                    let reply=client.cancel_run(id).await?;
                    let status = reply["status"]
                        .as_str()
                        .map_or_else(|| tr!("voice.call.cancel_pending"), str::to_owned);
                    emit(json!({"op":"backend","message":tr!("voice.call.cancel_requested", id = id, status = status)}));
                    return Ok(())
                }
                outcome=async {
                    sleep(wait).await;
                    client.get::<Value>(&format!("/api/v1/runs/{id}")).await
                }=>{
                    let state = match outcome {
                        Ok(value) => {
                            consecutive_errors = 0;
                            value
                        }
                        Err(err)
                            if crate::decision::is_transient_poll_error(&err)
                                && consecutive_errors < crate::decision::MAX_TRANSIENT_POLL_RETRIES
                                && began.elapsed() < Duration::from_secs(900) =>
                        {
                            consecutive_errors += 1;
                            crate::timing::mark("text_poll_transient_retry");
                            continue;
                        }
                        Err(err) => return Err(err.into()),
                    };
                    ensure!(state["id"]==id && state["session_id"]==session,"{}",tr!("voice.call.run_identity_mismatch"));
                    match state["status"].as_str(){
                        Some("completed")=>{
                            let msg = state["output"]
                                .as_str()
                                .map_or_else(|| tr!("voice.call.run_empty_output"), str::to_owned);
                            emit(json!({"op":"assistant","message":msg}));
                            return Ok(())
                        }
                        Some("running"|"queued"|"pending")=>(),
                        _=>bail!("{}",tr!("voice.call.run_other_status", id = id, status = state["status"])),
                    }
                    ensure!(began.elapsed()<Duration::from_secs(900),"{}",tr!("voice.call.run_timeout", id = id));
                }
            }
        }
    }

    /// Prepare the existing agent conversation for this client's single
    /// executor protocol. No sample, microphone, visual information or local
    /// input is sent during this setup. The agent must acknowledge its role.
    async fn prepare_role(
        &self,
        session: &str,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
    ) -> Result<()> {
        if self.computer {
            let mut contract = self.contract.lock().await;
            if !contract
                .as_ref()
                .is_some_and(|(id, choice)| id == session && choice == &self.choice)
            {
                emit(json!({"op":"status","message":tr!("voice.call.computer_connecting")}));
                let answer =
                    crate::decision::ask(self, crate::computer::CALL_SETUP, None, mode, emit)
                        .await?;
                ensure!(
                    crate::computer::acknowledged(&answer),
                    "{}",
                    tr!("voice.call.agent_read_only_missing")
                );
                *contract = Some((session.to_owned(), self.choice.clone()));
                crate::timing::mark("voice_planner_ready");
            } else {
                crate::timing::mark("voice_planner_reused");
            }
        }
        Ok(())
    }

    /// Start a silent network connection after identity verification. Neither
    /// microphone frames nor playback are admitted until the planner is ready.
    pub async fn negotiate(
        &self,
        client: &Client,
        body: Value,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        on_answer: impl FnOnce(&Value) + Send,
    ) -> Result<Value> {
        ensure!(
            !self.computer || body.get("dccTarget").is_none(),
            "{}",
            tr!("voice.call.single_executor")
        );
        let session = body["sessionId"]
            .as_str()
            .context(tr!("voice.call.session_id_missing"))?
            .to_owned();
        let agent = self.clone();
        let sid = session.clone();
        let notify = emit.clone();
        let (answer, ready) = setup::connect(
            mode.clone(),
            async {
                let answer = client.negotiate(body).await?;
                crate::timing::mark("voice_service_answer");
                if mode.has_changed().is_ok()
                    && !matches!(*mode.borrow(), Mode::Stop | Mode::Hangup)
                {
                    on_answer(&answer);
                }
                Ok(answer)
            },
            move |mut stop| async move { agent.prepare_role(&sid, &mut stop, &notify).await },
        )
        .await?;
        if let Err(e) = ready {
            if answer["sessionId"] == session
                && answer["agentId"] == self.choice.agent
                && let Some(id) = answer["callId"]
                    .as_str()
                    .filter(|id| checked_id(id).is_ok())
                && client.end_call(id, false).await.is_err()
            {
                emit(json!({"op":"backend","message":tr!("voice.call.cancel_unconfirmed")}));
            }
            return Err(e);
        }
        Ok(answer)
    }
    pub fn offer(
        &self,
        session: &str,
        sdp: String,
        target: &Option<Value>,
        fixture: bool,
    ) -> Value {
        let managed = self.computer || crate::helium::selected(&self.choice);
        // The voice provider never inherits the execution model identifier.
        let mut body = json!({"sessionId":session,"agentId":self.choice.agent,"provider":"codex","sdp":sdp,
            "permissionMode":if managed||fixture{"read-only"}else{"approval"},"source":"dcc-buddy"});
        if self.computer {
            body["context"] = json!(
                "DCC Buddy Computer Use. Primary spoken languages: Simplified Chinese (zh-CN) and English (en-US). Always transcribe and respond in Simplified Chinese or English matching the user's speech; never switch to unrelated scripts (such as Devanagari, Nepali, or Hindi) on room noise, chimes, or unclear audio—if unclear, briefly ask in Simplified Chinese to repeat. The local client alone controls the authorized window. When the user speaks, acknowledge briefly and warmly. Never claim a desktop change, result or completion without independent client readback. Never speak JSON, paths or tool parameters."
            );
        } else {
            body["context"] = json!(
                "DCC Buddy Voice. Primary spoken languages: Simplified Chinese (zh-CN) and English (en-US). Always transcribe and reply in Simplified Chinese or English matching the user's speech; if background noise or unclear audio is heard, briefly ask in Simplified Chinese to repeat instead of switching to another language."
            );
        }
        if let Some(tag) = target {
            body["dccTarget"] = tag.clone()
        }
        for (key, value) in [
            ("model", &self.choice.model),
            ("effort", &self.choice.effort),
        ] {
            if !value.is_empty() {
                body[key] = json!(value)
            }
        }
        body
    }
    pub fn verify_answer(
        &self,
        answer: &Value,
        session: &str,
        target: &Option<Value>,
        call: &str,
    ) -> Result<String> {
        let sdp = validate_answer(answer, session, target, call)?;
        ensure!(
            answer["provider"] == "codex" && answer["agentId"] == self.choice.agent,
            "{}",
            tr!("voice.call.provider_mismatch")
        );
        if !self.choice.model.is_empty() {
            ensure!(
                answer["model"] == self.choice.model,
                "{}",
                tr!("voice.call.model_mismatch")
            )
        }
        Ok(sdp)
    }
    pub async fn live(
        &self,
        pid: Option<u32>,
        device: String,
        mut mode: watch::Receiver<Mode>,
        emit: &Emit,
        output_muted: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        let mut peer = Peer::new().await?;
        let result=async {
            let (sdp,(client,session,target))=tokio::try_join!(peer.offer(),self.attach(pid,emit))?;
            let body=self.offer(&session,sdp,&target,false);
            if matches!(*mode.borrow(),Mode::Stop|Mode::Hangup){return Ok(())}
            let answer=self.negotiate(&client,body,&mut mode,emit, |_| {}).await?;
            let call=checked_id(answer["callId"].as_str().context(tr!("voice.call.call_id_missing"))?)?;
            let media=async{
                let sdp=self.verify_answer(&answer,&session,&target,call)?;
                let mut muted=false;
                {
                    let handshake=peer.answer(sdp);
                    tokio::pin!(handshake);
                    loop{
                        tokio::select!{
                            biased;
                            update=mode.changed()=>{
                                if update.is_err(){return Ok(())}
                                match *mode.borrow_and_update(){
                                    Mode::Stop|Mode::Hangup=>return Ok(()),
                                    Mode::Mute=>muted=true,
                                    Mode::Listen=>muted=false,
                                    Mode::Interrupt|Mode::Release|Mode::Quiet=>(),
                                }
                            },
                            result=&mut handshake=>{result?;break;},
                        }
                    }
                }
                if matches!(*mode.borrow(),Mode::Stop|Mode::Hangup){return Ok(())}
                let mut capture=Capture::open(&device)?;
                let mut speaker=Some(Speaker::open(output_muted.clone())?);
                let mut mic_started=false;
                let mut live_frames=0usize;
                let sounds_enabled = crate::preferences::Preferences::load(
                    self.host.desktop.as_deref(),
                    crate::host::local_only(),
                )
                .sounds;
                let blank_frames =
                    chime_blank_frames(sounds_enabled, output_muted.load(Ordering::Acquire));
                let silence=[0f32;crate::webrtc_peer::FRAME];
                let mut playback=PlaybackGate::default();
                emit(json!({"op":"mute","muted":muted}));
                let mut last_level=Instant::now();
                let mut last_output=None;
                let mut last_frame=Instant::now();
                let mut tick=tokio::time::interval(Duration::from_millis(200));
                let mut meter=tokio::time::interval(Duration::from_millis(25));
                meter.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let (mut captions,notify)=crate::voice::LiveCaption::start(self.computer,emit);
                let events=follow(client.clone(),call.to_owned(),session.clone(),self.choice.clone(),self.computer,notify);
                tokio::pin!(events);
                loop{
                    tokio::select!{
                        biased;
                        state=mode.changed()=>{
                            if state.is_err(){break}
                            let action=*mode.borrow_and_update();
                            match action{
                                Mode::Stop|Mode::Hangup=>break,
                                Mode::Release=>(),
                                Mode::Mute|Mode::Listen=>{muted=action==Mode::Mute;captions.reset();emit(json!({"op":"mute","muted":muted}));}
                                Mode::Quiet|Mode::Interrupt=>{
                                    playback.interrupt();
                                    speaker=None;
                                    while peer.audio.try_recv().is_ok(){}
                                    emit(json!({"op":"quiet","message":if action==Mode::Quiet{tr!("voice.call.quiet_only")}else{tr!("voice.call.quiet_and_cancel")}}));
                                    if action==Mode::Interrupt{
                                        captions.reset();
                                        let c=client.clone();let id=call.to_owned();let notify=emit.clone();
                                        tokio::spawn(async move{interrupt(&c,&id,&notify).await;});
                                        if let Some(response)=playback.cancel_target(){
                                            let _=timeout(Duration::from_millis(120),peer.cancel_audio(response)).await;
                                        }
                                    }
                                }
                            }
                        }
                        result=&mut events=>return result,
                        _=meter.tick()=>{
                            if let Some(out)=&speaker{
                                let level=out.meter.take();
                                if level>0.003 && !output_muted.load(Ordering::Acquire){
                                    last_output=Some(Instant::now());
                                    emit(json!({"op":"level","output":true,"value":level}));
                                }
                            }
                        }
                        _=tick.tick()=>{
                            ensure!(!peer.disconnected(),"{}",tr!("voice.call.webrtc_disconnected"));
                            ensure!(!capture.failed.load(Ordering::Acquire) && last_frame.elapsed()<Duration::from_secs(3),"{}",tr!("voice.call.mic_stalled"));
                            ensure!(!speaker.as_ref().is_some_and(|s|s.failed.load(Ordering::Acquire)),"{}",tr!("voice.call.speaker_disconnected"));
                        }
                        pcm=capture.frames.recv()=>{
                            let pcm=pcm.context(tr!("voice.call.mic_disconnected"))?;
                            last_frame=Instant::now();
                            live_frames+=1;
                            if !muted{
                                if live_frames<=blank_frames{
                                    timeout(Duration::from_millis(400),peer.send(&silence)).await??;
                                }else{
                                    if !mic_started{emit(json!({"op":"listening","rtc":true}));mic_started=true}
                                    if last_level.elapsed()>=Duration::from_millis(32) && last_output.is_none_or(|t:Instant|t.elapsed()>Duration::from_millis(165)){
                                        emit(json!({"op":"level","value":rms(&pcm)}));last_level=Instant::now()
                                    }
                                    timeout(Duration::from_millis(400),peer.send(&pcm)).await??;
                                    captions.feed(&pcm);
                                }
                            }
                        }
                        pcm=peer.audio.recv()=>{
                            let pcm=pcm.context(tr!("voice.call.remote_audio_disconnected"))?;
                            if let Some(out)=&speaker && !output_muted.load(Ordering::Acquire){
                                let _=out.queue.try_send(pcm);
                            }
                        }
                        event=peer.data.recv()=>{
                            let Some(event)=event else {bail!("{}",tr!("voice.call.data_channel_closed"))};
                            let Ok(evt)=serde_json::from_str::<Value>(&event) else {continue};
                            if playback.admit(&evt)&&speaker.is_none(){
                                while peer.audio.try_recv().is_ok(){}
                                speaker=Some(Speaker::open(output_muted.clone())?);
                            }
                            match evt["type"].as_str(){
                                // The Codex provider's transcript pump is the sole owner
                                // of handoff. Never submit the data-channel copy again.
                                Some("conversation.item.input_audio_transcription.completed")=>(),
                                Some("error")=>emit(json!({"op":"status","message":tr!("voice.call.provider_error")})),
                                _=>()
                            }
                        }
                    }
                }
                Ok::<(),anyhow::Error>(())
            }.await;
            let hangup=finish(&client,call,emit,&mut mode).await;
            emit(json!({"op":"backend","message":if hangup.is_ok(){tr!("voice.call.ended")}else{tr!("voice.call.hangup_unconfirmed")}}));
            media
        }.await;
        peer.close().await;
        result
    }
}

pub(super) async fn finish(
    c: &Client,
    id: &str,
    emit: &Emit,
    mode: &mut watch::Receiver<Mode>,
) -> Result<()> {
    let mut stopped = *mode.borrow_and_update() == Mode::Stop;
    if stopped {
        interrupt(c, id, emit).await;
    }
    let close = c.end_call(id, false);
    tokio::pin!(close);
    loop {
        tokio::select! {
            biased;
            update=mode.changed(),if !stopped=>{
                if update.is_err(){stopped=true;}
                else if *mode.borrow_and_update()==Mode::Stop{
                    stopped=true;
                    interrupt(c,id,emit).await;
                }
            }
            response=&mut close=>return response.map(|_|()).map_err(Into::into),
        }
    }
}

pub(super) async fn interrupt(c: &Client, id: &str, emit: &Emit) {
    let message = match c.end_call(id, true).await {
        Ok(v) if v["accepted"] == true && v["interrupted"] == true => {
            tr!("voice.call.interrupt_accepted")
        }
        Ok(v) if v["accepted"] == true => tr!("voice.call.interrupt_none"),
        _ => tr!("voice.call.interrupt_unconfirmed"),
    };
    emit(json!({"op":"backend","message":message}));
}

fn parse_frame(frame: &str, after: &mut u64) -> Result<Option<Value>> {
    let field = |prefix: &str| {
        frame
            .lines()
            .find_map(|l| l.strip_prefix(prefix).map(str::trim))
    };
    let Some(seq) = field("id:") else {
        return Ok(None);
    };
    let seq = seq.parse::<u64>()?;
    if seq <= *after {
        return Ok(None);
    }
    ensure!(seq == *after + 1, "{}", tr!("voice.call.event_gap"));
    let data: Value =
        serde_json::from_str(field("data:").context(tr!("voice.call.event_data_missing"))?)?;
    let kind = field("event:").context(tr!("voice.call.event_type_missing"))?;
    *after = seq;
    Ok(Some(json!({"op":"live","event":kind,"data":data})))
}
pub fn take_matching(pending: &mut Option<String>, receipt: &Value) -> bool {
    if pending
        .as_deref()
        .is_some_and(|v| !v.is_empty() && receipt == v)
    {
        pending.take();
        return true;
    }
    false
}

fn belongs_to_call(run: &Value, session: &str, call: &str, run_id: &str, agent: &str) -> bool {
    run["session_id"] == session
        && run["agent_id"] == agent
        && run["id"] == run_id
        && run["source"] == "live"
        && run["needs_reconciliation"] == false
        && run["context"]["attrs"]["call_id"] == call
        && run["context"]["attrs"]["input_modality"] == "voice_live_call"
}
fn valid_live_run(run: &Value, session: &str, call: &str, run_id: &str, agent: &str) -> bool {
    run["status"] == "completed" && belongs_to_call(run, session, call, run_id, agent)
}

// A local stop can beat the final transcript. If CueMesh then enqueues the
// stop phrase itself as another task, it has no desktop work to plan.
fn stop_utterance(data: &Value) -> Option<String> {
    use crate::interruption::{Request, parse};
    if !matches!(
        parse(data["text"].as_str()?),
        Some(Request::Stop | Request::Pause)
    ) {
        return None;
    }
    data["utteranceId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .map(str::to_owned)
}

fn cancel_control_turn(
    client: Client,
    session: String,
    call: String,
    agent: String,
    run_id: String,
    utterance: String,
) {
    // A read timeout must not stall incoming audio or a new user request.
    tokio::spawn(async move {
        let Ok(run) = client.get::<Value>(&format!("/api/v1/runs/{run_id}")).await else {
            return;
        };
        if belongs_to_call(&run, &session, &call, &run_id, &agent)
            && run["context"]["attrs"]["speech"]["utterance_id"] == utterance
            && matches!(
                run["status"].as_str(),
                Some("pending" | "queued" | "running")
            )
            && run["options"]["permission_mode"] == "read-only"
            && client.cancel_run(&run_id).await.is_ok()
        {
            crate::timing::mark("stop_turn_cancel_requested");
        }
    });
}
/// A negotiated model is a request. CueMesh can omit unsupported options
/// when enqueuing a turn. Never apply a Codex decision from such a fallback.
fn check_live_options(run: &Value, choice: &crate::host::Choice) -> Result<()> {
    let options = &run["options"];
    ensure!(
        options["permission_mode"] == "read-only",
        "{}",
        tr!("voice.call.live_read_only_missing")
    );
    if choice.agent == "codex" {
        for (key, requested) in [("model", &choice.model), ("effort", &choice.effort)] {
            ensure!(
                requested.is_empty() || options[key] == *requested,
                "{}",
                tr!("voice.call.live_options_mismatch")
            );
        }
    }
    Ok(())
}
fn sse_reconnect_delay(failures: u32) -> Option<Duration> {
    match failures {
        1 => Some(Duration::from_millis(250)),
        2 => Some(Duration::from_millis(500)),
        3 => Some(Duration::from_millis(1000)),
        4 => Some(Duration::from_millis(1500)),
        5 => Some(Duration::from_millis(2000)),
        6 => Some(Duration::from_millis(2500)),
        _ => None,
    }
}

fn is_permanent_sse_status(detail: &str) -> bool {
    ["401", "403", "404", "410"]
        .iter()
        .any(|s| detail.contains(&format!("status {s}")))
}

async fn get_run_with_retry(client: &Client, run_id: &str) -> Result<Value> {
    let path = format!("/api/v1/runs/{run_id}");
    let mut attempt = 0u32;
    loop {
        match client.get::<Value>(&path).await {
            Ok(value) => return Ok(value),
            Err(err)
                if crate::decision::is_transient_poll_error(&err)
                    && attempt < crate::decision::MAX_TRANSIENT_POLL_RETRIES =>
            {
                attempt += 1;
                crate::timing::mark("live_run_fetch_retry");
                sleep(Duration::from_millis(250 << (attempt - 1))).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

pub(super) async fn follow(
    client: Client,
    id: String,
    session: String,
    choice: crate::host::Choice,
    computer: bool,
    emit: Emit,
) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut stop_id = None;
    let mut cursor = 0;
    let mut failures = 0u32;
    loop {
        let mut response = match client.live_events(&id, cursor).await {
            Ok(value) => value,
            Err(e) => {
                if is_permanent_sse_status(&e.to_string()) {
                    return Err(e.into());
                }
                failures += 1;
                let Some(delay) = sse_reconnect_delay(failures) else {
                    return Err(e.into());
                };
                crate::timing::mark("live_sse_reconnect");
                sleep(delay).await;
                continue;
            }
        };
        let mut bytes = Vec::new();
        while let Ok(Some(chunk)) = response.chunk().await {
            failures = 0;
            for byte in chunk {
                if byte == b'\r' {
                    continue;
                }
                bytes.push(byte);
                ensure!(
                    bytes.len() < 1_048_576,
                    "{}",
                    tr!("voice.call.event_too_large")
                );
                if bytes.ends_with(b"\n\n") {
                    if let Some(event) = parse_frame(std::str::from_utf8(&bytes)?, &mut cursor)? {
                        if event["event"] == "live.closed" {
                            return Ok(());
                        }
                        let mut event = event;
                        if event["event"] == "live.connected" {
                            ensure!(
                                event["data"]["callId"] == id
                                    && event["data"]["sessionId"] == session
                                    && event["data"]["agentId"] == choice.agent,
                                "{}",
                                tr!("voice.call.identity_changed")
                            );
                        }
                        if event["event"] == "live.transcript.done" {
                            crate::timing::mark("live_final_received");
                            if computer {
                                stop_id = stop_utterance(&event["data"]);
                            }
                        }
                        if event["event"] == "live.run.progress"
                            && event["data"]["stage"] == "started"
                            && let Some(run_id) = event["data"]["runId"]
                                .as_str()
                                .filter(|s| checked_id(s).is_ok())
                            && let Some(utterance) = stop_id.take()
                        {
                            cancel_control_turn(
                                client.clone(),
                                session.clone(),
                                id.clone(),
                                choice.agent.clone(),
                                run_id.to_owned(),
                                utterance,
                            );
                        }
                        match event["event"].as_str() {
                            Some("live.run.progress") => crate::timing::mark("live_run_progress"),
                            Some("live.reply.done") if event["data"]["failed"] == true => {
                                crate::timing::mark("live_run_failed")
                            }
                            Some("live.reply.done") if event["data"]["cancelled"] == true => {
                                crate::timing::mark("live_run_cancelled")
                            }
                            Some("live.transcript.rejected") => {
                                crate::timing::mark("live_transcript_rejected")
                            }
                            _ => (),
                        }
                        if (computer || crate::helium::selected(&choice))
                            && event["event"] == "live.reply.done"
                            && event["data"]["failed"] != true
                            && event["data"]["cancelled"] != true
                        {
                            let run_id = checked_id(
                                event["data"]["runId"]
                                    .as_str()
                                    .context(tr!("voice.call.live_receipt_missing"))?,
                            )?
                            .to_owned();
                            if !seen.insert(run_id.clone()) {
                                bytes.clear();
                                continue;
                            }
                            let run: Value = get_run_with_retry(&client, &run_id).await?;
                            ensure!(
                                valid_live_run(&run, &session, &id, &run_id, &choice.agent),
                                "{}",
                                tr!("voice.call.live_owner_invalid")
                            );
                            check_live_options(&run, &choice)?;
                            let utterance = run["context"]["attrs"]["speech"]["utterance_id"]
                                .as_str()
                                .context(tr!("voice.call.utterance_receipt_missing"))?;
                            ensure!(
                                !utterance.is_empty()
                                    && run["output"].is_string()
                                    && event["data"]["text"] == run["output"],
                                "{}",
                                tr!("voice.call.decision_mismatch")
                            );
                            event["proposal"] = run["output"].clone();
                            crate::timing::mark("live_run_verified");
                            event["utterance"] = json!(utterance);
                        }
                        emit(event)
                    }
                    bytes.clear();
                }
            }
        }
        failures += 1;
        let Some(delay) = sse_reconnect_delay(failures) else {
            bail!("{}", tr!("voice.call.events_disconnected"));
        };
        crate::timing::mark("live_sse_reconnect");
        sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn warm_in_background_preserves_native_codex_planner_profile() {
        let codex = crate::host::Choice {
            agent: "codex".into(),
            ..Default::default()
        };
        let claude = crate::host::Choice {
            agent: "claude-code".into(),
            ..Default::default()
        };
        // Standalone Codex without explicit env and unset `computer` must not
        // pre-bind the ordinary service before a Computer Use call dials.
        assert!(should_skip_warm_session(&codex, false, false, false));
        // Explicit computer=true, desktop mode, explicit env, or non-codex can warm.
        assert!(!should_skip_warm_session(&codex, true, false, false));
        assert!(!should_skip_warm_session(&codex, false, true, false));
        assert!(!should_skip_warm_session(&codex, false, false, true));
        assert!(!should_skip_warm_session(&claude, false, false, false));
    }
    #[test]
    fn chime_blanking_is_bypassed_when_sounds_or_output_are_disabled() {
        assert_eq!(chime_blank_frames(true, false), CHIME_BLANK_FRAMES);
        assert_eq!(chime_blank_frames(false, false), 0);
        assert_eq!(chime_blank_frames(true, true), 0);
        assert_eq!(chime_blank_frames(false, true), 0);
    }
    #[test]
    fn older_replies_cannot_consume_the_replacement() {
        let mut turn = Some("new".into());
        assert!(!take_matching(&mut turn, &json!("old")));
        assert!(take_matching(&mut turn, &json!("new")));
        assert!(!take_matching(&mut turn, &json!("new")));
    }
    #[test]
    fn planner_role_requires_a_real_acknowledgement() {
        assert!(crate::computer::acknowledged(r#"{"ready":true}"#));
        assert!(!crate::computer::acknowledged(
            r#"{"ready":true,"execute":true}"#
        ));
        assert!(!crate::computer::acknowledged("Done"));
        assert!(crate::computer::accepts_update(
            r#"{"goal":"用蓝色"}"#,
            None
        ));
        assert!(!crate::computer::accepts_update(
            r#"{"goal":"用蓝色","launch":true}"#,
            None
        ));
        assert!(!crate::computer::accepts_update(
            r#"{"ask":"哪个文档？"}"#,
            None
        ));
    }
    #[test]
    fn visual_calls_have_only_one_authorized_executor() {
        let mut c = Conversation {
            computer: true,
            ..Default::default()
        };
        for agent in ["codex", "claude-code"] {
            c.choose(crate::host::Choice {
                agent: agent.into(),
                ..Default::default()
            });
            let offer = c.offer("test", "sdp".into(), &None, false);
            assert_eq!(offer["permissionMode"], "read-only");
            assert_eq!(offer["agentId"], agent);
            assert_eq!(offer["provider"], "codex");
            assert!(offer.get("dccTarget").is_none());
            let ctx = offer["context"].as_str().unwrap_or_default();
            assert!(ctx.contains("Simplified Chinese (zh-CN)"));
            assert!(ctx.contains("English (en-US)"));
        }
        c.computer = false;
        let plain_offer = c.offer("test", "sdp".into(), &None, false);
        let plain_ctx = plain_offer["context"].as_str().unwrap_or_default();
        assert!(plain_ctx.contains("Simplified Chinese (zh-CN)"));
    }
    #[test]
    fn codex_voice_and_helium_model_have_distinct_owners() {
        let mut c = Conversation::default();
        c.choose(crate::helium::choice());
        let request = c.offer("session", "offer".to_owned(), &None, false);
        assert_eq!(request["provider"], "codex");
        assert_eq!(request["agentId"], crate::helium::AGENT);
        assert_eq!(request["model"], crate::helium::MODEL);
        assert_eq!(request["permissionMode"], "read-only");
        assert!(request.get("voiceModel").is_none());
        let run = json!({"session_id":"s","id":"r","source":"live","agent_id":"model","status":"completed","needs_reconciliation":false,
            "context":{"attrs":{"call_id":"c","input_modality":"voice_live_call"}}});
        assert!(valid_live_run(&run, "s", "c", "r", "model"));
        assert!(!valid_live_run(&run, "s", "old", "r", "model"));
        assert!(!valid_live_run(&run, "s", "c", "other", "model"));
        assert!(!valid_live_run(&run, "other", "c", "r", "model"));
    }
    #[test]
    fn cancel_only_a_stop_phrase_with_its_own_identity() {
        let phrase = |text| stop_utterance(&json!({"text":text,"utteranceId":"a"}));
        assert_eq!(phrase("不要了").as_deref(), Some("a"));
        assert_eq!(phrase("暂停执行").as_deref(), Some("a"));
        assert!(phrase("输入停止").is_none());
        assert!(phrase("不要了，改成五个").is_none());
        assert!(stop_utterance(&json!({"text":"停止"})).is_none());
        let r = json!({"session_id":"s","id":"r","source":"live","agent_id":"a","status":"running",
            "needs_reconciliation":false,"context":{"attrs":{"call_id":"c","input_modality":"voice_live_call"}}});
        assert!(belongs_to_call(&r, "s", "c", "r", "a"));
        assert!(!belongs_to_call(&r, "s", "c", "later", "a"));
        assert!(!belongs_to_call(&r, "s", "other", "r", "a"));
        assert!(!valid_live_run(&r, "s", "c", "r", "a"));
    }
    #[test]
    fn live_execution_cannot_accept_a_different_model_or_permission() {
        let choice = crate::host::Choice {
            agent: "codex".into(),
            model: "gpt-6.1-terra".into(),
            effort: "low".into(),
            tier: String::new(),
        };
        let actual = json!({"options": {"model":"gpt-6.1-terra","effort":"low","permission_mode":"read-only"}});
        assert!(check_live_options(&actual, &choice).is_ok());
        for (key, wrong) in [
            ("model", "another"),
            ("effort", "high"),
            ("permission_mode", "auto"),
        ] {
            let mut r = actual.clone();
            r["options"][key] = json!(wrong);
            assert!(check_live_options(&r, &choice).is_err());
            r["options"].as_object_mut().unwrap().remove(key);
            assert!(check_live_options(&r, &choice).is_err());
        }
        // The ACP runtime acknowledges its own model on session setup.
        assert!(
            check_live_options(
                &json!({"options":{"permission_mode":"read-only"}}),
                &crate::helium::choice()
            )
            .is_ok()
        );
    }
    #[test]
    fn playback_cancellation_is_scoped_to_one_active_response() {
        let mut gate = PlaybackGate::default();
        assert_eq!(gate.cancel_target(), None);
        assert!(gate.admit(&json!({"type":"response.created","response":{"id":"first"}})));
        gate.admit(&json!({"type":"response.done","response":{"id":"first"}}));
        assert_eq!(gate.cancel_target(), None);
        assert!(gate.admit(&json!({"type":"response.created","response":{"id":"second"}})));
        gate.admit(&json!({"type":"response.done","response":{"id":"first"}}));
        gate.interrupt();
        assert_eq!(gate.cancel_target(), Some("second"));
        assert_eq!(gate.cancel_target(), None);
    }
    #[test]
    fn queued_responses_cannot_restart_interrupted_audio() {
        let mut gate = PlaybackGate::default();
        let response = |id| json!({"type":"response.created","response":{"id":id}});
        assert!(gate.admit(&response("first")));
        gate.interrupt();
        assert!(!gate.admit(&response("late")));
        gate.admit(&json!({"type":"input_audio_buffer.speech_started"}));
        assert!(!gate.admit(&response("first")));
        assert!(gate.admit(&response("new")));
    }
    // Explicit, local acceptance only. Feed a harmless synthetic utterance into
    // the actual provider. No microphone, speaker or desktop is accessed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires an explicitly configured realtime provider and a synthetic speech fixture"]
    async fn configured_service_media() {
        let path = std::env::var("DCC_BUDDY_RTC_TEST_WAV").unwrap();
        assert!(std::env::var_os("CUEMESH_TOKEN").is_some());
        let mut conversation = Conversation::default();
        conversation.choose(crate::host::Choice::initial());
        let emit: Emit = Arc::new(|_| {});
        let (client, session, _) = conversation.attach(None, &emit).await.unwrap();
        let mut peer = Peer::new().await.unwrap();
        let offer = peer.offer().await.unwrap();
        let started = Instant::now();
        eprintln!(
            "local candidates {}, audio {}, data {}",
            offer
                .lines()
                .filter(|l| l.starts_with("a=candidate:"))
                .count(),
            offer.contains("m=audio"),
            offer.contains("m=application")
        );
        let answer=client.negotiate(json!({"sessionId":session,"provider":"codex","agentId":"codex","sdp":offer,"permissionMode":"read-only","source":"dcc-buddy"})).await.unwrap();
        let id = answer["callId"].as_str().unwrap();
        let result = async {
            let sdp = validate_answer(&answer, &session, &None, id)?;
            ensure!(answer["provider"]=="codex" && answer["agentId"]=="codex","not native Codex");
            eprintln!("confirmed provider=codex agent=codex session matches, ice-lite={}, TCP passive={}, data={}, opus={}",sdp.contains("a=ice-lite"),sdp.matches("tcptype passive").count(),sdp.contains("m=application"),sdp.to_ascii_lowercase().contains("opus/48000"));
            eprintln!(
                "received answer after {:?}, UDP candidates {}, TCP candidates {}",
                started.elapsed(),
                sdp.lines()
                    .filter(|l| l.starts_with("a=candidate:") && l.to_lowercase().contains(" udp "))
                    .count(),
                sdp.lines()
                    .filter(|l| l.starts_with("a=candidate:") && l.to_lowercase().contains(" tcp "))
                    .count()
            );
            peer.answer(sdp).await?;
            eprintln!("peer connected after {:?}", started.elapsed());
            let wav = sherpa_onnx::Wave::read(&path).context("test WAV unavailable")?;
            ensure!(
                wav.sample_rate() == 48000 && wav.samples().len() < 48000 * 10,
                "expected short 48 kHz mono WAV"
            );
            let mut frames = vec![0.; 24000];
            frames.extend_from_slice(wav.samples());
            let end = frames.len();
            frames.resize(end + 48000 * 20, 0.);
            let mut timer = tokio::time::interval(Duration::from_millis(20));
            let mut first = None;
            for (i, frame) in frames.as_chunks::<960>().0.iter().enumerate() {
                timer.tick().await;
                peer.send(frame).await?;
                while let Ok(pcm) = peer.audio.try_recv() {
                    if i * 960 > end && rms(&pcm) > 0.006 {
                        first.get_or_insert((i * 960 - end) / 48);
                    }
                }
                while let Ok(event) = peer.data.try_recv() {
                    let Ok(data) = serde_json::from_str::<Value>(&event) else {
                        continue;
                    };
                    if data["type"] == "conversation.item.input_audio_transcription.completed" {
                        eprintln!("final user transcription received");
                    }
                }
                if first.is_some() {
                    break;
                }
            }
            ensure!(first.is_some(), "no audible response after speech");
            eprintln!("utterance end to first decoded response {:?} ms", first);
            Ok::<(), anyhow::Error>(())
        }
        .await;
        let interrupt = client.end_call(id, true).await;
        let closed = client.end_call(id, false).await;
        peer.close().await;
        eprintln!(
            "interrupt acknowledged {}, hangup acknowledged {}",
            interrupt.is_ok(),
            closed.is_ok()
        );
        result.unwrap();
        assert!(interrupt.is_ok() && closed.is_ok());
    }
    #[test]
    fn wrong_target_never_downgrades() {
        let one = json!({"instances":[{"id":"desk","app":"blender","host_pid":72,"instance_type":"gui"}]});
        let target = one_instance(&one, 72).unwrap();
        assert!(one_instance(&one, 73).is_err());
        let resp = json!({"sessionId":"abc","sdp":"v=0\r\nm=audio","eventsUrl":"/api/v1/live/sessions/id/events"});
        assert!(validate_answer(&resp, "abc", &Some(target), "id").is_err());
        assert!(validate_answer(&resp, "xyz", &None, "id").is_err());
        assert!(validate_answer(&resp, "abc", &None, "id").is_ok());
    }
    #[test]
    fn unique_gui_dcc_resolution_rejects_ambiguous_pid_and_ignores_other_instances() {
        let mut data = json!({"instances":[
            {"id":"chosen","app":"blender","host_pid":72,"instance_type":"gui"},
            {"id":"other-window","app":"blender","host_pid":73,"instance_type":"gui"},
            {"id":"headless","app":"blender","host_pid":72,"instance_type":"headless"}
        ]});
        assert_eq!(
            one_instance(&data, 72).unwrap(),
            json!({"app":"blender","instanceId":"chosen","pid":72})
        );
        data["instances"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"duplicate","app":"blender","host_pid":72,"instance_type":"gui"}));
        assert!(one_instance(&data, 72).is_err());
    }

    #[test]
    fn discard_duplicate_and_reject_gap() {
        let mut n = 0;
        let frame = "id: 1\nevent: live.connected\ndata: {}";
        assert!(parse_frame(frame, &mut n).unwrap().is_some());
        assert!(parse_frame(frame, &mut n).unwrap().is_none());
        assert!(parse_frame("id: 3\nevent: live.reply.done\ndata: {}", &mut n).is_err());
    }
    #[test]
    fn weak_network_sse_backoff_covers_transient_blips_and_rejects_terminal_statuses() {
        let delays: Vec<u128> = (1..=6)
            .map(|n| sse_reconnect_delay(n).unwrap().as_millis())
            .collect();
        assert_eq!(delays, vec![250, 500, 1000, 1500, 2000, 2500]);
        assert!(sse_reconnect_delay(0).is_none());
        assert!(sse_reconnect_delay(7).is_none());
        assert!(is_permanent_sse_status("HTTP status 401 Unauthorized"));
        assert!(is_permanent_sse_status("HTTP status 404 Not Found"));
        assert!(is_permanent_sse_status("HTTP status 410 Gone"));
        assert!(!is_permanent_sse_status("HTTP status 502 Bad Gateway"));
        assert!(!is_permanent_sse_status("connection reset by peer"));
    }
}
