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
    fresh: bool,
}
struct BoundSession {
    id: String,
    account: String,
    client: Client,
}

pub(crate) fn one_instance(data: &Value, pid: u32) -> Result<Value> {
    let targets: Vec<_> = data["instances"]
        .as_array()
        .context("缺少 DCC 注册信息")?
        .iter()
        .filter(|i| i["host_pid"] == pid && i["instance_type"] == "gui")
        .collect();
    ensure!(
        pid > 0 && targets.len() == 1,
        "未找到唯一注册的 DCC 实例，请检查 DCC MCP 连接"
    );
    let target = targets[0];
    let app = checked_id(target["app"].as_str().context("缺少应用名称")?)?;
    let id = checked_id(target["id"].as_str().context("缺少实例编号")?)?;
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
        "CueMesh 返回了错误的会话或 DCC 实例"
    );
    ensure!(
        answer["eventsUrl"] == format!("/api/v1/live/sessions/{call}/events"),
        "无效的通话事件路径"
    );
    let sdp = answer["sdp"].as_str().context("未收到 WebRTC 应答")?;
    ensure!(
        sdp.starts_with("v=0") && sdp.contains("m=audio"),
        "无效的 WebRTC 应答"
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
        let clone = self.clone();
        tokio::spawn(async move {
            let silent: Emit = Arc::new(|_| {});
            let _ = clone.attach(None, &silent).await;
            let _ = clone.attach_router(&silent).await;
        });
    }

    /// Forget a fenced router session so the next classification opens a new one.
    pub async fn drop_router_session(&self) {
        *self.router_session.lock().await = None;
    }

    /// Dedicated lightweight session for full-duplex semantic turn routing so
    /// mid-execution speech classification never blocks behind an active VLM turn.
    pub async fn attach_router(&self, emit: &Emit) -> Result<(Client, String)> {
        if crate::helium::selected(&self.choice) {
            let (client, id, _) = self.attach(None, emit).await?;
            return Ok((client, id));
        }
        let mut slot = self.router_session.lock().await;
        let client = match slot.as_ref() {
            Some(active) => active.client.clone(),
            None => self.host.connect().await?,
        };
        let identity = client.handshake().await?;
        let account = format!(
            "{}:{}",
            identity.account.account_id, identity.account.subject_id
        );
        if let Some(active) = slot.as_ref() {
            ensure!(active.account == account, "账号已改变，请重启应用");
            return Ok((client, active.id.clone()));
        }
        let agent = self.choice.agent.clone();
        crate::host::wait_for_agent(&client, &agent, emit).await?;
        let session = client.open_session(None, &agent).await?;
        ensure!(
            session.agent_id.is_empty() || session.agent_id == agent,
            "调度会话属于其他运行器"
        );
        checked_id(&session.id)?;
        *slot = Some(BoundSession {
            id: session.id.clone(),
            account,
            client: client.clone(),
        });
        Ok((client, session.id))
    }
    pub async fn attach(
        &self,
        pid: Option<u32>,
        emit: &Emit,
    ) -> Result<(Client, String, Option<Value>)> {
        let mut slot = self.session.lock().await;
        let client = match slot.as_ref() {
            Some(active) => active.client.clone(),
            None => {
                self.host
                    .start_conversation(&self.choice, self.computer && pid.is_none())
                    .await?
            }
        };
        let identity = client.handshake().await?;
        if crate::helium::selected(&self.choice) {
            crate::helium::register(&client).await?;
        }
        let account = format!(
            "{}:{}",
            identity.account.account_id, identity.account.subject_id
        );
        let id = if let Some(active) = slot.as_ref() {
            ensure!(active.account == account, "账号已改变，请重启应用");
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
                "会话属于其他运行器，操作已停止"
            );
            checked_id(&session.id)?;
            ensure!(
                requested.is_none_or(|s| s == session.id),
                "返回的会话不匹配"
            );
            *slot = Some(BoundSession {
                id: session.id.clone(),
                account,
                client: client.clone(),
            });
            session.id
        };
        if crate::helium::selected(&self.choice) {
            crate::helium::configure(&client, &id, &self.choice).await?;
            emit(
                json!({"op":"status","message":format!("Antigravity 已确认 Gemini Helium · {}",self.choice.effort)}),
            );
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
                "DCC 实例已更换，已阻止提交"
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
                .context("未获得任务回执，请在原会话确认")?,
        )?;
        ensure!(run["session_id"] == session, "新任务的会话不匹配");
        emit(json!({"op":"status","message":format!("CueMesh · {id}")}));
        let began = Instant::now();
        let mut consecutive_errors = 0u32;
        loop {
            let wait = crate::decision::poll_delay(began.elapsed(), consecutive_errors);
            tokio::select! {
                biased;
                _=mode.changed()=>{
                    let reply=client.cancel_run(id).await?;
                    emit(json!({"op":"backend","message":format!("已请求取消 {id} · {}",reply["status"].as_str().unwrap_or("等待确认"))}));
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
                    ensure!(state["id"]==id && state["session_id"]==session,"任务身份不一致，已停止接收");
                    match state["status"].as_str(){
                        Some("completed")=>{
                            emit(json!({"op":"assistant","message":state["output"].as_str().unwrap_or("任务已结束，未返回正文")}));
                            return Ok(())
                        }
                        Some("running"|"queued"|"pending")=>(),
                        _=>bail!("请在原会话查看任务 {id} · {}",state["status"]),
                    }
                    ensure!(began.elapsed()<Duration::from_secs(900),"等待结束，请在原会话核对仍在运行的任务 {id}");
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
                emit(json!({"op":"status","message":"正在连接当前会话的电脑操作助手…"}));
                let answer =
                    crate::decision::ask(self, crate::computer::CALL_SETUP, None, mode, emit)
                        .await?;
                ensure!(
                    crate::computer::acknowledged(&answer),
                    "智能体未确认只负责规划，未接入通话或执行"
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
            "视觉通话仅允许一个执行入口"
        );
        let session = body["sessionId"]
            .as_str()
            .context("缺少通话会话")?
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
                emit(json!({"op":"backend","message":"未能确认取消拨号，请核对原会话"}));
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
            "实时语音服务或运行器不匹配，未接入麦克风"
        );
        if !self.choice.model.is_empty() {
            ensure!(
                answer["model"] == self.choice.model,
                "通话与所选决策模型不匹配"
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
            let call=checked_id(answer["callId"].as_str().context("缺少通话编号")?)?;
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
                const CHIME_BLANK_FRAMES:usize=24;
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
                                    emit(json!({"op":"quiet","message":if action==Mode::Quiet{"已停止播放，任务保持原状态"}else{"已停止播放，正在请求取消任务"}}));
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
                            ensure!(!peer.disconnected(),"WebRTC 已断开");
                            ensure!(!capture.failed.load(Ordering::Acquire) && last_frame.elapsed()<Duration::from_secs(3),"麦克风没有继续提供音频");
                            ensure!(!speaker.as_ref().is_some_and(|s|s.failed.load(Ordering::Acquire)),"扬声器已断开");
                        }
                        pcm=capture.frames.recv()=>{
                            let pcm=pcm.context("麦克风已断开")?;
                            last_frame=Instant::now();
                            live_frames+=1;
                            if !mic_started{emit(json!({"op":"listening","rtc":true}));mic_started=true}
                            if !muted{
                                if live_frames<=CHIME_BLANK_FRAMES{
                                    timeout(Duration::from_millis(400),peer.send(&silence)).await??;
                                }else{
                                    if last_level.elapsed()>=Duration::from_millis(32) && last_output.is_none_or(|t:Instant|t.elapsed()>Duration::from_millis(165)){
                                        emit(json!({"op":"level","value":rms(&pcm)}));last_level=Instant::now()
                                    }
                                    timeout(Duration::from_millis(400),peer.send(&pcm)).await??;
                                    captions.feed(&pcm);
                                }
                            }
                        }
                        pcm=peer.audio.recv()=>{
                            let pcm=pcm.context("远端音频已断开")?;
                            if let Some(out)=&speaker && !output_muted.load(Ordering::Acquire){
                                let _=out.queue.try_send(pcm);
                            }
                        }
                        event=peer.data.recv()=>{
                            let Some(event)=event else {bail!("RTC 数据通道已关闭")};
                            let Ok(evt)=serde_json::from_str::<Value>(&event) else {continue};
                            if playback.admit(&evt)&&speaker.is_none(){
                                while peer.audio.try_recv().is_ok(){}
                                speaker=Some(Speaker::open(output_muted.clone())?);
                            }
                            match evt["type"].as_str(){
                                // The Codex provider's transcript pump is the sole owner
                                // of handoff. Never submit the data-channel copy again.
                                Some("conversation.item.input_audio_transcription.completed")=>(),
                                Some("error")=>emit(json!({"op":"status","message":"语音服务报告异常，请检查会话"})),
                                _=>()
                            }
                        }
                    }
                }
                Ok::<(),anyhow::Error>(())
            }.await;
            let hangup=finish(&client,call,emit,&mut mode).await;
            emit(json!({"op":"backend","message":if hangup.is_ok(){"通话已结束，会话保留"}else{"未收到挂断回执，请在原会话核对"}}));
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
        Ok(v) if v["accepted"] == true && v["interrupted"] == true => "已收到 CueMesh 的停止回执",
        Ok(v) if v["accepted"] == true => "CueMesh 当前没有可打断任务",
        _ => "未收到取消回执，请在原会话核对",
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
    ensure!(seq == *after + 1, "通话事件缺失，已暂停，请核对会话");
    let data: Value = serde_json::from_str(field("data:").context("缺少事件内容")?)?;
    let kind = field("event:").context("缺少事件类型")?;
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
        "未确认本轮智能体只读权限，未执行"
    );
    if choice.agent == "codex" {
        for (key, requested) in [("model", &choice.model), ("effort", &choice.effort)] {
            ensure!(
                requested.is_empty() || options[key] == *requested,
                "本轮决策与所选模型或推理力度不一致，未执行"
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
                ensure!(bytes.len() < 1_048_576, "事件超出长度限制");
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
                                "通话身份已改变"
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
                                    .context("缺少实时任务回执")?,
                            )?
                            .to_owned();
                            if !seen.insert(run_id.clone()) {
                                bytes.clear();
                                continue;
                            }
                            let run: Value = get_run_with_retry(&client, &run_id).await?;
                            ensure!(
                                valid_live_run(&run, &session, &id, &run_id, &choice.agent),
                                "实时任务归属异常，未执行"
                            );
                            check_live_options(&run, &choice)?;
                            let utterance = run["context"]["attrs"]["speech"]["utterance_id"]
                                .as_str()
                                .context("缺少语音回执")?;
                            ensure!(
                                !utterance.is_empty()
                                    && run["output"].is_string()
                                    && event["data"]["text"] == run["output"],
                                "实时决定与任务回执不一致"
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
            bail!("通话事件已断开");
        };
        crate::timing::mark("live_sse_reconnect");
        sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(crate::computer::accepts_update(r#"{"goal":"用蓝色"}"#));
        assert!(!crate::computer::accepts_update(
            r#"{"goal":"用蓝色","launch":true}"#
        ));
        assert!(!crate::computer::accepts_update(r#"{"ask":"哪个文档？"}"#));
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
