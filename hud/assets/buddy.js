'use strict'
const $=id=>document.getElementById(id)
const t=(k,p)=>window.t?window.t(k,p):k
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
 break:'<path d="M5 10v4M10 5v14M15 8v8M20 10v4"/>',
 cpu:'<rect x="7" y="7" width="10" height="10" rx="2"/><path d="M9 3v4M15 3v4M9 17v4M15 17v4M3 9h4M3 15h4M17 9h4M17 15h4"/>',
 keyboard:'<rect x="2" y="6" width="20" height="12" rx="2"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"/>',
 bolt:'<path d="M13 2 4 14h7l-1 8 10-12h-7z"/>',
 target:'<circle cx="12" cy="12" r="8"/><circle cx="12" cy="12" r="3"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3"/>',
 list:'<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>',
 globe:'<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18"/>',
 help:'<circle cx="12" cy="12" r="9"/><path d="M9.5 9a2.5 2.5 0 0 1 5 0c0 1.8-2.5 2.2-2.5 4M12 17h.01"/>',
 power:'<path d="M12 3v9M7.2 6.2a8 8 0 1 0 9.6 0"/>',
 chevron:'<path d="m9 6 6 6-6 6"/>',
 clock:'<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
 play:'<path d="m8 5 11 7-11 7z"/>'
}
function icon(button,name){
 const svg=document.createElementNS('http://www.w3.org/2000/svg','svg')
 svg.setAttribute('viewBox','0 0 24 24');svg.setAttribute('aria-hidden','true')
 svg.innerHTML=icons[name];button.querySelector('svg')?.remove();button.prepend(svg)
}
document.querySelectorAll('[data-icon]').forEach(b=>{if(!b.textContent.trim())b.ariaLabel=b.title;icon(b,b.dataset.icon)})
if($('cat'))$('cat').alt=t('ui.pet.name')
const dispatch=(op,fields={})=>{
 const payload={op,...fields}
 window.__BUDDY_TELEMETRY__?.record('out',payload)
 window.ipc.postMessage(JSON.stringify(payload))
}

let page='', kind='', ready=false, localDecoder=false, listening=false, muted=false, silent=false, exchange=''
let busy=false, pending=false, online=false, localOnly=false, speaking=false, localSpeaking=false
let activeMood='', activeStep='', moodTimer=null, lastUserText='', canUndo=false
let partialPreview='', partialTimer=null, quickOpen=false, quickAgent='', quickCatalogs={}
let draft=null, localHint=false, reviewId=0, reviewKind='review'
const heliumAgent='dcc-buddy-helium'
const speechName=s=>t('ui.speech.'+s)
let prefs={speech:'local',media:'desktop',direct:true,computer:false,share_text:false,sounds:true,speaker_focus:'adaptive',language:'auto'}, route='local', installed=false, armed=false, canArm=false
let speakerFocusState={mode:'adaptive',backend:'acoustic_mfcc',enrolled:false}, speakerFocusEnrolling=false
let computer=false
function computerChoice(enabled){
 computer=enabled
 $('computer').setAttribute('aria-pressed',String(computer))
 $('computer').textContent=computer?t('ui.computer.on'):t('ui.computer.label')
 $('computerHint').textContent=computer?t('ui.computer.hint_on'):t('ui.computer.hint')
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
 const description=route==='helium'?t('ui.catalog.route_helium'):route==='codex'?(requested==='codex'?t('ui.catalog.route_codex_direct'):t('ui.catalog.route_codex_other')):computer?t('ui.catalog.route_local_computer'):$('shareText').checked?t('ui.catalog.route_local_share'):t('ui.catalog.route_local_ask')
 $('catalogStatus').textContent=runtime?.status==='checking'&&catalogRetries<6?t('ui.catalog.checking'):invalid?t('ui.catalog.not_ready'):description+(hel?t('ui.catalog.helium_note'):'')
}
function applySettings(patch){
 dispatch('configure',{prefs:{...prefs,choice,...patch}})
}
function showArmed(){
 $('arm').hidden=!canArm||!prefs.direct
 $('arm').textContent=armed?t('ui.arm.armed'):busy&&prefs.computer?t('ui.arm.followup'):t('ui.arm.default')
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
const pages={chat:'DCC Buddy',settings:t('ui.page.settings'),modelsPanel:t('ui.page.models'),keysPanel:t('ui.page.keys')}
const labels={
 chat:t('ui.label.chat'),
 new_chat:t('ui.label.new_chat'),
 voice:t('ui.label.voice'),
 push_to_talk:t('ui.label.push_to_talk'),
 microphone:t('ui.label.microphone'),
 speaker:t('ui.label.speaker'),
 messages:t('ui.label.messages'),
 hangup:t('ui.label.hangup'),
 stop:t('ui.label.stop'),
 interrupt:t('ui.label.interrupt'),
 approve:t('ui.label.approve'),
 cancel:t('ui.label.cancel'),
 settings:t('ui.label.settings')
}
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
function captureModeMismatch(agentId){
 if(kind!=='mic'&&kind!=='ptt')return false
 return (agentId===heliumAgent)!==(prefs.speech==='helium')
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
   return item.local?t('ui.quick.local_badge',{name:base}):base
 }
 for(const item of rawRuntimes){
   if(item.status==='unavailable'&&item.id!==quickAgent)continue
   const btn=document.createElement('button')
   btn.textContent=shortName(item)
   btn.setAttribute('aria-pressed',String(item.id===quickAgent))
   btn.disabled=item.status==='unavailable'||captureModeMismatch(item.id)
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
   wait.textContent=t('ui.quick.loading')
   listHost.append(wait)
 }else{
   const items=(activeCat.models||[]).slice(0,18)
   for(const m of items){
     const val=typeof m==='string'?m:(m.value??'')
     const lbl=typeof m==='string'?m:(m.label||val||t('ui.models.default_model'))
     const btn=document.createElement('button')
     const left=document.createElement('span')
     left.textContent=lbl
     btn.append(left)
     const isCurrent=choice.agent===quickAgent&&(choice.model||'')===val
     if(isCurrent||/\[视觉\]|\[vision\]|本地|local/i.test(lbl)){ // i18n-allow
       const tag=document.createElement('span')
       tag.className='tag'
       tag.textContent=isCurrent?t('ui.quick.tag_current'):t('ui.quick.tag_vision')
       btn.append(tag)
     }
     btn.setAttribute('aria-pressed',String(isCurrent))
     btn.disabled=captureModeMismatch(quickAgent)
     btn.onclick=()=>{
       closeQuickOverlay()
       dispatch('quick_model',{agent:quickAgent,model:val})
     }
     listHost.append(btn)
   }
 }
 const caps=cat?.capabilities
 const localCount=Array.isArray(caps?.local_services)?caps.local_services.length:0
 $('quickCapability').textContent=localCount>0?t('ui.quick.cap_local_count',{n:localCount}):(cat?.runtimes?.some(r=>r.local)?t('ui.quick.cap_local'):t('ui.quick.cap_default'))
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
 if(next==='settings'){
   $('language').value=prefs.language||'auto'
   syncSpeakerFocusUi()
   const audioHintText=localOnly?t('ui.audio_hint.local_only'):!ready?t('ui.audio_hint.no_mic'):prefs.speech==='helium'?t('ui.audio_hint.helium'):prefs.speech==='codex'?t('ui.audio_hint.codex'):t('ui.audio_hint.local')
   $('audioHint').textContent=audioHintText
   $('device').title=audioHintText
 }
 refresh()
}
function renderMessages(){
 const host=$('history')
 host.replaceChildren()
 const entries=notices.length?notices.slice(-10).reverse():[{text:t('ui.messages.empty'),style:'note'}]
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
   const appLabel=target?target.split(' · ')[0]:(rawBinding.includes('CueMesh')?rawBinding:t('ui.route.bound_default'))
   $('route').textContent=rawBinding.startsWith('provider=')?t('ui.route.current_target',{app:appLabel}):rawBinding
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
function stripReviewSuffix(text){
 return String(text||'').split(/\s*·\s*(?:请在|Please\b)/i)[0] // i18n-allow
}
function approval(text='',id=0,kind='review',timeoutMs=0,code=''){
 reviewId=id
 reviewKind=kind||(typeof id==='string'?'focus_review':'review')
 clearInterval(approvalTimer)
 pending=!!text;$('approval').hidden=!pending
 const resuming=reviewKind==='focus_review'
 $('confirm').textContent=resuming?t('ui.approval.resume'):t('ui.approval.confirm')
 const badge=$('safetyCodeBadge')
 if(badge){
   badge.hidden=!pending||!code
   badge.textContent=code?t('ui.takeover.code_prefix',{code}):''
 }
 if(pending){
   $('pending').textContent=stripReviewSuffix(text)
   $('destination').textContent=target
   $('destination').title=target
   const waitMs=timeoutMs>0?timeoutMs:(resuming?60000:20000)
   const until=performance.now()+waitMs
   const tick=()=>{
     const n=Math.ceil((until-performance.now())/1000)
     $('countdown').textContent=t('ui.approval.countdown',{n})
     if(n<=0){sendReview(false);approval();notice(resuming?t('ui.approval.paused'):t('ui.approval.expired'),'warn')}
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
 $('consentHint').textContent=!e?'':e.replacement?t('ui.consent.hint_replace'):e.computer?t('ui.consent.hint_computer',{agent:e.agent}):t('ui.consent.hint_text',{agent:e.agent})
 $('allowComputer').hidden=!e?.computer
 $('allowComputer').textContent=e?.replacement?t('ui.consent.allow_computer_replace'):t('ui.consent.allow_computer')
 $('continue').hidden=!!e?.live
 $('allowComputer').disabled=!draft
 $('continue').disabled=!draft
 if(e)notice()
 shape()
}
let sampleOutput=false, queuedTasks=0, breathKey='', execIslandActive=false, takeoverPause=null
let schedules=[], activeAlert=null, islandDrawerOpen=false, islandMode={roi:false,burst:false,coach:false}, scheduleTickTimer=null, goalReceipts=[], lastGoalReceipt=null
function pendingSchedules(){
 return (schedules||[]).filter(s=>s&&s.enabled&&s.status==='pending')
}
function formatCountdown(item){
 if(!item?.run_at)return item?.cron||'--'
 const ms=Date.parse(item.run_at)-Date.now()
 if(!Number.isFinite(ms))return '--'
 const total=Math.max(0,Math.ceil(ms/1000))
 const h=Math.floor(total/3600), m=Math.floor((total%3600)/60), s=total%60
 const pad=n=>String(n).padStart(2,'0')
 return h>0?`${h}:${pad(m)}:${pad(s)}`:`${pad(m)}:${pad(s)}`
}
function renderSchedules(){
 const items=pendingSchedules()
 const next=items[0]
 const chipText=next?formatCountdown(next)+(items.length>1?' +'+ (items.length-1):''):''
 $('islandTimerChip').hidden=!next
 $('restTimerChip').hidden=!next||execIslandActive||islandDrawerOpen||!!activeAlert
 if(next){
   $('islandTimerChip').textContent=chipText
   icon($('islandTimerChip'),'clock')
   $('restTimerChip').textContent=chipText
   icon($('restTimerChip'),'clock')
 }
 $('islandDrawerCount').textContent=items.length?String(items.length):''
 const list=$('islandScheduleList')
 list.replaceChildren()
 if(!items.length){
   const empty=document.createElement('small')
   empty.textContent=t('ui.island.schedules_empty')
   list.append(empty)
 }else{
   for(const item of items){
     const row=document.createElement('div')
     row.className='schedRow'
     const title=document.createElement('span')
     title.className='schedTitle'
     title.textContent=item.title||item.prompt
     title.title=item.prompt||''
     const time=document.createElement('span')
     time.className='schedTime'
     time.textContent=formatCountdown(item)
     const run=document.createElement('button')
     run.className='icon'
     run.title=t('ui.island.run_now')
     icon(run,'play')
     run.onclick=()=>dispatch('schedule_fire',{id:item.id})
     const cancel=document.createElement('button')
     cancel.className='icon'
     cancel.title=t('ui.island.cancel_schedule')
     icon(cancel,'close')
     cancel.onclick=()=>dispatch('schedule_cancel',{id:item.id})
     row.append(title,time,run,cancel)
     list.append(row)
   }
 }
 if(items.length&&!scheduleTickTimer){
   scheduleTickTimer=setInterval(()=>{
     if(!pendingSchedules().length){clearInterval(scheduleTickTimer);scheduleTickTimer=null;return}
     renderSchedules()
   },1000)
 }else if(!items.length&&scheduleTickTimer){
   clearInterval(scheduleTickTimer);scheduleTickTimer=null
 }
}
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
   if(effectiveMood==='act')pillText=t('ui.pill.controlling',{app:target.split(' · ')[0]})
   else if(effectiveMood==='think')pillText=pending||draft?t('ui.pill.waiting_confirm'):t('ui.pill.processing')
   else if(effectiveMood==='speak')pillText=t('ui.pill.speaking')
   else if(partialPreview&&page!=='chat')pillText=t('ui.pill.listening',{text:partialPreview})
 }
 if(pillText&&queuedTasks>0&&busy)pillText=t('ui.island.queued_suffix',{text:shortStep(pillText,18),n:queuedTasks})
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
 let state='listen',text=kind==='ptt'?t('ui.island.ptt'):kind==='rtc'?t('ui.island.rtc'):localOnly?t('ui.island.local_only_listening'):prefs.speech==='helium'?t('ui.models.source_helium'):t('ui.island.local_listening')
 if(!listening){state='process';text=kind==='rtc'?t('ui.island.connecting'):t('ui.island.preparing')}
 else if((speaking||localSpeaking)&&!silent){state='speak';text=kind==='sample'?t('ui.island.sample_play'):(localSpeaking&&activeStep?shortStep(activeStep,16):t('ui.island.speaking'))}
 else if(kind==='sample'){text=sampleOutput?(silent?t('ui.island.sample_muted'):t('ui.island.sample_pause')):t('ui.island.sample_input')}
 else if(pending&&typeof reviewId==='string'){state='mute';text=t('ui.island.waiting_review')}
 else if(busy&&target){state='act';text=activeStep?shortStep(activeStep,16):t('ui.island.controlling',{app:shortStep(target.split(' · ')[0],12)})}
 else if(busy||responsePending){state='process';text=activeStep?shortStep(activeStep,16):t('ui.island.understanding')}
 else if(muted){state='mute';text=t('ui.island.mic_muted')}
 else if(pending||draft)text=t('ui.island.waiting_confirm')
 else if(partialPreview&&page!=='chat')text=shortStep(partialPreview,16)
 else if(activeMood==='done'&&activeStep)text=shortStep(activeStep,16)
 else if(localOnly&&localHint)text=t('ui.island.local_only_hint')
 if(queuedTasks>0&&busy)text=t('ui.island.queued_suffix',{text:shortStep(text,12),n:queuedTasks})
 $('island').dataset.state=state
 if($('phase').textContent!==text)$('phase').textContent=text
}
function syncExecIsland(){
 const showStack=execIslandActive||!!activeAlert||islandDrawerOpen||!!takeoverPause
 document.body.classList.toggle('exec-island',showStack)
 $('islandStack').hidden=!showStack
 $('takeoverCard').hidden=!takeoverPause
 $('execResume').hidden=!takeoverPause
 $('islandAlert').hidden=!activeAlert||!!takeoverPause
 $('islandDrawer').hidden=!islandDrawerOpen||!!takeoverPause
 renderSchedules()
 if(!showStack)return
 const state=takeoverPause?'paused':activeAlert?'alert':islandMode.coach?'coach':(busy&&target)?'act':'think'
 $('execIsland').dataset.state=state
 const appShort=target?shortStep(target.split(' · ')[0],18):''
 let primary='', sub=''
 if(takeoverPause){
   primary=t('ui.takeover.title')
   sub=takeoverPause.step?shortStep(takeoverPause.step,26):t('ui.takeover.sub')
   const tag=$('takeoverApp')
   const appName=takeoverPause.app||appShort
   tag.hidden=!appName
   tag.textContent=appName
 }else if(activeAlert){
   primary=activeAlert.item?.title||activeAlert.message
   sub=appShort
 }else{
   primary=activeStep?shortStep(activeStep,22):(appShort||t('ui.pill.working'))
   sub=activeStep&&appShort&&!primary.includes(appShort)?appShort:''
 }
 if(queuedTasks>0&&!activeAlert&&!takeoverPause)primary=t('ui.island.queued_suffix',{text:shortStep(primary,14),n:queuedTasks})
 if($('execPrimary').textContent!==primary)$('execPrimary').textContent=primary
 $('execSub').hidden=!sub
 if(sub&&$('execSub').textContent!==sub)$('execSub').textContent=sub
 $('execWave').hidden=!(listening||localSpeaking||speaking||kind==='rtc')
 const badge=$('execModeBadge')
 if(takeoverPause){badge.hidden=true}
 else if(islandMode.coach){badge.hidden=false;badge.className='islandBadge coach';badge.textContent=t('ui.island.mode_coach')}
 else if(islandMode.burst){badge.hidden=false;badge.className='islandBadge';badge.textContent=t('ui.island.mode_burst')}
 else if(islandMode.roi){badge.hidden=false;badge.className='islandBadge';badge.textContent=t('ui.island.mode_roi')}
 else{badge.hidden=true}
 if(activeAlert){
   $('islandAlertTitle').textContent=activeAlert.item?.title||t('ui.island.schedules_title')
   $('islandAlertBody').textContent=activeAlert.item?.prompt||activeAlert.message||''
   $('islandAlertRun').hidden=!activeAlert.needs_confirm
 }
 $('execStop').hidden=!execIslandActive&&!busy&&!takeoverPause
 $('execDrawerBtn').hidden=!!takeoverPause
 icon($('execDrawerBtn'),islandDrawerOpen?'up':'down')
 const showMic=listening||kind==='rtc'
 $('execMic').hidden=!showMic
 $('execMic').disabled=kind==='ptt'
 if(showMic){
   label('execMic',muted?t('ui.mic.unmute'):t('ui.mic.mute'))
   $('execMic').setAttribute('aria-pressed',String(muted))
   icon($('execMic'),muted?'mute':'mic')
 }
}
function renderSettingsModelCard(agentPrefix,applyHintText){
 const nameEl=$('modelSummaryName'), subEl=$('modelSummarySub'), pillsHost=$('modelMetaPills')
 if(!nameEl||!subEl||!pillsHost)return
 nameEl.textContent=choice.model||t('ui.models.default_model')
 subEl.textContent=agentPrefix+(choice.agent&&choice.agent!==agentPrefix.toLowerCase()?' · '+choice.agent:'')
 pillsHost.replaceChildren()
 const addPill=(text,active=false)=>{
   if(!text)return
   const pill=document.createElement('span')
   pill.className=active?'metaPill active':'metaPill'
   pill.textContent=text
   pillsHost.append(pill)
 }
 addPill(speechName(prefs.speech))
 if(choice.effort)addPill(choice.effort)
 if(choice.tier)addPill(choice.tier)
 const useComputer=!!(prefs.computer||prefs.call_control)
 addPill(useComputer?t('ui.computer.short_on'):(prefs.direct?t('ui.direct.short_on'):t('ui.direct.short_off')),useComputer)
 $('configure').title=$('picker').textContent+' — '+applyHintText
}
function syncSpeakerFocusUi(){
 const sel=$('speakerFocus'), enrollBtn=$('enrollVoiceprint'), clearBtn=$('clearVoiceprint'), hint=$('speakerFocusHint')
 if(!sel||!enrollBtn||!clearBtn||!hint)return
 const mode=prefs.speaker_focus||speakerFocusState.mode||'adaptive'
 sel.value=mode
 const blocked=busy||pending||kind==='rtc'||kind==='text'||!!kind||speakerFocusEnrolling
 sel.disabled=blocked
 enrollBtn.disabled=blocked||!ready
 clearBtn.hidden=!speakerFocusState.enrolled
 clearBtn.disabled=blocked
 const backendLabel=speakerFocusState.backend==='neural_3dspeaker'?t('ui.speaker_focus.backend_neural'):t('ui.speaker_focus.backend_acoustic')
 hint.textContent=speakerFocusEnrolling?t('ui.speaker_focus.recording'):mode==='off'?t('ui.speaker_focus.hint_off'):speakerFocusState.enrolled?t('ui.speaker_focus.hint_enrolled',{backend:backendLabel}):t('ui.speaker_focus.hint_adaptive',{backend:backendLabel})
}
function refresh(){
 syncExecIsland()
 updatePhase()
 updateBuddyVisual()
 syncBreath()
 syncSpeakerFocusUi()
 const voiceOn=!$('island').hidden
 const remote=kind==='rtc'||kind==='text'
 const blocked=busy||pending||remote
 const locked=busy||pending||draft||responsePending||kind==='text'||kind==='file'
 const heliumCapture=(kind==='mic'||kind==='ptt')&&prefs.speech==='helium'
 $('stop').hidden=!locked&&kind!=='rtc'&&kind!=='sample'
 $('stop').disabled=false
 $('voice').hidden=voiceOn
 const nativeControl=prefs.speech==='codex'&&(prefs.call_control||prefs.computer)
 label('voice',voiceOn?t('ui.voice.stop'):nativeControl?t('ui.voice.start_codex_control'):t('ui.voice.start'))
 $('voice').setAttribute('aria-pressed',String(voiceOn))
 $('voice').disabled=!voiceOn&&!!kind
 const cm=$('composerVoice')
 if(cm){
   cm.setAttribute('aria-pressed',String(voiceOn))
   cm.disabled=!voiceOn&&!!kind
   label('composerVoice',voiceOn?t('ui.voice.stop'):t('ui.voice.start'))
   icon(cm,voiceOn?'hangup':'wave')
 }
 const sp=$('sheetStatusPill'), st=$('sheetStatusText')
 if(sp&&st){
   let pState='', pText=''
   if(page==='chat'){
     if(takeoverPause){pState='paused';pText=t('ui.island.mode_paused')}
     else if(busy){pState='act';pText=t('ui.pill.working')}
     else if(listening&&!muted){pState='listen';pText=t('ui.island.local_listening')}
     else if(activeMood==='done'){pState='done';pText=t('ui.overlay.phase_done')}
   }
   sp.hidden=!pText
   if(pText){sp.dataset.state=pState;st.textContent=pText}
 }
 $('mic').disabled=kind==='ptt'
 $('mic').hidden=kind==='sample'
 label('mic',muted?t('ui.mic.unmute'):t('ui.mic.mute'))
 $('mic').setAttribute('aria-pressed',String(muted))
 label('speaker',silent?t('ui.speaker.on'):t('ui.speaker.off'))
 $('speaker').setAttribute('aria-pressed',String(silent))
 icon($('mic'),muted?'mute':'mic')
 icon($('speaker'),silent?'silent':'volume')
 $('list').disabled=busy||pending||remote
 const inCallControl=kind==='rtc'&&(prefs.computer||prefs.call_control)
 $('send').disabled=pending||(remote&&!inCallControl)||(busy&&!prefs.computer&&!inCallControl)
 $('picker').disabled=busy||pending||remote||heliumCapture
 $('configure').disabled=$('direct').disabled=$('sounds').disabled=$('language').disabled=blocked||!!kind
 const undoReady=canUndo&&!busy&&!pending&&!remote
 $('undoBtn').hidden=!undoReady
 $('undoBtn').disabled=!undoReady
 $('noticeUndo').hidden=!undoReady||$('notice').hidden
 $('noticeUndo').disabled=!undoReady
 $('menuVoice').textContent=voiceOn?t('ui.voice.stop'):t('ui.voice.start')
 $('menuVoice').disabled=!voiceOn&&!!kind
 $('menuUndo').disabled=!undoReady
 $('menuModel').disabled=localOnly||busy||pending||remote||heliumCapture
 $('menuLimit').disabled=blocked||!target||!!limit
 $('editor').disabled=blocked
 $('confirm').disabled=$('cancel').disabled=!pending||busy
 $('device').disabled=!!kind
 $('call').disabled=blocked||!!kind||!online||!ready||(choice.agent!=='codex'&&prefs.speech!=='codex')
 $('call').title=choice.agent!=='codex'&&prefs.speech!=='codex'?t('ui.call.title_local'):t('ui.call.title')
 $('interrupt').disabled=!localSpeaking&&(kind!=='rtc'||!listening)
 $('limit').disabled=blocked||!target||!!limit
 $('scope').textContent=limit?t('ui.limit.active',{pid:limit[0],hwnd:limit[1]}):target||t('ui.scope.default')
 $('scope').hidden=!limit&&!target
 const audioHintText=localOnly?t('ui.audio_hint.local_only'):!ready?t('ui.audio_hint.no_mic'):prefs.speech==='helium'?t('ui.audio_hint.helium'):prefs.speech==='codex'?t('ui.audio_hint.codex'):t('ui.audio_hint.local')
 $('audioHint').textContent=audioHintText
 $('device').title=audioHintText
 formatRouteText()
 $('route').hidden=!$('route').textContent||!['chat','settings'].includes(page)
 const isLocalAgent=['ollama','lm-studio','vllm','llama-cpp'].includes(choice.agent)
 const agentPrefix=choice.agent==='claude-code'?'Claude':choice.agent==='codex'?'Codex':choice.agent===heliumAgent?'Helium':(isLocalAgent?t('ui.agent.local_suffix',{name:choice.agent}):(choice.agent||'Codex'))
 const modelLabel=choice.model?(choice.agent&&choice.agent!=='codex'&&!choice.model.toLowerCase().includes(agentPrefix.toLowerCase())?agentPrefix+' · '+choice.model:choice.model):agentPrefix
 const brain=choice.agent===heliumAgent?'Helium '+choice.effort:(choice.effort?modelLabel+' · '+choice.effort:modelLabel)
 $('picker').textContent=speechName(prefs.speech)+' → '+brain+' ▾'
 $('picker').ariaLabel=t('ui.picker.aria')
 $('voice').title=voiceOn?t('ui.voice.stop'):nativeControl?t('ui.voice.start_codex_control_title',{brain}):prefs.speech==='codex'?t('ui.voice.start_codex',{brain}):prefs.speech==='helium'?t('ui.voice.start_helium'):t('ui.voice.start_local')
 $('directLabel').textContent=prefs.direct?t('ui.direct.short_on'):t('ui.direct.short_off')
 $('soundsLabel').textContent=t('ui.sounds.short')
 icon($('sounds'),prefs.sounds?'volume':'silent')
 $('sounds').title=prefs.sounds?t('ui.sounds.on'):t('ui.sounds.off')
 $('direct').setAttribute('aria-pressed',String(prefs.direct))
 $('sounds').setAttribute('aria-pressed',String(prefs.sounds))
 const applyHintText=prefs.call_control?t('ui.apply_hint.call_control'):prefs.computer?t('ui.apply_hint.computer'):prefs.direct?t('ui.apply_hint.direct'):t('ui.apply_hint.confirm')
 $('applyHint').textContent=applyHintText
 $('direct').title=applyHintText
 showArmed()
 $('picker').title=$('picker').textContent
 renderSettingsModelCard(agentPrefix,applyHintText)
 $('picker').hidden=$('configure').hidden=$('remoteTools').hidden=localOnly
 $('privacy').textContent=localOnly?t('ui.privacy.local_only'):exchange||(prefs.call_control?t('ui.privacy.call_control'):prefs.computer?t('ui.privacy.computer'):(prefs.direct?t('ui.privacy.direct'):t('ui.privacy.confirm'))+(prefs.speech==='local'&&!prefs.share_text?t('ui.privacy.local_ask'):''))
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
 const eStr=energy.toFixed(3)
 css.setProperty('--energy',eStr)
 document.documentElement.style.setProperty('--energy',eStr)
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
 if((!listening&&!localSpeaking)||($('island').hidden&&!execIslandActive)||!Number.isFinite(e.value))return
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
 else if(agent!==heliumAgent&&route==='helium')chooseRoute('local',true)
 requestCatalog(agent)
}
function requestCatalog(agent){
 clearTimeout(catalogTimer)
 catalogRetries=0
 requested=agent;catalog=null
 $('done').disabled=true;$('catalogStatus').textContent=t('ui.catalog.loading')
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
     value:item.id,label:(item.name||item.id)+(item.status==='unavailable'?t('ui.runtime.unavailable'):item.status==='checking'?t('ui.runtime.checking'):''),
     disabled:item.status==='unavailable'
 })),requested)
 const syncEfforts=(modelVal,currentEffort)=>{
   const picked=Array.isArray(e.models)?e.models.find(m=>m.value===modelVal):null
   const list=Array.isArray(picked?.efforts)&&picked.efforts.length?picked.efforts:(e.efforts||[])
   const allowed=list.map(item=>typeof item==='string'?item:item.value)
   const next=currentEffort&&allowed.includes(currentEffort)?currentEffort:(hel?(allowed[0]||''):'')
   e.choice.effort=next
   options($('effort'),list,next,hel?'':t('ui.effort.default'))
 }
 $('tier').hidden=hel||!e.tiers?.length
 $('models').hidden=hel
 options($('tier'),e.tiers||[],e.choice.tier,t('ui.tier.default'))
 const draw=(desiredEffort)=>{
   syncEfforts(e.choice.model,desiredEffort)
   window.renderModels({models:e.models,model:e.choice.model},model=>{
     const chosenEffort=$('effort').value
     e.choice.model=model
     draw(chosenEffort)
   })
 }
 draw(e.choice.effort)
 describeRoute()
}
function renderKeys(data){
 const box=$('keys')
 box.replaceChildren()
 for(const [id,caption] of Object.entries(labels)){
   const row=document.createElement('label')
   row.className='row';row.textContent=caption
   const field=document.createElement('input')
   field.dataset.function=id;field.ariaLabel=t('ui.keys.aria',{label:caption})
   field.value=data.bindings?.[id]||'';field.placeholder=t('ui.keys.unbound');field.maxLength=64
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
     {const body=v.text||t('ui.live.no_body')
      log(v.failed?t('ui.live.reply_failed',{text:body}):t('ui.live.reply_ok',{text:body}),v.failed?'warn':'')}
     break
   case 'live.transcript.rejected':responsePending=false;notice(t('ui.live.rejected'),'warn');break
   case 'live.interrupted':messagePart=null;responsePending=false;break
   default:if(e.event.includes('approval')){log(t('ui.live.approval_log'),'warn');notice(t('ui.live.approval_notice'),'warn',0)}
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
 liveCaption.textContent=t('ui.live.caption_prefix',{text})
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
     if(navigator.platform.startsWith('Mac'))$('preset').textContent=t('ui.keys.preset_mac')
     online=e.online;ready=e.inputs.length>0;localDecoder=e.available;exchange=e.exchange||''
     choice=e.choice;localOnly=e.localOnly;limit=e.only;hotkeys=e.hotkeys
     prefs={language:'auto',speaker_focus:'adaptive',...e.prefs};installed=e.heliumInstalled;canArm=e.canArm;canUndo=!!e.canUndo
     if(e.speakerFocus)speakerFocusState=e.speakerFocus
     if(typeof e.outputMuted==='boolean'){silent=e.outputMuted;window.setBuddySpeechMuted?.(silent)}
     if(e.build?.display){$('buildVersion').textContent=t('ui.build.label',{version:e.build.display});$('buildVersion').title=e.build.display}
     $('language').value=prefs.language||'auto'
     $('device').add(new Option(e.inputs.length?t('ui.device.default'):t('ui.device.none'),''))
     for(const name of e.inputs)$('device').add(new Option(name,name))
     $('testFiles').hidden=!e.files.length
     e.files.forEach((name,index)=>{
       const btn=document.createElement('button')
       btn.textContent=t('ui.sample.recording',{name:name.replace(/\.wav$/i,'')})
       btn.onclick=()=>dispatch('file',{index})
       $('recordings').append(btn)
     })
     if(e.files.length===1){
       const btn=document.createElement('button')
       btn.textContent=t('ui.sample.listen')
       btn.onclick=()=>{panel();dispatch('playback',{index:0})}
       $('recordings').append(btn)
     }
     if(e.files.length===1&&!localOnly){
       const btn=document.createElement('button')
       btn.textContent=t('ui.sample.test_call')
       btn.onclick=()=>dispatch('test_call',{index:0})
       $('recordings').append(btn)
     }
     if(hotkeys.warning)log(hotkeys.warning,'warn')
     break
   case 'shortcut':key(e.action);return
   case 'keys':
     hotkeys=e.hotkeys
     if(e.error)$('conflict').textContent=e.error
     else{renderKeys(hotkeys);notice(t('ui.keys.saved'),'good')}
     break
   case 'limited':limit=e.only;notice(t('ui.limit.notice'));break
   case 'catalog':renderCatalog(e);break
   case 'configured':{
     const changed=e.prefs.sounds!==prefs.sounds
     choice=e.choice;prefs={language:'auto',speaker_focus:'adaptive',...e.prefs};armed=false
     if(e.speakerFocus)speakerFocusState=e.speakerFocus
     $('language').value=prefs.language||'auto'
     if(!prefs.sounds){stopRing();stopLocalSpeech()}
     if(changed&&prefs.sounds)sound('mic-on')
     if(e.quick){
       const labelModel=e.choice.model||e.choice.agent
       notice(t('ui.models.switched',{model:labelModel}),'good',2600)
     }else if(page==='modelsPanel'){panel('chat');notice(t('ui.models.saved'))}
     break
   }
   case 'speaker_focus':
     speakerFocusEnrolling=!!e.enrolling
     if(e.status)speakerFocusState=e.status
     if(msg){notice(msg,speakerFocusEnrolling?'':'good',3600);log(msg,'note',false)}
     break
   case 'armed':armed=e.value;break
   case 'direct':
     armed=false;busy=true;cancelPendingAck()
     {const line=t('ui.result.executing',{text:stripReviewSuffix(msg)})
      setMood('act',line)
      log(line,'note',false)}
     break
   case 'live_plan':responsePending=false;messagePart=null;break
   case 'binding':busy=true;target=e.name+' · '+e.pid;setMood('act',t('ui.result.connecting',{name:e.name}));break
   case 'exec_island':
     execIslandActive=!!e.active
     if(execIslandActive)closeQuickOverlay()
     if(!execIslandActive){islandMode={roi:false,burst:false,coach:false};if(!activeAlert)islandDrawerOpen=false}
     syncExecIsland()
     shape()
     break
   case 'island_mode':
     islandMode={roi:!!e.roi,burst:!!e.burst,coach:!!e.coach}
     syncExecIsland()
     break
   case 'schedules':
     schedules=Array.isArray(e.items)?e.items:[]
     syncExecIsland()
     shape()
     break
   case 'schedule_fired':
     activeAlert={item:e.item,needs_confirm:!!e.needs_confirm,message:e.message||''}
     islandDrawerOpen=false
     closeQuickOverlay()
     if(e.message)say(e.message,{priority:'high'})
     if(e.message)log(e.message,e.needs_confirm?'warn':'good')
     syncExecIsland()
     shape()
     break
   case 'goal_receipt':{
     const incoming=e.receipt&&typeof e.receipt==='object'?e.receipt:{}
     const prevIndex=goalReceipts.findIndex(r=>{
       if(incoming.run_id)return r.run_id===incoming.run_id
       if(incoming.schedule_id&&r.schedule_id===incoming.schedule_id)return true
       if(incoming.user_task_id&&!r.run_id&&r.user_task_id===incoming.user_task_id)return true
       return false
     })
     const merged=prevIndex>=0?Object.assign({},goalReceipts[prevIndex],incoming):Object.assign({},incoming)
     if(prevIndex>=0)goalReceipts.splice(prevIndex,1)
     goalReceipts.unshift(merged)
     if(goalReceipts.length>20)goalReceipts.length=20
     lastGoalReceipt=merged
     window.buddyGoalReceipt=merged
     window.buddyGoalReceipts=goalReceipts
     const parts=[]
     if(merged.user_task_id)parts.push(`task=${merged.user_task_id}`)
     if(merged.run_id)parts.push(`run=${merged.run_id}`)
     if(merged.session_id)parts.push(`session=${merged.session_id}`)
     if(merged.schedule_id)parts.push(`schedule=${merged.schedule_id}`)
     if(typeof merged.schedule_revision==='number')parts.push(`rev=${merged.schedule_revision}`)
     if(merged.status)parts.push(String(merged.status))
     if(typeof merged.enabled==='boolean')parts.push(merged.enabled?'enabled':'paused')
     const line=parts.join(' · ')
     if(line){
       log(line,'good')
       if($('island').hidden&&page!=='chat')notice(line,'good',4200)
     }
     break
   }
   case 'computer_bound':{
     busy=true;target=e.name+' · '+e.pid;cancelPendingAck()
     rawBinding=e.binding||'';formatRouteText()
     const bound=window.buddySpeechStyle?window.buddySpeechStyle.bound(e.name):{spoken:'',pill:t('speech.pill.acting_app',{app:e.name})}
     setMood('act',bound.pill)
     if(bound.spoken)say(bound.spoken,{priority:'normal',minGapMs:2800})
     transientLog(t('ui.result.locked',{name:e.name}))
     break
   }
   case 'preview_binding':
     rawBinding=e.binding||'';formatRouteText()
     break
   case 'focus_review':
     approval(msg,e.id,'focus_review',60000);cancelPendingAck()
     setMood('error',t('ui.result.focus_review'))
     say(window.buddySpeechStyle?window.buddySpeechStyle.focusReview():t('speech.focus_review'),{priority:'high'})
     log(msg,'warn')
     break
   case 'focus_review_ended':
     if(reviewId===e.id){approval();setMood('act',t('ui.result.continuing'))}
     break
   case 'safety_review':{
     const code=String(e.code||'')
     const secs=Number(e.timeout_secs)||10
     const label=String(e.purpose||msg||'')
     const prompt=code?`${label} [${code}]`:label
     approval(label,e.id,'safety_review',secs*1000,code);cancelPendingAck()
     setMood('error',prompt)
     log(prompt,'warn')
     break
   }
   case 'safety_review_ended':
     if(reviewId===e.id){approval();setMood(e.approved?'act':'',e.approved?t('ui.result.continuing'):'')}
     break
   case 'human_takeover_paused':
     takeoverPause={id:String(e.id||''),app:String(e.app||target.split(' · ')[0]||''),step:String(e.step||''),reason:String(e.reason||'')}
     execIslandActive=true
     islandDrawerOpen=false
     closeQuickOverlay();cancelPendingAck()
     if($('takeoverInput'))$('takeoverInput').value=''
     setMood('error',t('ui.pill.paused'))
     sound('pin-drop')
     log(msg||t('ui.takeover.title'),'warn')
     syncExecIsland();shape()
     break
   case 'human_takeover_resumed':
     if(!e.id||takeoverPause?.id===String(e.id))takeoverPause=null
     if(e.resumed){
       setMood('act',t('ui.result.continuing'))
       log(msg||t('ui.takeover.resumed'),'good')
     }
     syncExecIsland();shape()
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
     if(kind==='rtc'){startRing();setMood('think',t('ui.notice.dialing'));notice(t('ui.notice.dialing'),'',0)}
     if(kind==='file')notice(t('ui.notice.playback'),'',0)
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
       const greet=window.buddySpeechStyle?window.buddySpeechStyle.greeting(!!e.rtc):{spoken:e.rtc?'':t('speech.greet.local'),notice:e.rtc?t('speech.greet.rtc_notice'):t('speech.greet.local'),pill:t('speech.pill.listening')}
       setMood('listen',greet.pill,3200)
       if(greet.spoken&&kind!=='ptt')say(greet.spoken,{priority:'normal'})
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
   case 'request_consent':busy=false;cancelPendingAck();setMood('think',t('ui.pill.waiting_confirm'));say(window.buddySpeechStyle?window.buddySpeechStyle.consent(false):t('speech.consent.request'),{priority:'normal',minGapMs:2500});consent(e);break
   case 'draft_cleared':setMood('','');consent();break
   case 'local_limit':
     armed=false
     busy=false
     if(!localHint){
       log(t('ui.local_limit.log'),'note',false)
       if($('island').hidden&&page!=='chat')notice(t('ui.local_limit.notice'),'',3100)
     }
     localHint=true
     break
   case 'assistant':
     setMood('done',shortStep(msg,26),4000)
     say(msg,{priority:'high'})
     log(t('ui.result.reply_prefix',{msg}));break
   case 'working':{
     clearPartialPreview();closeQuickOverlay()
     busy=true;approval();$('clear').hidden=true;notice()
     if(e.undo){
       cancelPendingAck()
       setMood('act',t('ui.result.undoing'))
       break
     }
     const ackText=(typeof e.goal==='string'&&e.goal.trim())?e.goal.trim():lastUserText
     if(typeof e.goal==='string'&&e.goal.trim())lastUserText=ackText
     const ack=window.buddySpeechStyle?window.buddySpeechStyle.ack(ackText):{spoken:t('speech.ack.generic'),pill:t('speech.pill.working'),app:''}
     setMood('think',ack.pill)
     sayDelayedAck(ack.spoken,240,{minGapMs:2600,onSpoken:()=>window.buddySpeechStyle?.markAckSpoken?.(ack.app)})
     break
   }
   case 'task_queue':
     queuedTasks=Number(e.count)||0
     if(e.added){
       log(t('ui.queue.added',{pos:e.position,text:shortStep(e.added,30)}),'note',false)
       say(t('ui.queue.spoken'),{priority:'normal',minGapMs:2000})
     }else if(e.started){
       lastUserText=e.started
       log(t('ui.queue.started',{text:shortStep(e.started,30)}),'note',false)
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
     armed=false;localHint=false;takeoverPause=null;clearTransientLog()
     if(typeof e.can_undo==='boolean')canUndo=e.can_undo
     if(e.unbound){target='';rawBinding='';formatRouteText()}
     busy=false;approval(e.pending?msg:'',e.review_id)
     $('clear').hidden=!e.overlay
     if(e.pending){
       cancelPendingAck()
       setMood('think',t('ui.pill.waiting_confirm'))
       say(window.buddySpeechStyle?window.buddySpeechStyle.consent(true):t('speech.consent.plan'),{priority:'high'})
     }else{
        cancelPendingAck()
        const donePrefix=e.warning?t('ui.result.warn_prefix'):e.undone?t('ui.result.undone_prefix'):t('ui.result.done_prefix')
        setMood(e.warning?'error':'done',donePrefix+shortStep(msg,22),4600)
        say(msg,{priority:'high'})
        log(e.visual?t('ui.result.actions_log',{msg,n:e.actions}):msg,e.warning?'warn':(e.verified||e.undone)?'good':'')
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
     armed=false;takeoverPause=null;clearTransientLog()
     if(typeof e.can_undo==='boolean')canUndo=e.can_undo
     target='';rawBinding='';formatRouteText()
     busy=false;approval()
     setMood('error',t('ui.result.paused_prefix',{text:shortStep(msg,22)}),5200)
     say(msg,{priority:'high'})
     if(page!=='chat')notice(msg,'warn',6200)
     log(msg,'warn');break
   case 'ended':
     clearPartialPreview();clearTransientLog();stopRing();stopLocalSpeech();setMood('','')
     if(['mic','rtc','ptt'].includes(kind)&&listening)sound(kind==='rtc'?'call-end':'mic-off')
     if((kind==='file'||(kind==='rtc'&&!listening))&&!busy&&!localHint)notice()
     kind='';listening=muted=speaking=localSpeaking=responsePending=sampleOutput=false;resetOrb()
     clearTimeout(outputTimer);transcript?.remove();transcript=null;messagePart=null
     if(e.error){if(page!=='chat')notice(e.error,'warn',6800);log(e.error,'warn')}
     break
   case 'stopped':
     clearPartialPreview();clearTransientLog();stopRing();stopLocalSpeech();takeoverPause=null
     if(busy||pending||draft||responsePending)sound('mic-off')
     armed=false;localHint=false;consent();resetOrb()
     target='';rawBinding='';formatRouteText();busy=responsePending=false;approval();$('clear').hidden=true
     transcript?.remove();transcript=null
     {const status=(e.paused?t('ui.stop.paused'):t('ui.stop.stopped'))+(e.uncertain?t('ui.stop.uncertain'):'')
      const spokenStop=window.buddySpeechStyle?window.buddySpeechStyle.stopped(!!e.paused,!!e.uncertain):status
      setMood(e.uncertain?'error':'done',status,3000)
      if(!e.closing)say(spokenStop,{priority:'high'})
      if(e.uncertain)log(status,'warn')
      notice(status,e.uncertain?'warn':'',e.uncertain?6200:2400)}
     break
   case 'released':if(!e.ok)log(t('ui.released.unconfirmed'),'warn');break
   case 'backend':log(msg,'note');break
   case 'agent':target='';rawBinding=e.pid?t('ui.agent.bound_pid',{pid:e.pid}):t('ui.agent.unbound');formatRouteText();break
   case 'session':$('session').textContent=t('ui.session.label',{id:e.id});break
   case 'new_session':
     sound('pin-drop');armed=false;canUndo=false;takeoverPause=null;clearPartialPreview();clearTransientLog()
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
 if(!ready||(prefs.speech!=='codex'&&!localDecoder)){panel('chat');notice($('testFiles').hidden?t('ui.notice.voice_unavailable'):t('ui.notice.replay_no_mic'));return}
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
 $('conflict').textContent=t('ui.keys.preset_notice')
}
$('arm').onclick=()=>dispatch('arm_fixture')
$('computer').onclick=()=>computerChoice(!computer)
$('direct').onclick=()=>applySettings({direct:!prefs.direct,computer:false,call_control:false})
$('sounds').onclick=()=>applySettings({sounds:!prefs.sounds})
$('language').onchange=()=>applySettings({language:$('language').value})
$('speakerFocus').onchange=()=>applySettings({speaker_focus:$('speakerFocus').value})
$('enrollVoiceprint').onclick=()=>dispatch('enroll_voiceprint')
$('clearVoiceprint').onclick=()=>dispatch('clear_voiceprint')
for(const b of $('sources').children)b.onclick=()=>chooseRoute(b.dataset.route,true)
$('pickHelium').onclick=()=>selectRuntime(heliumAgent)
$('pickClaude').onclick=()=>selectRuntime('claude-code')
$('pickCodex').onclick=()=>selectRuntime('codex')
$('shareText').onchange=describeRoute
$('stop').onclick=()=>dispatch('stop')
$('execStop').onclick=()=>takeoverPause?sendTakeoverDecision(false):$('stop').click()
$('execMic').onclick=()=>$('mic').click()
$('composerVoice').onclick=()=>$('voice').click()
function sendTakeoverDecision(resume){
 if(!takeoverPause)return
 const id=takeoverPause.id
 const instruction=resume?($('takeoverInput')?.value||'').trim():''
 takeoverPause=null
 if($('takeoverInput'))$('takeoverInput').value=''
 dispatch('takeover_resume',{id,resume,instruction:instruction||null})
 syncExecIsland();shape()
}
$('takeoverResume').onclick=$('execResume').onclick=()=>sendTakeoverDecision(true)
$('takeoverStop').onclick=()=>sendTakeoverDecision(false)
$('takeoverInput').onkeydown=e=>{if(e.key==='Enter'&&!e.isComposing){e.preventDefault();sendTakeoverDecision(true)}}
$('execText').onclick=()=>{islandDrawerOpen=false;dispatch('expand_island')}
$('execDrawerBtn').onclick=$('islandTimerChip').onclick=()=>{islandDrawerOpen=!islandDrawerOpen;syncExecIsland();shape()}
$('restTimerChip').onclick=()=>{islandDrawerOpen=true;syncExecIsland();shape()}
$('islandAlertDismiss').onclick=()=>{
 const id=activeAlert?.item?.id
 const needsConfirm=!!activeAlert?.needs_confirm
 activeAlert=null
 if(id)dispatch(needsConfirm?'schedule_confirm':'schedule_dismiss',needsConfirm?{id,approve:false}:{id})
 syncExecIsland();shape()
}
$('islandAlertRun').onclick=()=>{
 const id=activeAlert?.item?.id
 activeAlert=null
 if(id)dispatch('schedule_confirm',{id,approve:true})
 syncExecIsland();shape()
}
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
 log(t('ui.help.text'),'note')
}
$('list').onclick=()=>{panel('chat');submit(t('ui.cmd.list'))}
function sendReview(approve){
 if(pending)dispatch(reviewKind,{id:reviewId,approve})
}
$('confirm').onclick=()=>sendReview(true)
$('cancel').onclick=()=>sendReview(false)
$('clear').onclick=()=>submit(t('ui.cmd.clear'))
$('send').onclick=()=>{const text=$('entry').value.trim();if(text){submit(text);$('entry').value='';$('entry').style.height=''}}
$('entry').oninput=e=>{e.target.style.height='auto';e.target.style.height=Math.min(72,e.target.scrollHeight)+'px'}
$('entry').onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing){e.preventDefault();$('send').click()}}
document.onkeydown=e=>{
 if(e.isComposing)return
 if(e.key==='Tab'&&!e.shiftKey&&!e.ctrlKey&&!e.altKey&&!e.metaKey&&takeoverPause&&document.activeElement!==$('takeoverInput')){e.preventDefault();sendTakeoverDecision(true);return}
 if(e.key==='Escape'){if(takeoverPause)sendTakeoverDecision(false);else if(!$('petMenu').hidden||quickOpen){closeQuickOverlay();shape()}else if(busy||pending||draft||responsePending)dispatch('stop');else panel()}
}
dispatch('ready')
