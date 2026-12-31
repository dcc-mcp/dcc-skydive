import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { transformSync } from 'esbuild'

const source = readFileSync(new URL('./audioBuffer.ts', import.meta.url), 'utf8')
const { code } = transformSync(source, { loader: 'ts', format: 'esm' })
const { PcmPlayoutPlanner, EchoGate, applyFadeIn, JITTER_HEADROOM_SEC, FRAME_DURATION_SEC, ECHO_HANGOVER_MS } =
  await import('data:text/javascript;base64,' + Buffer.from(code).toString('base64'))

test('PcmPlayoutPlanner absorbs WebView2 UI jitter and 200 ms WASAPI bursts without gaps or false backlog', () => {
  const planner = new PcmPlayoutPlanner()
  const first = planner.schedule(1.0, 0.05)
  assert.equal(first.backlog, false)
  assert.equal(first.underrun, false)
  assert.equal(first.fadeIn, true)
  assert.ok(Math.abs(first.start - (1.0 + JITTER_HEADROOM_SEC)) < 1e-6)

  // A 200 ms burst (10 consecutive voiced frames at the same instant) never trips backlog
  for (let i = 0; i < 10; i++) {
    const step = planner.schedule(1.0, 0.05)
    assert.equal(step.backlog, false)
    assert.equal(step.skip, false)
  }
  assert.equal(planner.underruns, 0)
  assert.equal(planner.backlogDrops, 0)
})

test('PcmPlayoutPlanner trims silent frames to absorb +1% RDP clock skew indefinitely', () => {
  const planner = new PcmPlayoutPlanner()
  // Simulate 30 seconds of a 50.5 fps capture clock (1% faster than AudioContext)
  // alternating speech and quiet pauses; must never trigger backlog or skip voiced frames.
  let now = 0
  for (let i = 0; i < 1500; i++) {
    now += 0.0198
    const isSpeech = i % 50 < 25
    const rms = isSpeech ? 0.04 : 0.001
    const step = planner.schedule(now, rms)
    assert.equal(step.backlog, false, `unexpected backlog at frame ${i}`)
    if (isSpeech) {
      assert.equal(step.skip, false, `voiced frame ${i} must never be trimmed`)
    }
  }
  assert.ok(planner.driftTrims > 0, 'expected silent drift trimming to keep queue bounded')
  assert.equal(planner.backlogDrops, 0)
})

test('PcmPlayoutPlanner recovers cleanly with fade-in after a real stall and flags extreme backlog', () => {
  const planner = new PcmPlayoutPlanner()
  planner.schedule(0.5, 0.05)
  // Real stall: 120 ms later -> underrun counted and fade-in requested
  const recovered = planner.schedule(0.62, 0.05)
  assert.equal(recovered.underrun, true)
  assert.equal(recovered.fadeIn, true)
  assert.equal(planner.underruns, 1)

  // Flood > 800 ms of voiced frames at once -> genuine backlog triggered
  let sawBacklog = false
  for (let i = 0; i < 45; i++) {
    const step = planner.schedule(0.62, 0.05)
    if (step.backlog) {
      sawBacklog = true
      break
    }
  }
  assert.equal(sawBacklog, true)
  assert.ok(planner.backlogDrops >= 1)
})

test('EchoGate ducks speaker echo during playback + hangover while allowing close-talk barge-in', () => {
  const gate = new EchoGate()
  assert.equal(gate.gain(0.02, 100), 1)

  // Remote TTS becomes audible
  gate.noteOutput(0.04, 1000, true)
  // Echo bleed at 0.03 RMS is ducked to -24 dB
  assert.equal(gate.gain(0.03, 1050), 0.06)
  assert.equal(gate.duckedFrames, 1)

  // Still ducked during hangover window right after remote audio stops
  gate.noteOutput(0.0, 1100, false)
  assert.equal(gate.gain(0.03, 1000 + ECHO_HANGOVER_MS - 10), 0.06)

  // Loud close-talk speech punches through for barge-in
  assert.equal(gate.gain(0.14, 1000 + ECHO_HANGOVER_MS - 5), 1)
  assert.equal(gate.bargeInFrames, 1)

  // After hangover expires, full gain returns even for quiet speech
  assert.equal(gate.gain(0.015, 1000 + ECHO_HANGOVER_MS + 20), 1)
})

test('PcmPlayoutPlanner preserves quiet speech frames (RMS 0.003) after a 200 ms burst and during sustained quiet speech', () => {
  const planner = new PcmPlayoutPlanner()
  // Six voiced frames at the same timestamp queue 176 ms (> DRIFT_TRIM_SEC = 160 ms)
  for (let i = 0; i < 6; i++) {
    const step = planner.schedule(1.0, 0.05)
    assert.equal(step.skip, false)
    assert.equal(step.backlog, false)
  }
  // A quiet speech frame right after the burst MUST NOT be discarded as silence
  for (let i = 0; i < 12; i++) {
    const step = planner.schedule(1.0, 0.003)
    assert.equal(step.skip, false, `quiet speech frame ${i} at RMS 0.003 must not be skipped`)
  }
  assert.equal(planner.driftTrims, 0)
})

test('applyFadeIn smoothly ramps the leading edge from 0 to prevent clicks', () => {
  const buf = new Float32Array(960).fill(0.5)
  applyFadeIn(buf, 96)
  assert.equal(buf[0], 0)
  assert.ok(buf[48] > 0.2 && buf[48] < 0.3)
  assert.equal(buf[96], 0.5)
})

test('EchoGate-ducked speaker bleed allows PcmPlayoutPlanner to trim +1.5% RDP drift without backlog drops', () => {
  const planner = new PcmPlayoutPlanner()
  const gate = new EchoGate()
  // Simulate 25 seconds of continuous remote AI chitchat with speaker echo
  // leaking into the mic (0.02 RMS) while RDP capture runs 1.5% faster.
  let nowSec = 0
  let nowMs = 0
  for (let i = 0; i < 1250; i++) {
    nowSec += 0.0197
    nowMs += 19.7
    gate.noteOutput(0.05, nowMs, true)
    const micRms = 0.02
    const gain = gate.gain(micRms, nowMs)
    const step = planner.schedule(nowSec, micRms * gain)
    assert.equal(step.backlog, false, `unexpected backlog during TTS playback at frame ${i}`)
  }
  assert.ok(planner.driftTrims > 0, 'expected ducked frames to bleed off RDP drift')
  assert.equal(planner.backlogDrops, 0)
})
