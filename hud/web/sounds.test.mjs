import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { transformSync } from 'esbuild'

// Exercise the actual pinned Desktop scheduler without an OS playback device.
const source = readFileSync(new URL('./desktop/uiSounds.ts', import.meta.url), 'utf8')
const {code} = transformSync(source, {loader:'ts', format:'esm'})
const {playUiSound, setUiSoundsEnabled} = await import('data:text/javascript;base64,'+Buffer.from(code).toString('base64'))
const dialSource = readFileSync(new URL('./dialTone.ts', import.meta.url), 'utf8')
const {code: dialCode} = transformSync(dialSource, {loader:'ts', format:'esm'})
const {startDialTone, stopDialTone, playConnectedChime} = await import('data:text/javascript;base64,'+Buffer.from(dialCode).toString('base64'))

test('button sounds respect mute, share a context and have bounded envelopes', () => {
  let contexts=0, setting, activeCtx
  const events=[]
  const param=values=>({
    setValueAtTime:(v,t)=>values.push([v,t]),
    exponentialRampToValueAtTime:(v,t)=>values.push([v,t])
  })
  globalThis.window={localStorage:{
    getItem:()=>setting,
    setItem:(_,value)=>{setting=value}
  }}
  globalThis.AudioContext=class {
    currentTime=10
    state='running'
    destination={}
    constructor(){contexts++;activeCtx=this}
    createOscillator(){
      const note={gain:[],frequency:[]}
      events.push(note)
      return {frequency:param(note.frequency),connect(){},start(t){note.start=t},stop(t){note.stop=t}}
    }
    createGain(){return {gain:param(events.at(-1).gain),connect(){}}}
  }
  try {
    setUiSoundsEnabled(false)
    playUiSound('call-connect')
    assert.equal(contexts,0)
    setUiSoundsEnabled(true)
    for (const kind of ['pin-drop','mic-on','mic-off','speaker-on','speaker-off','call-connect','call-end']){
      const n=events.length
      playUiSound(kind)
      assert.equal(events.length-n,kind.startsWith('call-')?2:1)
      for(const tone of events.slice(n)){
        assert.ok(tone.start>=10 && tone.stop>tone.start && tone.stop<=10.21)
        assert.equal(tone.gain.length,3)
        assert.ok(tone.gain[1][0]>0 && tone.gain[1][0]<=0.055)
        assert.ok(tone.gain[2][0]<=0.0001)
        assert.ok(tone.frequency.every(([hz])=>hz>=40&&hz<=1000))
      }
    }
    assert.equal(contexts,1)
    setUiSoundsEnabled(false)
    playUiSound('pin-drop')
    assert.equal(events.length,9)
  } finally {
    if (activeCtx) activeCtx.state = 'closed'
    delete globalThis.AudioContext
    delete globalThis.window
  }
})

test('dial ringback tone plays soft dual-tone bursts, respects mute, and stops cleanly', () => {
  let setting = 'on'
  const notes = []
  let stopped = 0
  const param = values => ({
    setValueAtTime: (v, t) => values.push([v, t]),
    exponentialRampToValueAtTime: (v, t) => values.push([v, t]),
    cancelScheduledValues: () => {},
  })
  globalThis.window = {
    localStorage: {
      getItem: () => setting,
      setItem: (_, value) => { setting = value },
    },
  }
  globalThis.AudioContext = class {
    currentTime = 20
    state = 'running'
    destination = {}
    createOscillator() {
      const note = { gain: [], frequency: [] }
      notes.push(note)
      return {
        frequency: param(note.frequency),
        connect() {},
        disconnect() {},
        start(t) { note.start = t },
        stop(t) { if (t === undefined) stopped++; else note.stop = t },
      }
    }
    createGain() {
      return { gain: param(notes.at(-1).gain), connect() {}, disconnect() {} }
    }
  }
  try {
    setUiSoundsEnabled(false)
    startDialTone()
    assert.equal(notes.length, 0)

    setUiSoundsEnabled(true)
    startDialTone()
    assert.equal(notes.length, 2)
    assert.deepEqual(notes.map(n => n.frequency[0][0]), [440, 480])
    for (const note of notes) {
      assert.ok(note.start >= 20 && note.stop > note.start && note.stop <= 21)
      assert.ok(note.gain[1][0] > 0 && note.gain[1][0] <= 0.03)
    }

    stopDialTone()
    assert.equal(stopped, 2)

    const beforeChime = notes.length
    playConnectedChime()
    assert.equal(notes.length - beforeChime, 3)
  } finally {
    stopDialTone()
    delete globalThis.AudioContext
    delete globalThis.window
  }
})
