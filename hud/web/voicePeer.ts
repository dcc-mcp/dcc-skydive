import { dialVoiceCall, type VoiceDial, type PeerConnectionLike } from './desktop/peer'
import { EchoGate, PcmPlayoutPlanner, applyFadeIn } from './audioBuffer'
import { ResponseGate, mediaReady } from './responseGate'

type Command = { op:string; id:number; sdp?:string; data?:string; muted?:boolean; silent?:boolean; interrupt?:boolean; video?:boolean }
type Call = {
  id:number; context:AudioContext; transmit:MediaStreamAudioDestinationNode;
  dial?:VoiceDial; pc?:RTCPeerConnection; output:GainNode; analyser:AnalyserNode;
  incoming?:MediaStreamAudioSourceNode; active:boolean; muted:boolean; playback:ResponseGate;
  speakerOff:boolean; connected:boolean; channel:boolean; admitted:boolean;
  planner:PcmPlayoutPlanner; echo:EchoGate; scheduled:Set<AudioBufferSourceNode>; frame:number;
  sink?:HTMLAudioElement; stats?:number; statsTicks:number;
  videoCanvas?:HTMLCanvasElement; videoCtx?:CanvasRenderingContext2D|null; videoStream?:MediaStream;
  videoFramesSent:number;
}
let current:Call|undefined

function report(call:Call,state:string,sdp?:string) {
  if(current===call && call.active) window.ipc.postMessage(JSON.stringify({op:'rtc_event',id:call.id,state,sdp}))
}
function reportMetrics(call:Call,metrics:Record<string,number>) {
  if(current===call && call.active) window.ipc.postMessage(JSON.stringify({op:'rtc_metrics',id:call.id,metrics}))
}
function clearFrames(call:Call) {
  call.scheduled.forEach(node=>{try{node.stop()}catch{}node.disconnect()})
  call.scheduled.clear()
  call.planner.reset()
}
function close(call:Call) {
  if(!call.active)return
  call.active=false
  if(current===call)current=undefined
  cancelAnimationFrame(call.frame)
  clearInterval(call.stats)
  clearFrames(call)
  call.echo.reset()
  if(typeof window!=='undefined')window.stopBuddyRing?.()
  call.dial?.close()
  call.pc?.close()
  call.transmit.stream.getTracks().forEach(track=>track.stop())
  call.videoStream?.getTracks().forEach(track=>track.stop())
  call.videoStream=undefined
  call.videoCanvas=undefined
  call.videoCtx=undefined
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
    const audible=mediaReady(call)&&!call.speakerOff&&!call.playback.quiet&&value>.003
    call.echo.noteOutput(value,performance.now(),audible)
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
  c.output.gain.value=(c.speakerOff||c.playback.quiet||!mediaReady(c))?0:1
}
export function readSelectedPairRttMs(stats: {
  forEach: (cb: (item: Record<string, unknown>) => void) => void
}): number {
  let selectedPairId=''
  const pairs=new Map<string,{currentRoundTripTime?:unknown}>()
  stats.forEach(item=>{
    if(item.type==='transport'&&typeof item.selectedCandidatePairId==='string'){
      selectedPairId=item.selectedCandidatePairId
    }else if(item.type==='candidate-pair'&&typeof item.id==='string'){
      pairs.set(item.id,item)
    }
  })
  const selectedPair=selectedPairId?pairs.get(selectedPairId):undefined
  return selectedPair?.currentRoundTripTime!=null
    ? Math.round(Number(selectedPair.currentRoundTripTime)*1000)
    : 0
}

function ready(c:Call){
  if(c.connected||!c.active||!c.channel||c.pc?.connectionState!=='connected')return
  c.connected=true
  let gotPackets=false,hasEnergy=false,sentVideo=false
  c.stats=window.setInterval(async()=>{
    if(!c.active||!c.pc)return
    c.statsTicks+=1
    try{
      const stats=await c.pc.getStats()
      let rxPackets=0,rxLost=0,jitterMs=0,energy=0,txPackets=0,txVideoPackets=0,txVideoFrames=0
      stats.forEach(item=>{
        if(item.type==='inbound-rtp'&&item.kind==='audio'){
          rxPackets=Number(item.packetsReceived||0)
          rxLost=Number(item.packetsLost||0)
          jitterMs=Math.round(Number(item.jitter||0)*1000)
          energy=Number(item.totalAudioEnergy||0)
          if(rxPackets>0&&!gotPackets){gotPackets=true;report(c,'rtp')}
          if(energy>.000001&&!hasEnergy){hasEnergy=true;report(c,'energy')}
        }else if(item.type==='outbound-rtp'&&item.kind==='audio'){
          txPackets=Number(item.packetsSent||0)
        }else if(item.type==='outbound-rtp'&&item.kind==='video'){
          txVideoPackets=Number(item.packetsSent||0)
          txVideoFrames=Number(item.framesEncoded||0)
          if(txVideoPackets>0&&!sentVideo){sentVideo=true;report(c,'video_rtp')}
        }
      })
      const rttMs=readSelectedPairRttMs(stats as unknown as {forEach:(cb:(item:Record<string,unknown>)=>void)=>void})
      if(c.statsTicks%6===0){
        reportMetrics(c,{
          tx_packets:txPackets,
          tx_video_packets:txVideoPackets,
          tx_video_frames:txVideoFrames,
          rx_packets:rxPackets,
          rx_lost:rxLost,
          jitter_ms:jitterMs,
          rtt_ms:rttMs,
          underruns:c.planner.underruns,
          backlog_drops:c.planner.backlogDrops,
          drift_trims:c.planner.driftTrims,
          ducked_frames:c.echo.duckedFrames,
          barge_in_frames:c.echo.bargeInFrames,
          scheduled_frames:c.planner.scheduledFrames,
        })
      }
    }catch{/* Diagnostics cannot change media state. */}
  },800)
  applyOutput(c)
  report(c,'connected')
}
async function open(id:number,silent:boolean,enableVideo:boolean){
  if(current)close(current)
  const ctx=new AudioContext({latencyHint:'interactive',sampleRate:48000})
  const c:Call={id,context:ctx,transmit:ctx.createMediaStreamDestination(),output:ctx.createGain(),
    analyser:ctx.createAnalyser(),active:true,muted:false,playback:new ResponseGate(),speakerOff:silent,connected:false,
    channel:false,admitted:false,planner:new PcmPlayoutPlanner(),echo:new EchoGate(),frame:0,scheduled:new Set(),statsTicks:0,
    videoFramesSent:0}
  current=c
  c.output.gain.value=0
  c.analyser.fftSize=1024
  c.output.connect(c.analyser).connect(ctx.destination)
  if(enableVideo&&typeof document!=='undefined'){
    try{
      const canvas=document.createElement('canvas')
      canvas.width=836
      canvas.height=540
      const vctx=canvas.getContext('2d')
      if(vctx){
        vctx.fillStyle='#0e1116'
        vctx.fillRect(0,0,canvas.width,canvas.height)
      }
      if(typeof canvas.captureStream==='function'){
        c.videoCanvas=canvas
        c.videoCtx=vctx
        c.videoStream=canvas.captureStream(2)
      }
    }catch{/* Video track is best-effort; audio still proceeds cleanly. */}
  }
  try{
    void ctx.resume().catch(()=>report(c,'autoplay'))
    // Inject a silent local track. Rust opens the selected microphone only once
    // CueMesh has verified the call and the media/data channels are connected.
    const dial=await dialVoiceCall({
      getUserMedia:async()=>c.transmit.stream,
      createPeerConnection:config=>{
        c.pc=new RTCPeerConnection(config)
        const vtrack=c.videoStream?.getVideoTracks()[0]
        if(vtrack&&c.videoStream){
          c.pc.addTrack(vtrack,c.videoStream)
        }
        return c.pc as unknown as PeerConnectionLike
      }
    },{
      iceGatheringTimeoutMs:500,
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
        else if(state==='failed'||state==='closed'){
          c.connected=c.admitted=false
          if(c.active&&current===c&&typeof window!=='undefined')window.stopBuddyRing?.()
          applyOutput(c)
          clearFrames(c)
          report(c,'disconnected')
        }
      },
      onEventsChannelOpen:()=>{c.channel=true;ready(c)},
      onRealtimeEvent:event=>{
        if(event.type==='input_audio_buffer.speech_started')report(c,'speech_started')
        if(event.type==='input_audio_buffer.speech_stopped')report(c,'speech_stopped')
        if(event.type==='input_audio_buffer.committed')report(c,'audio_committed')
        if(event.type==='session.created'||event.type==='session.updated'){
          const session=event.session as {audio?:{input?:{turn_detection?:{type?:string}}}}|undefined
          const kind=session?.audio?.input?.turn_detection?.type
          if(kind==='server_vad'||kind==='semantic_vad')report(c,kind)
        }
        const outcome=c.playback.receive(event)
        if(outcome==='admit')applyOutput(c)
        else if(outcome)report(c,outcome)
        if(event.type==='conversation.item.input_audio_transcription.completed')report(c,'transcribed')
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
  if(!mediaReady(c)||c.muted||data.length!==2560)return
  const raw=atob(data)
  const buffer=c.context.createBuffer(1,960,48000)
  const pcm=buffer.getChannelData(0)
  let sumSq=0
  for(let i=0;i<960;i++){
    const v=raw.charCodeAt(i*2)|(raw.charCodeAt(i*2+1)<<8)
    const sample=((v<<16)>>16)/32768
    pcm[i]=sample
    sumSq+=sample*sample
  }
  const micRms=Math.sqrt(sumSq/960)
  const gain=c.echo.gain(micRms,performance.now())
  const effectiveRms=micRms*gain
  let slot=c.planner.schedule(c.context.currentTime,effectiveRms)
  if(slot.backlog){
    clearFrames(c)
    slot=c.planner.schedule(c.context.currentTime,effectiveRms)
    if(slot.backlog||slot.skip)return
    report(c,'backlog_recovered')
  }
  if(slot.skip)return
  if(gain<1){
    for(let i=0;i<960;i++)pcm[i]*=gain
  }
  if(slot.fadeIn)applyFadeIn(pcm)
  const node=c.context.createBufferSource()
  node.buffer=buffer
  node.connect(c.transmit)
  c.scheduled.add(node)
  node.onended=()=>{c.scheduled.delete(node);node.disconnect()}
  node.start(slot.start)
}
function feedVideoFrame(c:Call,data:string){
  if(!c.active||!c.videoCanvas||!c.videoCtx)return
  const img=new Image()
  img.onload=()=>{
    if(!c.active||!c.videoCanvas||!c.videoCtx)return
    c.videoCtx.drawImage(img,0,0,c.videoCanvas.width,c.videoCanvas.height)
    c.videoFramesSent+=1
  }
  img.src=`data:image/jpeg;base64,${data}`
}
export function handleVoicePeer(e:Command){
  if(e.op==='rtc_open'){
    void open(e.id,!!e.silent,!!e.video).catch(()=>window.ipc.postMessage(JSON.stringify({op:'rtc_event',id:e.id,state:'unsupported'})))
    return
  }
  const c=current
  if(!c||c.id!==e.id||!c.active)return
  switch(e.op){
    case 'rtc_admit':
      if(c.connected){c.admitted=true;applyOutput(c)}
      break
    case 'rtc_answer':
      if(c.dial&&e.sdp)void c.dial.applyAnswer(e.sdp).catch(()=>report(c,'invalid_answer'))
      break
    case 'rtc_frame':if(e.data)feed(c,e.data);break
    case 'rtc_video_frame':if(e.data)feedVideoFrame(c,e.data);break
    case 'rtc_mute':
      c.muted=!!e.muted
      if(c.muted)clearFrames(c)
      c.dial?.setMuted(c.muted);break
    case 'rtc_output':c.speakerOff=!!e.silent;applyOutput(c);break
    case 'rtc_quiet': {
      const cancel=c.playback.stop(e.interrupt===true)
      applyOutput(c)
      if(cancel)report(c,c.dial?.sendEvent(cancel)?'cancel_sent':'cancel_unsent')
      else if(e.interrupt)report(c,'cancel_idle')
      break
    }
    case 'rtc_close':close(c);break
  }
}
