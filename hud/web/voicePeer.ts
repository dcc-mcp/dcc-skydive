import { dialVoiceCall, type VoiceDial, type PeerConnectionLike } from './desktop/peer'

type Command = { op:string; id:number; sdp?:string; data?:string; muted?:boolean; silent?:boolean }
type Call = {
  id:number; context:AudioContext; transmit:MediaStreamAudioDestinationNode;
  dial?:VoiceDial; pc?:RTCPeerConnection; output:GainNode; analyser:AnalyserNode;
  incoming?:MediaStreamAudioSourceNode; active:boolean; muted:boolean; quiet:boolean;
  speakerOff:boolean; connected:boolean; channel:boolean; heardNew:boolean;
  endsAt:number; scheduled:Set<AudioBufferSourceNode>; frame:number; previousResponse?:string
  sink?:HTMLAudioElement; stats?:number
}
let current:Call|undefined

function report(call:Call,state:string,sdp?:string) {
  if(current===call && call.active) window.ipc.postMessage(JSON.stringify({op:'rtc_event',id:call.id,state,sdp}))
}
function clearFrames(call:Call) {
  call.scheduled.forEach(node=>{try{node.stop()}catch{}node.disconnect()})
  call.scheduled.clear()
  call.endsAt=0
}
function close(call:Call) {
  if(!call.active)return
  call.active=false
  if(current===call)current=undefined
  cancelAnimationFrame(call.frame)
  clearInterval(call.stats)
  clearFrames(call)
  call.dial?.close()
  call.pc?.close()
  call.transmit.stream.getTracks().forEach(track=>track.stop())
  call.incoming?.disconnect()
  if(call.sink){call.sink.pause();call.sink.srcObject=null}
  void call.context.close().catch(()=>{})
}

function outputLevel(call:Call) {
  const samples=new Float32Array(call.analyser.fftSize)
  let wasAudible=false
  function poll() {
    if(!call.active)return
    call.analyser.getFloatTimeDomainData(samples)
    let sum=0
    for (const sample of samples)sum+=sample*sample
    const value=Math.sqrt(sum/samples.length)
    const audible=call.connected&&!call.speakerOff&&!call.quiet&&value>.003
    if(audible){
      if(!wasAudible)report(call,'output')
      window.receive({op:'level',value,output:true})
    }
    wasAudible=audible
    call.frame=requestAnimationFrame(poll)
  }
  poll()
}
function applyOutput(c:Call) {
  c.output.gain.value=(c.speakerOff||c.quiet||!c.connected)?0:1
}
function ready(c:Call){
  if(c.connected||!c.active||!c.channel||c.pc?.connectionState!=='connected')return
  c.connected=true
  let gotPackets=false,hasEnergy=false
  c.stats=window.setInterval(async()=>{
    if(!c.active||!c.pc)return
    try{
      const stats=await c.pc.getStats()
      stats.forEach(item=>{
        if(item.type!=='inbound-rtp'||item.kind!=='audio')return
        if(item.packetsReceived>0&&!gotPackets){gotPackets=true;report(c,'rtp')}
        if(item.totalAudioEnergy>.000001&&!hasEnergy){hasEnergy=true;report(c,'energy')}
      })
    }catch{/* Diagnostics cannot change media state. */}
  },800)
  applyOutput(c)
  report(c,'connected')
}
async function open(id:number,silent:boolean){
  if(current)close(current)
  const ctx=new AudioContext({latencyHint:'interactive',sampleRate:48000})
  const c:Call={id,context:ctx,transmit:ctx.createMediaStreamDestination(),output:ctx.createGain(),
    analyser:ctx.createAnalyser(),active:true,muted:false,quiet:false,speakerOff:silent,connected:false,
    channel:false,heardNew:false,endsAt:0,frame:0,scheduled:new Set()}
  current=c
  c.output.gain.value=0
  c.analyser.fftSize=1024
  c.output.connect(c.analyser).connect(ctx.destination)
  try{
    void ctx.resume().catch(()=>report(c,'autoplay'))
    // Inject a silent local track. Rust opens the selected microphone only once
    // CueMesh has verified the call and the media/data channels are connected.
    const dial=await dialVoiceCall({
      getUserMedia:async()=>c.transmit.stream,
      createPeerConnection:config=>{
        c.pc=new RTCPeerConnection(config)
        return c.pc as unknown as PeerConnectionLike
      }
    },{
      onRemoteTrack:track=>{
        if(!c.active||track.kind!=='audio')return
        c.incoming?.disconnect()
        const stream=new MediaStream([track as MediaStreamTrack])
        // A muted element keeps Chromium's remote stream renderer pulling
        // frames. Web Audio remains the sole audible path and meter.
        const sink=c.sink??new Audio()
        c.sink=sink;sink.muted=true;sink.srcObject=stream
        void sink.play().catch(()=>report(c,'renderer_blocked'))
        c.incoming=ctx.createMediaStreamSource(stream)
        c.incoming.connect(c.output)
        report(c,'track')
      },
      onConnectionState:state=>{
        if(state==='connected')ready(c)
        else if(state==='failed'||state==='closed')report(c,'disconnected')
      },
      onEventsChannelOpen:()=>{c.channel=true;ready(c)},
      onRealtimeEvent:event=>{
        if(event.type==='input_audio_buffer.speech_started')c.heardNew=true
        if(event.type==='response.created'){
          const rid=(event.response as {id?:string}|undefined)?.id
          if(rid&&rid!==c.previousResponse&&(!c.quiet||c.heardNew)){
            c.previousResponse=rid;c.quiet=false;c.heardNew=false;applyOutput(c)
          }
        }
        if(event.type==='conversation.item.input_audio_transcription.completed')report(c,'transcribed')
        if(event.type==='error')report(c,'provider_error')
      }
    })
    if(!c.active){dial.close();return}
    c.dial=dial
    outputLevel(c)
    report(c,'offer',dial.offerSdp)
  }catch{report(c,'unsupported');close(c)}
}

// A 20-ms PCM frame stays in process. The WebView receives neither the CueMesh
// credential nor permission to open devices or choose an execution target.
function feed(c:Call,data:string){
  if(!c.active||!c.connected||c.muted||data.length!==2560)return
  const now=c.context.currentTime
  if(c.endsAt>now+.24){report(c,'backlog');return}
  const raw=atob(data)
  const buffer=c.context.createBuffer(1,960,48000)
  const pcm=buffer.getChannelData(0)
  for(let i=0;i<960;i++){
    const v=raw.charCodeAt(i*2)|(raw.charCodeAt(i*2+1)<<8)
    pcm[i]=((v<<16)>>16)/32768
  }
  const node=c.context.createBufferSource()
  node.buffer=buffer
  node.connect(c.transmit)
  c.scheduled.add(node)
  node.onended=()=>{c.scheduled.delete(node);node.disconnect()}
  const start=Math.max(c.endsAt,now+.012)
  node.start(start);c.endsAt=start+.020
}
export function handleVoicePeer(e:Command){
  if(e.op==='rtc_open'){
    void open(e.id,!!e.silent).catch(()=>window.ipc.postMessage(JSON.stringify({op:'rtc_event',id:e.id,state:'unsupported'})))
    return
  }
  const c=current
  if(!c||c.id!==e.id||!c.active)return
  switch(e.op){
    case 'rtc_answer':
      if(c.dial&&e.sdp)void c.dial.applyAnswer(e.sdp).catch(()=>report(c,'invalid_answer'))
      break
    case 'rtc_frame':if(e.data)feed(c,e.data);break
    case 'rtc_mute':
      c.muted=!!e.muted
      if(c.muted)clearFrames(c)
      c.dial?.setMuted(c.muted);break
    case 'rtc_output':c.speakerOff=!!e.silent;applyOutput(c);break
    case 'rtc_quiet':
      c.quiet=true;c.heardNew=false;applyOutput(c)
      c.dial?.sendEvent({type:'response.cancel'});break
    case 'rtc_close':close(c);break
  }
}
