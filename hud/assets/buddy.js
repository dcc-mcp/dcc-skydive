'use strict'
const $=id=>document.getElementById(id)
const icons={
 bell:'<path d="M5 10a7 7 0 0 1 14 0c0 5 2 5 2 7H3c0-2 2-2 2-7ZM10 20a2.2 2.2 0 0 0 4 0"/>',
 wave:'<path d="M3 10v4m4-8v12m5-15v18m5-14v10m4-7v4" stroke-width="2.2"/>',
 back:'<path d="M20 12H4m7-7-7 7 7 7"/>',
 edit:'<path d="M12 5H6a3 3 0 0 0-3 3v10a3 3 0 0 0 3 3h10a3 3 0 0 0 3-3v-5M15.5 4.5l4 4M9 11l8.4-8.4a1.9 1.9 0 0 1 2.7 0l1.3 1.3a1.9 1.9 0 0 1 0 2.7L13 15l-5 1z"/>',
 down:'<path d="m5 9 7 7 7-7"/>',
 volume:'<path d="M3 9h4l5-5v16l-5-5H3zM16 8a6 6 0 0 1 0 8M19 5a10 10 0 0 1 0 14"/>',
 silent:'<path d="M3 9h4l5-5v16l-5-5H3zM16 9l6 6m0-6-6 6"/>',
 mic:'<rect x="9" y="3" width="6" height="12" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>',
 mute:'<path d="M3 3l18 18M9 5a3 3 0 0 1 6 1v5M5 11a7 7 0 0 0 11 6M12 18v3"/>',
 stop:'<rect x="4" y="4" width="16" height="16" rx="3"/>',
 up:'<path d="m6 15 6-6 6 6"/>',close:'<path d="m6 6 12 12M18 6 6 18"/>',
 tune:'<path d="M4 7h4m4 0h8M4 17h9m4 0h3"/><circle cx="10" cy="7" r="2"/><circle cx="15" cy="17" r="2"/>',
 send:'<path d="M12 19V5M5 12l7-7 7 7"/>',refresh:'<path d="M20 10a8 8 0 1 0-2 8M20 4v6h-6"/>',
 call:'<path d="M6 3h3l2 6-3 2q1 3 5 5l2-3 6 2v3q0 3-3 3A17 17 0 0 1 3 6q0-3 3-3Z"/>',
 hangup:'<path d="M3 16Q1 14 3 12q9-8 18 0 2 2 0 4l-4 1-1-4q-4-2-8 0l-1 4z"/>',
 break:'<path d="M5 10v4M10 5v14M15 8v8M20 10v4"/>'
}
function icon(button,name){
 const svg=document.createElementNS('http://www.w3.org/2000/svg','svg')
 svg.setAttribute('viewBox','0 0 24 24');svg.setAttribute('aria-hidden','true')
 svg.innerHTML=icons[name];button.querySelector('svg')?.remove();button.prepend(svg)
}
document.querySelectorAll('[data-icon]').forEach(b=>{if(!b.textContent.trim())b.ariaLabel=b.title;icon(b,b.dataset.icon)})
const dispatch=(op,fields={})=>{
 const payload={op,...fields}
 window.__BUDDY_TELEMETRY__?.record('out',payload)
 window.ipc.postMessage(JSON.stringify(payload))
}

let page='', kind='', ready=false, localDecoder=false, listening=false, muted=false, silent=false, exchange=''
let busy=false, pending=false, online=false, localOnly=false, speaking=false, localSpeaking=false
let activeMood='', activeStep='', moodTimer=null, lastUserText='', canUndo=false
let partialPreview='', partialTimer=null, quickOpen=false, quickAgent='', quickCatalogs={}
let draft=null, localHint=false, reviewId=0
const heliumAgent='dcc-buddy-helium'
const speechName={local:'本机',codex:'Codex',helium:'原声'}
let prefs={speech:'local',media:'desktop',direct:true,computer:false,share_text:false,sounds:true}, route='local', installed=false, armed=false, canArm=false
let computer=false
function computerChoice(enabled){
 computer=enabled
 $('computer').setAttribute('aria-pressed',String(computer))
 $('computer').textContent=computer?'电脑操作 · 开':'电脑操作'
 $('computerHint').textContent=computer?'语音开启时本机预读已限定窗口。收到指令后按需发送画面，自动操作键鼠。':'允许将指令和目标窗口画面发给所选模型，自动操作键鼠。'
 $('shareRow').hidden=route!=='local'||computer
 describeRoute()
}
const sound=name=>{if(prefs.sounds)window.playBuddySound(name)}
const startRing=()=>{if(prefs.sounds&&!silent&&window.startBuddyRing)window.startBuddyRing()}
const stopRing=()=>{if(window.stopBuddyRing)window.stopBuddyRing()}
const stopLocalSpeech=()=>{if(window.stopBuddySpeech)window.stopBuddySpeech()}
const cancelPendingAck=()=>{if(window.cancelBuddyAck)window.cancelBuddyAck()}
function say(text,opts={}){
 if(!text||silent||!prefs.sounds||kind==='rtc'||kind==='file'||kind==='sample')return
 if(window.speakBuddy)window.speakBuddy(text,opts)
}
function sayDelayedAck(text,delayMs=240,opts={}){
 if(!text||silent||!prefs.sounds||kind==='rtc'||kind==='file'||kind==='sample')return
 if(window.scheduleBuddyAck)window.scheduleBuddyAck(text,delayMs,opts)
 else say(text,opts)
}
function setMood(mood,text='',clearAfterMs=0){
 clearTimeout(moodTimer)
 activeMood=mood
 activeStep=text
 if(clearAfterMs>0){
   moodTimer=setTimeout(()=>{activeMood='';activeStep='';refresh()},clearAfterMs)
 }
}
window.onBuddySpeechState=s=>{
 localSpeaking=!!s
 dispatch('tts_state',{speaking:localSpeaking})
 if(!localSpeaking&&kind!=='rtc')resetOrb()
 refresh()
}
window.onBuddySpeechLevel=v=>{
 if(kind!=='rtc')audioLevel({value:v,output:true})
}
function chooseRoute(next,selected=false){
 const previous=route
 route=next
 if(selected&&previous!==next){
   if(next==='codex')computerChoice(true)
 }
 for(const b of $('sources').children)b.setAttribute('aria-pressed',String(b.dataset.route===route))
 $('shareRow').hidden=route!=='local'||computer
 $('callEngine').hidden=route!=='codex'
 $('inputHelium').disabled=!installed
 $('runtime').disabled=route==='helium'
 $('fastChoices').hidden=route==='helium'
 if(next==='helium'&&requested!==heliumAgent)requestCatalog(heliumAgent)
 describeRoute()
}
function describeRoute(){
 if(!catalog)return
 const hel=requested===heliumAgent
 const runtime=catalog.runtimes.find(item=>item.id===requested)
 const invalid=runtime?.status!=='ready'||(route==='helium'&&!hel)
 $('done').disabled=invalid
 const description=route==='helium'?'把每句原声发给 Helium。停止词在本机识别。':route==='codex'?(requested==='codex'?'语音发给 Codex 实时通话，定稿交给所选 Codex 模型。':'注意：Codex 通话仍走 Codex 语音通道（消耗 Codex 配额），仅定稿交给下方运行器；切到「本机」可完全不走 Codex。'):computer?'本机离线语音（不走 Codex），仅发送定稿文字与目标窗口画面。':$('shareText').checked?'本机离线语音，复杂请求自动发送文字。':'本机离线语音，发送文字前先询问。'
 $('catalogStatus').textContent=runtime?.status==='checking'&&catalogRetries<6?'正在检测运行器…':invalid?'运行器未就绪，请刷新或切换。':description+(hel?' 首次使用会在 CueMesh 添加专用运行器。':'')
}
function applySettings(patch){
 dispatch('configure',{prefs:{...prefs,choice,...patch}})
}
function showArmed(){
 $('arm').hidden=!canArm||!prefs.direct
 $('arm').textContent=armed?'下一条已授权':busy&&prefs.computer?'授权补充录音':'授权下一条'
 $('arm').setAttribute('aria-pressed',String(armed))
 $('arm').disabled=(busy&&!prefs.computer)||pending||!!kind
}
document.addEventListener('click',e=>{
 const button=e.target.closest('button')
 if(!button||button.disabled||['mic','speaker','voice','hangup','stop','call','sounds','editor'].includes(button.id))return
 sound(button.id==='cancel'||button.id==='dismiss'?'mic-off':'pin-drop')
},true)
let target='', rawBinding='', limit=null, choice={}, catalog, requested='', hotkeys={}, messagePart=null, transientBubble=null
let responsePending=false, noticeTimer, approvalTimer, outputTimer, transcript, following=true
let previousShape='', scheduled=false
const logs=[], notices=[]
const pages={chat:'DCC Buddy',settings:'设置',modelsPanel:'运行器和模型',keysPanel:'快捷键'}
const labels={chat:'打开对话',new_chat:'新建对话',voice:'语音启停',push_to_talk:'按住说话',microphone:'麦克风静音',speaker:'扬声器',messages:'消息',hangup:'挂断',stop:'立即停止',interrupt:'打断回复',approve:'确认操作',cancel:'取消操作',settings:'设置'}
const submit=text=>dispatch('submit',{text})
function label(id,name){$(id).ariaLabel=$(id).title=name}
function shape(){
 if(scheduled)return
 scheduled=true
 requestAnimationFrame(()=>{
   scheduled=false
   const rects=Array.from($('launcher').children).filter(el=>!el.hidden&&el.offsetWidth).map(el=>{
     const inset=el.id==='pet'||el.id==='tools'?4:8
     return [el.offsetLeft-inset,el.offsetTop-inset,el.offsetWidth+2*inset,el.offsetHeight+2*inset,el.id==='pet'?30:16]
   })
   const next=JSON.stringify(rects)
   if(next!==previousShape){previousShape=next;dispatch('shape',{rects})}
 })
}
const sizes=new ResizeObserver(shape)
for(const el of $('launcher').children)sizes.observe(el)
window.addEventListener('resize',()=>{previousShape='';shape()})

function clearPartialPreview(){
 clearTimeout(partialTimer)
 partialTimer=null
 partialPreview=''
}
function closeQuickOverlay(){
 quickOpen=false
 $('quickModels').hidden=true
 $('picker').setAttribute('aria-expanded','false')
 $('petMenu').hidden=true
}
function toggleQuickModels(force){
 const next=typeof force==='boolean'?force:!quickOpen
 quickOpen=next
 $('petMenu').hidden=true
 $('quickModels').hidden=!next
 $('picker').setAttribute('aria-expanded',String(next))
 if(next){
   quickAgent=choice.agent||'codex'
   renderQuickModels()
   if(!localOnly)dispatch('catalog',{agent:quickAgent})
 }
 shape()
}
function renderQuickModels(){
 if(!quickOpen)return
 const cat=quickCatalogs[quickAgent]||catalog
 const runtimesHost=$('quickRuntimes')
 const listHost=$('quickModelList')
 runtimesHost.replaceChildren()
 listHost.replaceChildren()
 const rawRuntimes=cat?.runtimes?.length?cat.runtimes:[
   {id:'codex',name:'Codex',status:'ready'},
   {id:'claude-code',name:'Claude Code',status:'ready'},
   ...(installed?[{id:heliumAgent,name:'Gemini Helium',status:'ready'}]:[])
 ]
 const shortName=item=>{
   if(item.id==='codex')return 'Codex'
   if(item.id==='claude-code')return 'Claude'
   if(item.id===heliumAgent)return 'Helium'
   const base=(item.name||item.id).replace(/^Antigravity\s*·\s*/,'')
   return item.local?base+' · 本地':base
 }
 for(const item of rawRuntimes){
   if(item.status==='unavailable'&&item.id!==quickAgent)continue
   const btn=document.createElement('button')
   btn.textContent=shortName(item)
   btn.setAttribute('aria-pressed',String(item.id===quickAgent))
   btn.disabled=item.status==='unavailable'
   btn.onclick=()=>{
     quickAgent=item.id
     renderQuickModels()
     if(!quickCatalogs[item.id]&&!localOnly)dispatch('catalog',{agent:item.id})
   }
   runtimesHost.append(btn)
 }
 const activeCat=quickCatalogs[quickAgent]
 if(!activeCat){
   const wait=document.createElement('small')
   wait.textContent='正在读取可用模型…'
   listHost.append(wait)
 }else{
   const items=(activeCat.models||[]).slice(0,18)
   for(const m of items){
     const val=typeof m==='string'?m:(m.value??'')
     const lbl=typeof m==='string'?m:(m.label||val||'默认模型')
     const btn=document.createElement('button')
     const left=document.createElement('span')
     left.textContent=lbl
     btn.append(left)
     const isCurrent=choice.agent===quickAgent&&(choice.model||'')===val
     if(isCurrent||/\[视觉\]|本地/i.test(lbl)){
       const tag=document.createElement('span')
       tag.className='tag'
       tag.textContent=isCurrent?'当前':'视觉'
       btn.append(tag)
     }
     btn.setAttribute('aria-pressed',String(isCurrent))
     btn.onclick=()=>{
       closeQuickOverlay()
       dispatch('quick_model',{agent:quickAgent,model:val})
     }
     listHost.append(btn)
   }
 }
 const caps=cat?.capabilities
 const localCount=Array.isArray(caps?.local_services)?caps.local_services.length:0
 $('quickCapability').textContent=localCount>0?`已发现 ${localCount} 个本机多模态服务`:(cat?.runtimes?.some(r=>r.local)?'已接入本机模型服务':'秒级热切 · 保持当前对话上下文')
}
function panel(next=''){
 clearTimeout(catalogTimer)
 closeQuickOverlay()
 page=next
 $('sheet').hidden=!pages[next]
 $('done').hidden=next!=='modelsPanel'
 $('settingsFooter').hidden=next!=='settings'
 $('messages').hidden=next!=='messages'
 $('bell').setAttribute('aria-expanded',String(next==='messages'))
 for(const key of Object.keys(pages))$(key).hidden=key!==next
 $('pageTitle').textContent=pages[next]||''
 $('back').hidden=next==='chat'
 $('gear').hidden=next!=='chat'
 if(next==='chat'||next==='messages')$('unread').hidden=true
 if(next==='messages')renderMessages()
 if(next==='chat') {
   following=true
   requestAnimationFrame(()=>{$('timeline').scrollTop=$('timeline').scrollHeight;$('entry').focus()})
 }
 if(next==='modelsPanel'){
   requested=choice.agent
   $('media').value=prefs.media
   $('shareText').checked=prefs.share_text
   computerChoice(prefs.computer||prefs.call_control)
   chooseRoute(prefs.speech)
   requestCatalog(choice.agent)
 }
 if(next==='keysPanel')renderKeys(hotkeys)
 if(next==='settings')$('audioHint').textContent=localOnly?'此实例仅限本机。可识别本地指令，未启用智能规划和实时通话。':!ready?'麦克风不可用，仍可输入文字。':prefs.speech==='helium'?'每句原声会发送给 Helium。停止词在本机识别。':prefs.speech==='codex'?'Codex 接听语音，定稿通过 CueMesh 转交所选智能体。':'本机识别不上传声音，复杂任务可选择发送定稿文字。'
 refresh()
}
function renderMessages(){
 const host=$('history')
 host.replaceChildren()
 const entries=notices.length?notices.slice(-10).reverse():[{text:'还没有新消息',style:'note'}]
 for(const n of entries){
   const row=document.createElement('button')
   row.textContent=n.text;row.className='message '+n.style
   row.onclick=()=>panel('chat')
   host.append(row)
 }
 host.scrollTop=0
}
$('timeline').addEventListener('scroll',()=>{
 const t=$('timeline')
 following=t.scrollHeight-t.scrollTop-t.clientHeight<28
})
function clearTransientLog(){
 transientBubble?.remove()
 transientBubble=null
}
function transientLog(text){
 if(!text)return
 $('intro').hidden=true
 if(!transientBubble||!transientBubble.isConnected){
   transientBubble=document.createElement('div')
   transientBubble.className='bubble note transient'
   $('timeline').append(transientBubble)
 }
 transientBubble.textContent=text
 transientBubble.dataset.rawText=text
 if(following)$('timeline').scrollTop=$('timeline').scrollHeight
}
function formatRouteText(){
 if(!rawBinding){$('route').textContent='';$('route').title='';$('route').dataset.rawBinding='';return}
 $('route').title=rawBinding
 $('route').dataset.rawBinding=rawBinding
 if(page==='settings'){
   $('route').textContent=rawBinding
 }else{
   const appLabel=target?target.split(' · ')[0]:(rawBinding.includes('CueMesh')?rawBinding:'已绑定目标窗口')
   $('route').textContent=rawBinding.startsWith('provider=')?'当前目标 · '+appLabel:rawBinding
 }
}
function log(text,style='',notify=true){
 if(!text)return
 $('intro').hidden=true
 clearTransientLog()
 const permanent=logs.at(-1)
 if(permanent&&permanent.isConnected&&permanent.dataset.rawText===text&&permanent.dataset.rawStyle===style){
   const nextCount=(Number(permanent.dataset.repeatCount||'1')||1)+1
   permanent.dataset.repeatCount=String(nextCount)
   permanent.textContent=text
   const badge=document.createElement('span')
   badge.className='repeatBadge'
   badge.textContent='×'+nextCount
   permanent.append(badge)
   if(following)$('timeline').scrollTop=$('timeline').scrollHeight
   return permanent
 }
 const el=document.createElement('div')
 el.className='bubble '+style;el.textContent=text
 el.dataset.rawText=text;el.dataset.rawStyle=style;el.dataset.repeatCount='1'
 $('timeline').append(el);logs.push(el)
 if(logs.length>180)logs.shift().remove()
 if(following)$('timeline').scrollTop=$('timeline').scrollHeight
 if(notify){
    notices.push({text,style})
    if(notices.length>30)notices.shift()
    if(page==='messages')renderMessages()
    else if(page!=='chat')$('unread').hidden=false
 }
 return el
}
function notice(text='',style='',ms=4200){
 clearTimeout(noticeTimer)
 if(text&&page==='chat'&&$('clear').hidden&&!canUndo){
   transientLog(text)
   $('notice').hidden=true
   shape()
   return
 }
 $('notice').hidden=!text
 $('summary').textContent=text;$('summary').className='grow '+style
 if(text&&ms>0)noticeTimer=setTimeout(()=>{if($('clear').hidden)notice()},ms)
 shape()
}
function approval(text='',id=0){
 reviewId=id
 clearInterval(approvalTimer)
 pending=!!text;$('approval').hidden=!pending
 const resuming=typeof id==='string'
 $('confirm').textContent=resuming?'复核后继续':'确认'
 if(pending){
   $('pending').textContent=text.split(' · 请在')[0]
   $('destination').textContent=target
   $('destination').title=target
   const until=performance.now()+(resuming?60000:20000)
   const tick=()=>{
     const n=Math.ceil((until-performance.now())/1000)
     $('countdown').textContent=n+' 秒内确认'
     if(n<=0){sendReview(false);approval();notice(resuming?'已暂停，未继续执行':'确认已过期，未执行','warn')}
   }
   tick();approvalTimer=setInterval(tick,250)
   notice()
 }
 shape()
}
function consent(e){
 draft=e?.id??null
 $('consent').hidden=!draft
 $('goal').textContent=e?.text||''
 $('goal').scrollTop=0
 $('consentHint').textContent=!e?'':e.replacement?'旧操作已停。确认后，小模只按新要求继续。':'本机未执行。'+e.agent+(e.computer?' 可查看目标窗口并操作键鼠，也可以只接收文字。':' 可接收这条文字。')+'不发送录音。'
 $('allowComputer').hidden=!e?.computer
 $('allowComputer').textContent=e?.replacement?'仅本次共享窗口并按新要求操作':'仅本次共享目标窗口并操作'
 $('continue').hidden=!!e?.live
 $('allowComputer').disabled=!draft
 $('continue').disabled=!draft
 if(e)notice()
 shape()
}
let sampleOutput=false, queuedTasks=0, breathKey=''
const breathPeriods={listen:2800,think:1800,process:1800,act:1300,speak:1100}
// Restart every breathing surface on one shared clock so the pet glow,
// island orb and status dot rise and fall together.
function syncBreath(){
 const pet=$('pet').dataset.mood||''
 const island=$('island').hidden?'':($('island').dataset.state||'')
 const pill=$('buddyStatus').hidden?'':($('buddyStatus').dataset.mood||'')
 const key=pet+'|'+island+'|'+pill
 if(key===breathKey)return
 breathKey=key
 const period=breathPeriods[pet]||breathPeriods[island]||breathPeriods.listen
 document.documentElement.style.setProperty('--breath-sync',-(Date.now()%period)+'ms')
}
function shortStep(text,max=24){
 const clean=String(text||'').replace(/\s+/g,' ').trim()
 return clean.length>max?clean.slice(0,max)+'…':clean
}
function updateBuddyVisual(){
 const effectiveMood=(localSpeaking||(speaking&&!silent))?'speak':
   (activeMood==='error'||activeMood==='done')?activeMood:
   (busy&&target)?'act':
   (busy||responsePending||pending||draft)?'think':
   (listening&&!muted)?'listen':''
 $('pet').dataset.mood=effectiveMood
 let pillText=activeStep
 if(!pillText){
   if(effectiveMood==='act')pillText='正在操控 '+target.split(' · ')[0]
   else if(effectiveMood==='think')pillText=pending||draft?'等待你确认操作':'正在处理…'
   else if(effectiveMood==='speak')pillText='小模正在回复'
   else if(partialPreview&&page!=='chat')pillText='正在听 · '+partialPreview
 }
 if(pillText&&queuedTasks>0&&busy)pillText=shortStep(pillText,18)+' · 待办 '+queuedTasks
 // Single-Island UI invariant: never stack #buddyStatus below #island, #sheet, or #notice!
 const showPill=!!pillText&&$('island').hidden&&$('sheet').hidden&&$('notice').hidden
 $('buddyStatus').hidden=!showPill
 if(showPill){
   $('buddyStatus').dataset.mood=effectiveMood||'listen'
   $('buddyText').textContent=shortStep(pillText,28)
 }
}
function updatePhase(){
 const enabled=['mic','rtc','ptt','sample'].includes(kind)
 $('island').hidden=!enabled
 if(!enabled)return
 let state='listen',text=kind==='ptt'?'按住说话':kind==='rtc'?'Codex 通话':localOnly?'仅本机 · 在听':prefs.speech==='helium'?'Helium 原声':'本机在听'
 if(!listening){state='process';text=kind==='rtc'?'正在连接':'准备语音'}
 else if((speaking||localSpeaking)&&!silent){state='speak';text=kind==='sample'?'样本播放':(localSpeaking&&activeStep?shortStep(activeStep,16):'正在说话')}
 else if(kind==='sample'){text=sampleOutput?(silent?'样本已静音':'样本停顿'):'样本输入'}
 else if(pending&&typeof reviewId==='string'){state='mute';text='等待核对'}
 else if(busy&&target){state='act';text=activeStep?shortStep(activeStep,16):'操控 '+shortStep(target.split(' · ')[0],12)}
 else if(busy||responsePending){state='process';text=activeStep?shortStep(activeStep,16):'正在理解…'}
 else if(muted){state='mute';text='麦克风已静音'}
 else if(pending||draft)text='等待确认'
 else if(partialPreview&&page!=='chat')text=shortStep(partialPreview,16)
 else if(activeMood==='done'&&activeStep)text=shortStep(activeStep,16)
 else if(localOnly&&localHint)text='仅支持本机指令'
 if(queuedTasks>0&&busy)text=shortStep(text,12)+' · 待办 '+queuedTasks
 $('island').dataset.state=state
 if($('phase').textContent!==text)$('phase').textContent=text
}
function refresh(){
 updatePhase()
 updateBuddyVisual()
 syncBreath()
 const voiceOn=!$('island').hidden
 const remote=kind==='rtc'||kind==='text'
 const blocked=busy||pending||remote
 const locked=busy||pending||draft||responsePending||kind==='text'||kind==='file'
 $('stop').hidden=!locked&&kind!=='rtc'&&kind!=='sample'
 $('stop').disabled=false
 $('voice').hidden=voiceOn
 const nativeControl=prefs.speech==='codex'&&(prefs.call_control||prefs.computer)
 label('voice',voiceOn?'挂断语音':nativeControl?'Codex 通话并操作目标窗口':'开启语音')
 $('voice').setAttribute('aria-pressed',String(voiceOn))
 $('voice').disabled=!voiceOn&&!!kind
 $('mic').disabled=kind==='ptt'
 $('mic').hidden=kind==='sample'
 label('mic',muted?'解除麦克风静音':'麦克风静音')
 $('mic').setAttribute('aria-pressed',String(muted))
 label('speaker',silent?'打开语音输出':'关闭语音输出')
 $('speaker').setAttribute('aria-pressed',String(silent))
 icon($('mic'),muted?'mute':'mic')
 icon($('speaker'),silent?'silent':'volume')
 $('list').disabled=busy||pending||remote
 $('send').disabled=blocked&&!(busy&&prefs.computer&&!pending&&!remote)
 $('picker').disabled=busy||pending||remote
 $('configure').disabled=$('direct').disabled=$('sounds').disabled=blocked||!!kind
 const undoReady=canUndo&&!busy&&!pending&&!remote
 $('undoBtn').hidden=!undoReady
 $('undoBtn').disabled=!undoReady
 $('noticeUndo').hidden=!undoReady||$('notice').hidden
 $('noticeUndo').disabled=!undoReady
 $('menuVoice').textContent=voiceOn?'挂断语音':'开启语音'
 $('menuVoice').disabled=!voiceOn&&!!kind
 $('menuUndo').disabled=!undoReady
 $('menuModel').disabled=localOnly||busy||pending||remote
 $('menuLimit').disabled=blocked||!target||!!limit
 $('editor').disabled=blocked
 $('confirm').disabled=$('cancel').disabled=!pending||busy
 $('device').disabled=!!kind
 $('call').disabled=blocked||!!kind||!online||!ready||(choice.agent!=='codex'&&prefs.speech!=='codex')
 $('call').title=choice.agent!=='codex'&&prefs.speech!=='codex'?'当前运行器使用本机离线语音（完全不走 Codex）；如需 Codex 实时通话请在设置中切换':'拨打 Codex 实时通话'
 $('interrupt').disabled=!localSpeaking&&(kind!=='rtc'||!listening)
 $('limit').disabled=blocked||!target||!!limit
 $('scope').textContent=limit?'仅此窗口 · PID '+limit[0]+' / HWND '+limit[1]:target||'自动定位应用，修改前会核对目标。'
 formatRouteText()
 $('route').hidden=!$('route').textContent||!['chat','settings'].includes(page)
 const isLocalAgent=['ollama','lm-studio','vllm','llama-cpp'].includes(choice.agent)
 const agentPrefix=choice.agent==='claude-code'?'Claude':choice.agent==='codex'?'Codex':choice.agent===heliumAgent?'Helium':(isLocalAgent?(choice.agent+' [本地]'):(choice.agent||'Codex'))
 const modelLabel=choice.model?(choice.agent&&choice.agent!=='codex'&&!choice.model.toLowerCase().includes(agentPrefix.toLowerCase())?agentPrefix+' · '+choice.model:choice.model):agentPrefix
 const brain=choice.agent===heliumAgent?'Helium '+choice.effort:(choice.effort?modelLabel+' · '+choice.effort:modelLabel)
 $('picker').textContent=speechName[prefs.speech]+' → '+brain+' ▾'
 $('picker').ariaLabel='快速切换运行器与模型'
 $('voice').title=voiceOn?'挂断语音':nativeControl?'Codex 通话 · '+brain+' 决策，按需共享目标窗口并直接操作':prefs.speech==='codex'?'拨打 Codex 通话 · '+brain:prefs.speech==='helium'?'向 Helium 发送原声指令':'开启本机语音'
 $('direct').textContent=prefs.direct?'直接执行 · 开':'逐条确认'
 $('sounds').textContent=prefs.sounds?'按钮音效 · 开':'按钮音效 · 关'
 $('direct').setAttribute('aria-pressed',String(prefs.direct))
 $('sounds').setAttribute('aria-pressed',String(prefs.sounds))
 $('applyHint').textContent=prefs.call_control?'Codex 通话期间可按需共享目标窗口并直接操作。输入文字不会自动共享画面。':prefs.computer?'电脑操作已开启，模型可看目标窗口并操作键鼠。切换至逐条确认将关闭电脑操作。':prefs.direct?'可回读的表单、字体和建模直接执行。点击、键鼠与敏感操作先确认。':'每次修改前显示计划，由你确认。'
 showArmed()
 $('picker').title=$('picker').textContent
 $('picker').hidden=$('configure').hidden=$('remoteTools').hidden=localOnly
 $('privacy').textContent=localOnly?'仅限本机 · 不连接模型':exchange||(prefs.call_control?'通话直接操作 · 仅目标窗口':prefs.computer?'电脑操作 · 仅目标窗口':(prefs.direct?'直接执行':'逐条确认')+(prefs.speech==='local'&&!prefs.share_text?' · 发送前询问':''))
 $('privacy').title=$('privacy').textContent
 for(const b of $('recordings').children)b.disabled=!!kind
 shape()
}
// Energy and drift are driven solely by PCM levels. Animation frames smooth
// attack and decay between callbacks, and stop on silence.
const reduceMotion=matchMedia('(prefers-reduced-motion: reduce)')
const meter={frame:0,level:0,target:0,at:0,previous:0,drift:0}
function drawOrb(t){
 meter.frame=0
 const dt=Math.max(1,Math.min(45,t-meter.previous))
 meter.previous=t
 if(t-meter.at>65)meter.target=0
 const decay=meter.target>meter.level?26:102
 meter.level+=(meter.target-meter.level)*(1-Math.exp(-dt/decay))
 const active=meter.level>.006||meter.target>.006
 const energy=active&&!reduceMotion.matches?meter.level:0
 meter.drift+=energy*dt*.008
 const css=$('orb').style
 css.setProperty('--energy',energy.toFixed(3))
 css.setProperty('--angle',(meter.drift*57.296).toFixed(1)+'deg')
 css.setProperty('--x',(56+energy*36*Math.sin(meter.drift)).toFixed(2)+'%')
 css.setProperty('--y',(86-energy*(43+21*Math.cos(meter.drift))).toFixed(2)+'%')
 if(active&&!reduceMotion.matches)meter.frame=requestAnimationFrame(drawOrb)
}
function resetOrb(){
 clearTimeout(outputTimer)
 cancelAnimationFrame(meter.frame)
 meter.level=meter.target=meter.drift=0
 speaking=false
 drawOrb(performance.now())
}
function audioLevel(e){
 if((!listening&&!localSpeaking)||$('island').hidden||!Number.isFinite(e.value))return
 if(e.output){
   if(silent||e.value<=.003)return
   if(!speaking){resetOrb();speaking=true;updatePhase()}
   clearTimeout(outputTimer)
   outputTimer=setTimeout(()=>{speaking=false;updatePhase()},148)
 }else if(muted||speaking||localSpeaking||busy||responsePending||pending||draft||sampleOutput)return
 meter.at=performance.now()
 meter.target=Math.min(1,Math.log1p(Math.max(0,e.value-.003)*50)/2.5)
 if(!meter.frame){meter.previous=meter.at-16;meter.frame=requestAnimationFrame(drawOrb)}
}
let catalogTimer,catalogRetries=0
function selectRuntime(agent){
 if(agent!=='codex'&&route==='codex')chooseRoute('local',true)
 requestCatalog(agent)
}
function requestCatalog(agent){
 clearTimeout(catalogTimer)
 catalogRetries=0
 requested=agent;catalog=null
 $('done').disabled=true;$('catalogStatus').textContent='正在读取运行器和模型…'
 $('models').hidden=true
 dispatch('catalog',{agent})
}
function renderCatalog(e){
 if(e?.choice?.agent){
   quickCatalogs[e.choice.agent]=e
   if(quickOpen)renderQuickModels()
 }
 if(e.choice.agent!==requested||page!=='modelsPanel')return
 clearTimeout(catalogTimer)
 // Only refresh pending discovery while the selected agent is unresolved.
 // Keep any in-progress model choice when a probe completes.
 if(e.runtimes.some(r=>r.id===requested&&r.status==='checking')&&catalogRetries<6){
   const pending=e.choice.agent
   catalogTimer=setTimeout(()=>{
     if(page==='modelsPanel'&&requested===pending){
       catalogRetries++
       dispatch('catalog',{agent:pending})
     }
   },Math.min(3000,500*2**catalogRetries))
 }
 if(catalogRetries>0&&catalog?.choice.agent===requested){
   e.choice.model=catalog.choice.model
   e.choice.effort=$('effort').value
   e.choice.tier=$('tier').value
 }
 catalog=e
 const options=(node,items,current,placeholder)=>{
   node.replaceChildren()
   if(placeholder)node.add(new Option(placeholder,''))
   for(const item of items){
     const value=typeof item==='string'?item:item.value
     const opt=new Option(item.label||value,value)
     opt.disabled=item.disabled===true
     node.add(opt)
   }
   node.value=current
 }
 const hel=requested===heliumAgent
 $('pickCodex').disabled=!e.runtimes.some(i=>i.id==='codex'&&i.status==='ready')
 $('pickClaude').disabled=!e.runtimes.some(i=>i.id==='claude-code'&&i.status==='ready')
 $('pickHelium').disabled=!installed
 for(const [id,agent] of [['pickHelium',heliumAgent],['pickCodex','codex'],['pickClaude','claude-code']])$(id).setAttribute('aria-pressed',String(requested===agent))
 options($('runtime'),e.runtimes.map(item=>({
     value:item.id,label:(item.name||item.id)+(item.status==='unavailable'?' · 不可用':item.status==='checking'?' · 检测中':''),
     disabled:item.status==='unavailable'
 })),requested)
 options($('effort'),e.efforts||[],e.choice.effort,hel?'':'默认推理力度')
 $('tier').hidden=hel||!e.tiers?.length
 $('models').hidden=hel
 options($('tier'),e.tiers||[],e.choice.tier,'默认速度')
 const draw=()=>window.renderModels({models:e.models,model:e.choice.model},model=>{e.choice.model=model;draw()})
 draw()
 describeRoute()
}
function renderKeys(data){
 const box=$('keys')
 box.replaceChildren()
 for(const [id,caption] of Object.entries(labels)){
   const row=document.createElement('label')
   row.className='row';row.textContent=caption
   const field=document.createElement('input')
   field.dataset.function=id;field.ariaLabel=caption+'快捷键'
   field.value=data.bindings?.[id]||'';field.placeholder='未绑定';field.maxLength=64
   field.spellcheck=false;field.autocomplete='off'
   row.append(field);box.append(row)
 }
 $('conflict').textContent=data.warning||''
 $('saveKeys').disabled=!data.available
}
function live(e){
 const v=e.data||{}
 if(['live.transcript.done','live.transcript.rejected','live.interrupted'].includes(e.event))clearLiveCaption()
 switch(e.event){
   case 'live.transcript.done':log(v.text,'mine',false);responsePending=true;break
   case 'live.reply.delta':
     if(!messagePart)messagePart=log(' ','',false)
     messagePart.textContent+=v.delta||'';break
   case 'live.reply.done':
     messagePart?.remove();messagePart=null;responsePending=false
     if(v.cancelled)break
     log((v.failed?'回复失败 · ':'模型回复 · ')+(v.text||'未收到正文'),v.failed?'warn':'');break
   case 'live.transcript.rejected':responsePending=false;notice('转写未获接收，请检查会话','warn');break
   case 'live.interrupted':messagePart=null;responsePending=false;break
   default:if(e.event.includes('approval')){log('请在 CueMesh 原会话核对待批准操作','warn');notice('请在原会话核对待批准操作','warn',0)}
 }
}
let liveCaption,captionTimer
function clearLiveCaption(){
 clearTimeout(captionTimer)
 liveCaption?.remove()
 liveCaption=null
}
function showLiveCaption(text){
 if(kind!=='rtc'||muted||page!=='chat'||!text||draft||pending)return
 if(!liveCaption){
   liveCaption=document.createElement('div')
   liveCaption.className='bubble note'
   $('intro').hidden=true
   $('timeline').append(liveCaption)
 }
 liveCaption.textContent='本机预听 · '+text
 if(following)$('timeline').scrollTop=$('timeline').scrollHeight
 clearTimeout(captionTimer)
 captionTimer=setTimeout(clearLiveCaption,3600)
 const visible=liveCaption
 requestAnimationFrame(()=>requestAnimationFrame(()=>{
   if(liveCaption===visible&&page==='chat')dispatch('painted',{stage:'rtc_caption'})
 }))
}
function key(action){
 switch(action){
   case 'new_chat':$('editor').click();break
   case 'chat':panel('chat');break
   case 'settings':panel('settings');break
   case 'messages':$('bell').click();break
   case 'microphone':if(!$('island').hidden)$('mic').click();break
   case 'speaker':$('speaker').click();break
   case 'voice':$('voice').click();break
 }
}
window.receive=e=>{
 window.__BUDDY_TELEMETRY__?.record('in',e)
 if(e.op==='rtc_caption'){showLiveCaption(e.text);return}
 if(e.op==='tts_barge_in'){stopLocalSpeech();return}
 if(e.op.startsWith('rtc_')){window.buddyPeer(e);return}
 const msg=e.message||''
 if(e.op==='level'){audioLevel(e);return}
 const heardLive=e.op==='live'&&e.event==='live.transcript.done'
 if(['mute','stopped','ended','new_session'].includes(e.op))clearLiveCaption()
 if(heardLive||['starting','partial','user','result'].includes(e.op)){
   const stage=heardLive?'live_final':e.pending?'approval':e.verified?'verified':e.visual?'visual_result':e.op
   requestAnimationFrame(()=>requestAnimationFrame(()=>dispatch('painted',{stage})))
 }
 switch(e.op){
   case 'ready':
     if(navigator.platform.startsWith('Mac'))$('preset').textContent='填入 F13–F20 组合'
     online=e.online;ready=e.inputs.length>0;localDecoder=e.available;exchange=e.exchange||''
     choice=e.choice;localOnly=e.localOnly;limit=e.only;hotkeys=e.hotkeys
     prefs=e.prefs;installed=e.heliumInstalled;canArm=e.canArm;canUndo=!!e.canUndo
     $('device').add(new Option(e.inputs.length?'系统默认输入':'没有可用输入',''))
     for(const name of e.inputs)$('device').add(new Option(name,name))
     $('testFiles').hidden=!e.files.length
     e.files.forEach((name,index)=>{
       const btn=document.createElement('button')
       btn.textContent='录音 · '+name.replace(/\.wav$/i,'')
       btn.onclick=()=>dispatch('file',{index})
       $('recordings').append(btn)
     })
     if(e.files.length===1){
       const btn=document.createElement('button')
       btn.textContent='试听本地样本'
       btn.onclick=()=>{panel();dispatch('playback',{index:0})}
       $('recordings').append(btn)
     }
     if(e.files.length===1&&!localOnly){
       const btn=document.createElement('button')
       btn.textContent='用样本测试 Codex 通话'
       btn.onclick=()=>dispatch('test_call',{index:0})
       $('recordings').append(btn)
     }
     if(hotkeys.warning)log(hotkeys.warning,'warn')
     break
   case 'shortcut':key(e.action);return
   case 'keys':
     hotkeys=e.hotkeys
     if(e.error)$('conflict').textContent=e.error
     else{renderKeys(hotkeys);notice('快捷键已保存','good')}
     break
   case 'limited':limit=e.only;notice('仅允许操作此窗口');break
   case 'catalog':renderCatalog(e);break
   case 'configured':{
     const changed=e.prefs.sounds!==prefs.sounds
     choice=e.choice;prefs=e.prefs;armed=false
     if(!prefs.sounds){stopRing();stopLocalSpeech()}
     if(changed&&prefs.sounds)sound('mic-on')
     if(e.quick){
       const labelModel=e.choice.model||e.choice.agent
       notice('已切换至 '+labelModel,'good',2600)
     }else if(page==='modelsPanel'){panel('chat');notice('语音与执行设置已更新')}
     break
   }
   case 'armed':armed=e.value;break
   case 'direct':
     armed=false;busy=true;cancelPendingAck()
     setMood('act','正在执行 · '+(msg.split(' · 请在')[0]||''))
     log('正在执行 · '+(msg.split(' · 请在')[0]||''),'note',false);break
   case 'live_plan':responsePending=false;messagePart=null;break
   case 'binding':busy=true;target=e.name+' · '+e.pid;setMood('act','正在连接 '+e.name);break
   case 'computer_bound':{
     busy=true;target=e.name+' · '+e.pid;cancelPendingAck()
     rawBinding=e.binding||'';formatRouteText()
     const bound=window.buddySpeechStyle?window.buddySpeechStyle.bound(e.name):{spoken:'',pill:'操控 '+e.name+' 中'}
     setMood('act',bound.pill)
     if(bound.spoken)say(bound.spoken,{priority:'normal',minGapMs:2800})
     transientLog('已锁定窗口 · '+e.name)
     break
   }
   case 'preview_binding':
     rawBinding=e.binding||'';formatRouteText()
     break
   case 'focus_review':
     approval(msg,e.id);cancelPendingAck()
     setMood('error','等待焦点核对')
     say(window.buddySpeechStyle?window.buddySpeechStyle.focusReview():'窗口切走了，点下确认我就接着做。',{priority:'high'})
     log(msg,'warn')
     break
   case 'focus_review_ended':
     if(reviewId===e.id){approval();setMood('act','继续执行中')}
     break
   case 'computer_status':
     setMood('act',msg)
     if(msg&&window.buddySpeechStyle?.shouldSpeakComputerStatus(msg))say(msg,{priority:'low',minGapMs:4500})
     if(page==='chat')transientLog(msg)
     else if($('island').hidden)notice(msg,'',3200)
     break
   case 'bound':rawBinding=e.binding||'';formatRouteText();break
   case 'starting':
     kind=e.kind;listening=muted=speaking=sampleOutput=false;stopLocalSpeech();resetOrb()
     if(kind==='rtc'){startRing();setMood('think','正在拨号连接…');notice('正在拨号连接…','',0)}
     if(kind==='file')notice('正在回放测试录音…','',0)
     if(kind==='rtc'&&page==='settings')panel()
     break
   case 'listening':
     stopRing()
     listening=true
     if(!e.sample){
       if(e.rtc&&prefs.sounds&&!silent&&window.playBuddyConnected)window.playBuddyConnected()
       else sound(e.rtc?'call-connect':'mic-on')
     }
     if(!e.sample&&!e.fixture){
       const greet=window.buddySpeechStyle?window.buddySpeechStyle.greeting(!!e.rtc):{spoken:e.rtc?'':'我在，直接说就行。',notice:e.rtc?'已接通，直接说就行。':'我在，直接说就行。',pill:'在听呢，请说'}
       setMood('listen',greet.pill,3200)
       if(greet.spoken)say(greet.spoken,{priority:'normal'})
       notice(greet.notice,'good',4200)
       log(greet.notice,'note',false)
     }
     break
   case 'sample_output':sampleOutput=true;resetOrb();break
   case 'mute':if(muted!==e.muted)sound(e.muted?'mic-off':'mic-on');muted=e.muted;if(!speaking)resetOrb();break
   case 'output':
     if(silent!==e.muted)sound(e.muted?'speaker-off':'speaker-on')
     silent=e.muted
     window.setBuddySpeechMuted?.(silent)
     if(silent){stopRing();stopLocalSpeech();if(speaking)resetOrb()}
     break
   case 'partial':
     if(localSpeaking&&e.text&&e.text.trim().length>=2)stopLocalSpeech()
     if(draft||localOnly&&localHint&&page!=='chat')break
     if(e.text&&e.text.trim()){
       partialPreview=e.text.trim()
       clearTimeout(partialTimer)
       partialTimer=setTimeout(()=>{partialPreview='';refresh()},2600)
     }
     if(page==='chat'){
        if(!transcript)transcript=log(' ','note',false)
        transcript.textContent=e.text
     }
     break
   case 'user':
     clearPartialPreview()
     stopLocalSpeech()
     lastUserText=e.text||''
     transcript?.remove();transcript=null
     following=true;log(e.text,'mine',false);notice()
     break
   case 'request_consent':busy=false;cancelPendingAck();setMood('think','等待你确认操作');say(window.buddySpeechStyle?window.buddySpeechStyle.consent(false):'这一步需要你确认一下。',{priority:'normal',minGapMs:2500});consent(e);break
   case 'draft_cleared':setMood('','');consent();break
   case 'local_limit':
     armed=false
     busy=false
     if(!localHint){
       log('仅限本机。这条指令超出本机能力，未发送或执行。','note',false)
       if($('island').hidden&&page!=='chat')notice('仅支持本机指令，未执行','',3100)
     }
     localHint=true
     break
   case 'assistant':
     setMood('done',shortStep(msg,26),4000)
     say(msg,{priority:'high'})
     log('模型回复 · '+msg);break
   case 'working':{
     clearPartialPreview();closeQuickOverlay()
     busy=true;approval();$('clear').hidden=true;notice()
     if(e.undo){
       cancelPendingAck()
       setMood('act','正在撤回上一步…')
       break
     }
     const ack=window.buddySpeechStyle?window.buddySpeechStyle.ack(lastUserText):{spoken:'好，马上处理。',pill:'正在处理…'}
     setMood('think',ack.pill)
     sayDelayedAck(ack.spoken,240,{minGapMs:2600})
     break
   }
   case 'task_queue':
     queuedTasks=Number(e.count)||0
     if(e.added){
       log('已排队（第 '+e.position+' 个）· 当前任务完成后自动执行：'+shortStep(e.added,30),'note',false)
       say('好的，排在后面，这个做完马上处理。',{priority:'normal',minGapMs:2000})
     }else if(e.started){
       lastUserText=e.started
       log('开始执行排队任务 · '+shortStep(e.started,30),'note',false)
     }
     break
   case 'status':
     if(e.transient||busy){
       if(page==='chat')transientLog(msg)
       else if($('island').hidden)notice(msg,'',2600)
     }else if(page!=='chat')notice(msg)
     else log(msg,'note',false)
     break
   case 'ignored':
     armed=false;busy=false;cancelPendingAck();clearTransientLog();setMood('','')
     break
   case 'quiet':responsePending=false;stopLocalSpeech();resetOrb();notice(msg);break
   case 'result':
     armed=false;localHint=false;clearTransientLog()
     if(typeof e.can_undo==='boolean')canUndo=e.can_undo
     if(e.unbound){target='';rawBinding='';formatRouteText()}
     busy=false;approval(e.pending?msg:'',e.review_id)
     $('clear').hidden=!e.overlay
     if(e.pending){
       cancelPendingAck()
       setMood('think','等待你确认操作')
       say(window.buddySpeechStyle?window.buddySpeechStyle.consent(true):'准备好了，确认一下我就继续。',{priority:'high'})
     }else{
        cancelPendingAck()
        const donePrefix=e.warning?'需核对 · ':e.undone?'已撤回 · ':'已完成 · '
        setMood(e.warning?'error':'done',donePrefix+shortStep(msg,22),4600)
        say(msg,{priority:'high'})
        log(e.visual?msg+' · '+e.actions+' 次操作':msg,e.warning?'warn':(e.verified||e.undone)?'good':'')
        if(page!=='chat'||e.overlay)notice(msg,e.warning?'warn':(e.verified||e.undone)?'good':'',e.overlay?0:4200)
        else notice()
     }
     break
   case 'lost':case 'warning':
     setMood('error',shortStep(msg,26),4600)
     say(msg,{priority:'high',minGapMs:3000})
     if(page!=='chat')notice(msg,'warn',6400)
     log(msg,'warn')
     if(page==='modelsPanel')$('catalogStatus').textContent=msg
     break
   case 'plan_failed':
     armed=false;clearTransientLog()
     if(typeof e.can_undo==='boolean')canUndo=e.can_undo
     target='';rawBinding='';formatRouteText()
     busy=false;approval()
     setMood('error','已暂停 · '+shortStep(msg,22),5200)
     say(msg,{priority:'high'})
     if(page!=='chat')notice(msg,'warn',6200)
     log(msg,'warn');break
   case 'ended':
     clearPartialPreview();clearTransientLog();stopRing();stopLocalSpeech();setMood('','')
     if(['mic','rtc','ptt'].includes(kind)&&listening)sound(kind==='rtc'?'call-end':'mic-off')
     if(kind==='file'&&!busy&&!localHint)notice()
     kind='';listening=muted=speaking=localSpeaking=responsePending=sampleOutput=false;resetOrb()
     clearTimeout(outputTimer);transcript?.remove();transcript=null;messagePart=null
     if(e.error){if(page!=='chat')notice(e.error,'warn',6800);log(e.error,'warn')}
     break
   case 'stopped':
     clearPartialPreview();clearTransientLog();stopRing();stopLocalSpeech()
     if(busy||pending||draft||responsePending)sound('mic-off')
     armed=false;localHint=false;consent();resetOrb()
     target='';rawBinding='';formatRouteText();busy=responsePending=false;approval();$('clear').hidden=true
     transcript?.remove();transcript=null
     {const status=(e.paused?'已暂停后续操作':'已停止后续操作')+(e.uncertain?'，已发出的操作待核实':'')
      const spokenStop=window.buddySpeechStyle?window.buddySpeechStyle.stopped(!!e.paused,!!e.uncertain):status
      setMood(e.uncertain?'error':'done',status,3000)
      say(spokenStop,{priority:'high'})
      if(e.uncertain)log(status,'warn')
      notice(status,e.uncertain?'warn':'',e.uncertain?6200:2400)}
     break
   case 'released':if(!e.ok)log('窗口授权释放未获确认，请核对','warn');break
   case 'backend':log(msg,'note');break
   case 'agent':target='';rawBinding=e.pid?'CueMesh · DCC 进程 '+e.pid:'CueMesh · 未绑定应用';formatRouteText();break
   case 'session':$('session').textContent='会话 '+e.id;break
   case 'new_session':
     sound('pin-drop');armed=false;canUndo=false;clearPartialPreview();clearTransientLog()
     localHint=false;consent();target='';rawBinding='';formatRouteText()
     for(const item of logs)item.remove()
     logs.length=notices.length=0;messagePart=null;limit=e.only||null
     $('session').textContent='';$('intro').hidden=false;$('entry').value=''
     panel('chat');notice();break
   case 'live':live(e);break
 }
 refresh()
}
$('pet').onpointerdown=e=>{if(e.button===0){$('petMenu').hidden=true;dispatch('drag')}}
document.addEventListener('pointerdown',e=>{
 if(!$('petMenu').hidden&&!e.target.closest('#petMenu')){$('petMenu').hidden=true;shape()}
 if(quickOpen&&!e.target.closest('#quickModels,#picker')){toggleQuickModels(false)}
})
document.oncontextmenu=e=>{
 e.preventDefault()
 if(e.target.closest('#pet,#tools')){
   quickOpen=false;$('quickModels').hidden=true;$('picker').setAttribute('aria-expanded','false')
   $('petMenu').hidden=!$('petMenu').hidden
   refresh()
 }
}
$('menuVoice').onclick=()=>{$('petMenu').hidden=true;$('voice').click()}
$('menuUndo').onclick=()=>{$('petMenu').hidden=true;dispatch('undo')}
$('menuModel').onclick=()=>{$('petMenu').hidden=true;panel('chat');toggleQuickModels(true)}
$('menuLimit').onclick=()=>{$('petMenu').hidden=true;dispatch('limit')}
$('menuSettings').onclick=()=>{$('petMenu').hidden=true;panel('settings')}
$('menuExit').onclick=()=>{$('petMenu').hidden=true;dispatch('close')}
$('undoBtn').onclick=$('noticeUndo').onclick=()=>dispatch('undo')
$('openFullModels').onclick=()=>panel('modelsPanel')
$('editor').onclick=()=>dispatch('new_chat')
$('voice').onclick=()=>{
 if(!$('island').hidden){dispatch('hangup');return}
 if(!ready||(prefs.speech!=='codex'&&!localDecoder)){panel('chat');notice($('testFiles').hidden?'麦克风或语音模型不可用，可以输入文字':'录音回放 · 麦克风已禁用');return}
 dispatch('listen',{device:$('device').value})
}
$('bell').onclick=()=>panel(page==='messages'?'':'messages')
$('resume').onclick=()=>panel('chat')
$('hideMessages').onclick=$('fold').onclick=()=>panel()
$('summary').onclick=()=>{notice();panel('chat')}
$('back').onclick=()=>panel(page==='keysPanel'?'settings':'chat')
$('gear').onclick=()=>panel('settings')
$('picker').onclick=()=>toggleQuickModels()
$('configure').onclick=()=>panel('modelsPanel')
$('keysButton').onclick=()=>panel('keysPanel')
$('saveKeys').onclick=()=>dispatch('hotkeys',{bindings:Object.fromEntries(Array.from($('keys').querySelectorAll('input'),el=>[el.dataset.function,el.value.trim()]))})
$('preset').onclick=()=>{
 const ids=['chat','voice','push_to_talk','microphone','speaker','messages','hangup','stop','interrupt','new_chat','cancel','settings']
 for(const el of $('keys').querySelectorAll('input')){
   const i=ids.indexOf(el.dataset.function)
   if(i>=0)el.value=navigator.platform.startsWith('Mac')&&i>=8?'Ctrl+Shift+F'+(i+5):'F'+(13+i)
 }
 $('conflict').textContent='保存后生效。确认操作需自行分配快捷键。'
}
$('arm').onclick=()=>dispatch('arm_fixture')
$('computer').onclick=()=>computerChoice(!computer)
$('direct').onclick=()=>applySettings({direct:!prefs.direct,computer:false,call_control:false})
$('sounds').onclick=()=>applySettings({sounds:!prefs.sounds})
for(const b of $('sources').children)b.onclick=()=>chooseRoute(b.dataset.route,true)
$('pickHelium').onclick=()=>selectRuntime(heliumAgent)
$('pickClaude').onclick=()=>selectRuntime('claude-code')
$('pickCodex').onclick=()=>selectRuntime('codex')
$('shareText').onchange=describeRoute
$('stop').onclick=()=>dispatch('stop')
$('exit').onclick=()=>dispatch('close')
$('mic').onclick=()=>dispatch('mute',{muted:!muted})
$('speaker').onclick=()=>dispatch('output',{muted:!silent})
$('hangup').onclick=()=>dispatch('hangup')
$('call').onclick=()=>dispatch('call',{device:$('device').value})
$('interrupt').onclick=()=>dispatch('interrupt')
$('device').onchange=()=>dispatch('device',{name:$('device').value})
$('limit').onclick=()=>dispatch('limit')
$('runtime').onchange=()=>selectRuntime($('runtime').value)
$('reload').onclick=()=>requestCatalog($('runtime').value||choice.agent)
$('done').onclick=()=>{
 if(!catalog||catalog.choice.agent!==requested)return
 const callOnly=computer&&route==='codex'&&!prefs.computer
 applySettings({choice:{...catalog.choice,effort:$('effort').value,tier:$('tier').value},speech:route,media:$('media').value,share_text:$('shareText').checked,computer:computer&&!callOnly,call_control:callOnly,direct:computer||prefs.direct})
}
function resumeDraft(computer){
 if(!draft||localOnly)return
 $('continue').disabled=$('allowComputer').disabled=true
 dispatch('continue',{id:draft,computer})
}
$('continue').onclick=()=>resumeDraft(false)
$('allowComputer').onclick=()=>resumeDraft(true)
$('dismiss').onclick=()=>{if(draft)dispatch('dismiss',{id:draft})}
$('help').onclick=()=>{
 panel('chat')
 log('说出完整目标，比如“打开 Maya，在里面创建三个小球”。直接模式会执行明确的常规操作。说“停止”可阻止后续步骤，挂断会结束通话。','note')
}
$('list').onclick=()=>{panel('chat');submit('显示控件')}
function sendReview(approve){
 if(pending)dispatch(typeof reviewId==='string'?'focus_review':'review',{id:reviewId,approve})
}
$('confirm').onclick=()=>sendReview(true)
$('cancel').onclick=()=>sendReview(false)
$('clear').onclick=()=>submit('清除')
$('send').onclick=()=>{const text=$('entry').value.trim();if(text){submit(text);$('entry').value='';$('entry').style.height=''}}
$('entry').oninput=e=>{e.target.style.height='auto';e.target.style.height=Math.min(72,e.target.scrollHeight)+'px'}
$('entry').onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing){e.preventDefault();$('send').click()}}
document.onkeydown=e=>{if(e.key==='Escape'&&!e.isComposing){if(!$('petMenu').hidden||quickOpen){closeQuickOverlay();shape()}else if(busy||pending||draft||responsePending)dispatch('stop');else panel()}}
dispatch('ready')
