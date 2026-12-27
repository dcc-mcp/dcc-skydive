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
 break:'<path d="M5 10v4M10 5v14M15 8v8M20 10v4"/>',
 keyboard:'<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M6 9h.01M9 9h.01M12 9h.01M15 9h.01M18 9h.01M6 13h.01M9 13h6M18 13h.01"/>',
 bolt:'<path d="m13 2-8 11h6l-1 9 8-11h-6z"/>',
 target:'<circle cx="12" cy="12" r="8"/><circle cx="12" cy="12" r="3"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2"/>',
 list:'<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>',
 spark:'<path d="m12 3 1.7 5.3L19 10l-5.3 1.7L12 17l-1.7-5.3L5 10l5.3-1.7zM19 16l.7 2.3L22 19l-2.3.7L19 22l-.7-2.3L16 19l2.3-.7z"/>',
 computer:'<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 21h8M12 16v5"/>',
 server:'<rect x="3" y="4" width="18" height="6" rx="1"/><rect x="3" y="14" width="18" height="6" rx="1"/><path d="M7 7h.01M7 17h.01M11 7h7M11 17h7"/>',
 brain:'<path d="M9 4a3 3 0 0 0-3 3 3 3 0 0 0-2 5 3 3 0 0 0 2 5 3 3 0 0 0 5 2V5a3 3 0 0 0-2-1ZM15 4a3 3 0 0 1 3 3 3 3 0 0 1 2 5 3 3 0 0 1-2 5 3 3 0 0 1-5 2V5a3 3 0 0 1 2-1Z"/>',
 speed:'<path d="M4 17a8 8 0 1 1 16 0M12 13l4-4M5 20h14"/>',
 code:'<path d="m8 9-4 3 4 3m8-6 4 3-4 3m-3-9-2 12"/>',
 magic:'<path d="m15 4 1 3 3 1-3 1-1 3-1-3-3-1 3-1zM6 14l.8 2.2L9 17l-2.2.8L6 20l-.8-2.2L3 17l2.2-.8zM18 15l.5 1.5L20 17l-1.5.5L18 19l-.5-1.5L16 17l1.5-.5z"/>',
 help:'<circle cx="12" cy="12" r="9"/><path d="M9.7 9a2.4 2.4 0 1 1 4.2 1.6c-.9.9-1.9 1.1-1.9 2.4M12 17h.01"/>',
 exit:'<path d="M10 17l5-5-5-5M15 12H3M21 19V5a2 2 0 0 0-2-2h-4"/>',
 check:'<path d="m5 12 4 4L19 6"/>',
 play:'<path d="m8 5 11 7-11 7z"/>'
}
function icon(button,name){
 const svg=document.createElementNS('http://www.w3.org/2000/svg','svg')
 svg.setAttribute('viewBox','0 0 24 24');svg.setAttribute('aria-hidden','true')
 svg.innerHTML=icons[name];button.querySelector('svg')?.remove();button.prepend(svg)
}
document.querySelectorAll('[data-icon]').forEach(b=>{if(!b.textContent.trim())b.ariaLabel=b.title;icon(b,b.dataset.icon)})
const dispatch=(op,fields={})=>window.ipc.postMessage(JSON.stringify({op,...fields}))

let page='', kind='', ready=false, localDecoder=false, listening=false, muted=false, silent=true, exchange=''
let busy=false, pending=false, online=false, localOnly=false, speaking=false
let draft=null, localHint=false, reviewId=0
const heliumAgent='dcc-skydive-helium'
const speechName={local:'本机',codex:'Codex',helium:'原声'}
let prefs={speech:'local',media:'desktop',direct:true,computer:false,share_text:false,sounds:true,voice_output:false}, route='local', installed=false, armed=false, canArm=false
let computer=false
const buttonLabel=(id,text)=>{const node=$(id);const label=node?.querySelector('.button-label');if(label)label.textContent=text;else if(node)node.textContent=text}
function computerChoice(enabled){
 computer=enabled
 $('computer').setAttribute('aria-pressed',String(computer))
 buttonLabel('computer',computer?'电脑操作 · 开':'电脑操作')
 $('computerHint').textContent=computer?'语音开启时本机预读已限定窗口。收到指令后按需发送画面，自动操作键鼠。':'允许将指令和目标窗口画面发给所选模型，自动操作键鼠。'
 $('shareRow').hidden=route!=='local'||computer
 describeRoute()
}
const sound=name=>{if(prefs.sounds)window.playSkyDiveSound(name)}
function chooseRoute(next,selected=false){
 const previous=route
 route=next
 if(selected&&previous!==next){
   if(next==='codex')computerChoice(true)
   else if(previous==='codex'&&!prefs.computer)computerChoice(false)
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
 const description=route==='helium'?'把每句原声发给 Helium。停止词在本机识别。':route==='codex'?'语音发给 Codex，定稿交给下方运行器。':computer?'本机转写。仅发送定稿文字与目标窗口画面。':$('shareText').checked?'本机转写。复杂请求自动发送文字。':'本机转写。发送文字前先询问。'
 $('catalogStatus').textContent=runtime?.status==='checking'&&catalogRetries<6?'正在检测运行器…':invalid?'运行器未就绪，请刷新或切换。':description+(hel?' 首次使用会在 CueMesh 添加专用运行器。':'')
}
function applySettings(patch){
 dispatch('configure',{prefs:{...prefs,choice,...patch}})
}
function showArmed(){
 $('arm').hidden=!canArm||!prefs.direct
 buttonLabel('arm',armed?'下一条已授权':busy&&prefs.computer?'授权补充录音':'授权下一条')
 $('arm').setAttribute('aria-pressed',String(armed))
 $('arm').disabled=(busy&&!prefs.computer)||pending||!!kind
}
document.addEventListener('click',e=>{
 const button=e.target.closest('button')
 if(!button||button.disabled||['mic','speaker','voice','hangup','stop','call','sounds','editor'].includes(button.id))return
 sound(button.id==='cancel'||button.id==='dismiss'?'mic-off':'pin-drop')
},true)
let target='', limit=null, choice={}, catalog, requested='', hotkeys={}, messagePart=null
let responsePending=false, noticeTimer, approvalTimer, outputTimer, transcript, following=true
let previousShape='', scheduled=false
const logs=[], notices=[]
const pages={chat:'DCC SkyDive',settings:'设置',modelsPanel:'运行器和模型',keysPanel:'快捷键'}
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

function panel(next=''){
 clearTimeout(catalogTimer)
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
function log(text,style='',notify=true){
 if(!text)return
 $('intro').hidden=true
 const el=document.createElement('div')
 el.className='bubble '+style;el.textContent=text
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
let sampleOutput=false
function updatePhase(){
 const enabled=['mic','rtc','ptt','sample'].includes(kind)
 $('island').hidden=!enabled
 if(!enabled)return
 let state='listen',text=kind==='ptt'?'按住说话':kind==='rtc'?'Codex 通话':localOnly?'仅本机 · 在听':prefs.speech==='helium'?'Helium 原声':'本机在听'
 if(!listening){state='process';text=kind==='rtc'?'正在连接':'准备语音'}
 else if(speaking&&!silent){state='speak';text=kind==='sample'?'样本播放':'正在说话'}
 else if(kind==='sample'){text=sampleOutput?(silent?'样本已静音':'样本停顿'):'样本输入'}
 else if(pending&&typeof reviewId==='string'){state='mute';text='等待核对'}
 else if(busy||responsePending){state='process';text='正在处理'}
 else if(muted){state='mute';text='麦克风已静音'}
 else if(pending||draft)text='等待确认'
 else if(localOnly&&localHint)text='仅支持本机指令'
 $('island').dataset.state=state
 if($('phase').textContent!==text)$('phase').textContent=text
}
function refresh(){
 updatePhase()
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
 $('picker').disabled=$('configure').disabled=$('direct').disabled=$('sounds').disabled=blocked||!!kind
 $('editor').disabled=blocked
 $('confirm').disabled=$('cancel').disabled=!pending||busy
 $('device').disabled=!!kind
 $('call').disabled=blocked||!!kind||!online||!ready
 $('interrupt').disabled=kind!=='rtc'||!listening
 $('limit').disabled=blocked||!target||!!limit
 $('scope').textContent=limit?'仅此窗口 · PID '+limit[0]+' / HWND '+limit[1]:target||'自动定位应用，修改前会核对目标。'
 $('route').hidden=!$('route').textContent||!['chat','settings'].includes(page)
 const brain=choice.agent===heliumAgent?'Helium '+choice.effort:(choice.model||choice.agent||'codex')
 $('picker').textContent=speechName[prefs.speech]+' → '+brain
 $('picker').ariaLabel='语音与执行设置'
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
 if(!listening||$('island').hidden||!Number.isFinite(e.value))return
 if(e.output){
   if(silent||e.value<=.003)return
   if(!speaking){resetOrb();speaking=true;updatePhase()}
   clearTimeout(outputTimer)
   outputTimer=setTimeout(()=>{speaking=false;updatePhase()},148)
 }else if(muted||speaking||busy||responsePending||pending||draft||sampleOutput)return
 meter.at=performance.now()
 meter.target=Math.min(1,Math.log1p(Math.max(0,e.value-.003)*50)/2.5)
 if(!meter.frame){meter.previous=meter.at-16;meter.frame=requestAnimationFrame(drawOrb)}
}
let catalogTimer,catalogRetries=0
function requestCatalog(agent){
 clearTimeout(catalogTimer)
 catalogRetries=0
 requested=agent;catalog=null
 $('done').disabled=true;$('catalogStatus').textContent='正在读取运行器和模型…'
 $('models').hidden=true
 dispatch('catalog',{agent})
}
function renderCatalog(e){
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
 const effortLabels={none:'不思考 · 最快',minimal:'极低推理',low:'低推理 · 推荐',medium:'平衡',high:'深度推理',xhigh:'更深推理',max:'最大推理',ultra:'极限推理'}
 options($('effort'),(e.efforts||[]).map(item=>{
   const value=typeof item==='string'?item:item.value
   return typeof item==='string'?{value,label:effortLabels[value]||value}:{...item,label:effortLabels[value]||item.label||value}
 }),e.choice.effort,hel?'':'默认推理力度')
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
     break
   case 'live.reply.done':
     messagePart?.remove();messagePart=null;responsePending=false
     if(v.cancelled){window.resetAgentStream?.();break}
     log((v.failed?'回复失败 · ':'模型回复 · ')+(v.text||'未收到正文'),v.failed?'warn':'')
     setTimeout(()=>{if(!responsePending)window.resetAgentStream?.()},1200)
     break
   case 'live.transcript.rejected':responsePending=false;window.resetAgentStream?.();notice('转写未获接收，请检查会话','warn');break
   case 'live.interrupted':messagePart=null;responsePending=false;window.resetAgentStream?.();break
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
 const agentStreamOps=['live','starting','partial','user','result','status','rtc_caption','working','ended','error','warning','lost','plan_failed','stopped']
 window.receive=e=>{
  if(agentStreamOps.includes(e.op))window.dispatchAgentStream?.(e)
 if(e.op==='rtc_caption'){showLiveCaption(e.text);return}
 if(e.op.startsWith('rtc_')){window.skyDivePeer(e);return}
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
     if(navigator.platform.startsWith('Mac'))buttonLabel('preset','填入 F13–F20 组合')
     online=e.online;ready=e.inputs.length>0;localDecoder=e.available;exchange=e.exchange||''
     choice=e.choice;localOnly=e.localOnly;limit=e.only;hotkeys=e.hotkeys
     prefs=e.prefs;installed=e.heliumInstalled;canArm=e.canArm
     $('device').add(new Option(e.inputs.length?'系统默认输入':'没有可用输入',''))
     for(const name of e.inputs)$('device').add(new Option(name,name))
     $('testFiles').hidden=!e.files.length
     e.files.forEach((name,index)=>{
       const btn=document.createElement('button')
       btn.className='icon-label';btn.dataset.icon='play';btn.title='回放 '+name.replace(/\.wav$/i,'');btn.innerHTML='<span class="button-label">录音 · '+name.replace(/\.wav$/i,'')+'</span>';icon(btn,'play')
       btn.onclick=()=>dispatch('file',{index})
       $('recordings').append(btn)
     })
     if(e.files.length===1){
       const btn=document.createElement('button')
       btn.className='icon-label';btn.dataset.icon='play';btn.title='试听本地样本';btn.innerHTML='<span class="button-label">试听本地样本</span>';icon(btn,'play')
       btn.onclick=()=>{panel();dispatch('playback',{index:0})}
       $('recordings').append(btn)
     }
     if(e.files.length===1&&!localOnly){
       const btn=document.createElement('button')
       btn.className='icon-label';btn.dataset.icon='call';btn.title='用样本测试 Codex 通话';btn.innerHTML='<span class="button-label">测试 Codex 通话</span>';icon(btn,'call')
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
     silent=!prefs.voice_output
     icon($('speaker'),silent?'silent':'volume')
     if(changed&&prefs.sounds)sound('mic-on')
     if(page==='modelsPanel'){panel('chat');notice('语音与执行设置已更新')}
     break
   }
   case 'armed':armed=e.value;break
   case 'direct':armed=false;busy=true;log('正在执行 · '+(msg.split(' · 请在')[0]||''),'note',false);break
   case 'live_plan':responsePending=false;messagePart=null;break
   case 'binding':busy=true;target=e.name+' · '+e.pid;break
   case 'computer_bound':
     busy=true;target=e.name+' · '+e.pid
     $('route').textContent=e.binding;$('route').title=e.binding
     log('仅操作 '+target,'note',false)
     break
   case 'preview_binding':
     $('route').textContent=e.binding;$('route').title=e.binding
     break
   case 'focus_review':
     approval(msg,e.id)
     log(msg,'warn')
     break
   case 'focus_review_ended':
     if(reviewId===e.id)approval()
     break
   case 'computer_status':
     if(page==='chat')log(msg,'note',false)
     else notice(msg,'',3600)
     break
   case 'bound':$('route').textContent=e.binding;$('route').title=e.binding;break
   case 'starting':
     kind=e.kind;listening=muted=speaking=sampleOutput=false;resetOrb()
     if(kind==='file')notice('正在回放测试录音…','',0)
     if(kind==='rtc'&&page==='settings')panel()
     break
   case 'listening':listening=true;if(!e.sample)sound(e.rtc?'call-connect':'mic-on');break
   case 'sample_output':sampleOutput=true;resetOrb();break
   case 'mute':if(muted!==e.muted)sound(e.muted?'mic-off':'mic-on');muted=e.muted;if(!speaking)resetOrb();break
   case 'output':if(silent!==e.muted)sound(e.muted?'speaker-off':'speaker-on');silent=e.muted;if(silent&&speaking)resetOrb();break
   case 'partial':
     if(draft||localOnly&&localHint&&page!=='chat')break
     if(page==='chat'){
        if(!transcript)transcript=log(' ','note',false)
        transcript.textContent=e.text
     }else if(!pending&&!busy)notice(e.text,'',2400)
     break
   case 'user':
     transcript?.remove();transcript=null
     following=true;log(e.text,'mine',false);notice()
     break
   case 'request_consent':busy=false;consent(e);break
   case 'draft_cleared':consent();break
   case 'local_limit':
     armed=false
     busy=false
     if(!localHint){
       log('仅限本机。这条指令超出本机能力，未发送或执行。','note',false)
       if($('island').hidden&&page!=='chat')notice('仅支持本机指令，未执行','',3100)
     }
     localHint=true
     break
   case 'assistant':log('模型回复 · '+msg);break
   case 'working':busy=true;approval();$('clear').hidden=true;notice();break
   case 'status':if(page!=='chat'||!busy)notice(msg);else log(msg,'note',false);break
   case 'quiet':responsePending=false;resetOrb();notice(msg);break
   case 'result':
     armed=false;localHint=false
     if(e.unbound){target='';$('route').textContent=''}
     busy=false;approval(e.pending?msg:'',e.review_id)
     $('clear').hidden=!e.overlay
     if(!e.pending){
        log(e.visual?msg+' · '+e.actions+' 次操作':msg,e.warning?'warn':e.verified?'good':'')
        if(page!=='chat'||e.overlay)notice(msg,e.warning?'warn':e.verified?'good':'',e.overlay?0:4800)
        else notice()
     }
     break
   case 'lost':case 'warning':
     notice(msg,'warn',6400);log(msg,'warn')
     if(page==='modelsPanel')$('catalogStatus').textContent=msg
     break
   case 'plan_failed':
     armed=false
     target='';$('route').textContent=''
     busy=false;approval();notice(msg,'warn',6200);log(msg,'warn');break
   case 'ended':
     if(['mic','rtc','ptt'].includes(kind)&&listening)sound(kind==='rtc'?'call-end':'mic-off')
     if(kind==='file'&&!busy&&!localHint)notice()
     kind='';listening=muted=speaking=responsePending=sampleOutput=false;resetOrb()
     clearTimeout(outputTimer);transcript?.remove();transcript=null;messagePart=null
     if(e.error){notice(e.error,'warn',6800);log(e.error,'warn')}
     break
   case 'stopped':
     if(busy||pending||draft||responsePending)sound('mic-off')
     armed=false;localHint=false;consent();resetOrb()
     target='';busy=responsePending=false;approval();$('route').textContent='';$('clear').hidden=true
     transcript?.remove();transcript=null
     {const status=(e.paused?'已暂停后续操作':'已停止后续操作')+(e.uncertain?'，已发出的操作待核实':'')
      if(e.uncertain)log(status,'warn')
      notice(status,e.uncertain?'warn':'',e.uncertain?6200:2400)}
     break
   case 'released':if(!e.ok)log('窗口授权释放未获确认，请核对','warn');break
   case 'backend':log(msg,'note');break
   case 'agent':target='';$('route').textContent=e.pid?'CueMesh · DCC 进程 '+e.pid:'CueMesh · 未绑定应用';break
   case 'session':$('session').textContent='会话 '+e.id;break
   case 'new_session':
     sound('pin-drop');armed=false
     localHint=false;consent()
     for(const item of logs)item.remove()
     logs.length=notices.length=0;messagePart=null;limit=e.only||null
     $('session').textContent='';$('intro').hidden=false;$('entry').value=''
     panel('chat');notice();break
   case 'live':live(e);break
 }
 refresh()
}
$('pet').onpointerdown=e=>{if(e.button===0)dispatch('drag')}
document.oncontextmenu=e=>{e.preventDefault();if(e.target.closest('#pet,#tools'))panel('settings')}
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
$('picker').onclick=$('configure').onclick=()=>panel('modelsPanel')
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
$('pickHelium').onclick=()=>requestCatalog(heliumAgent)
$('pickClaude').onclick=()=>requestCatalog('claude-code')
$('pickCodex').onclick=()=>requestCatalog('codex')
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
$('runtime').onchange=()=>requestCatalog($('runtime').value)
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
document.onkeydown=e=>{if(e.key==='Escape'&&!e.isComposing){if(busy||pending||draft||responsePending)dispatch('stop');else panel()}}
dispatch('ready')
