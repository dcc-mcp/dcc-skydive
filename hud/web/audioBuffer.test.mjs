import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { transformSync } from 'esbuild'

const source = readFileSync(new URL('./audioBuffer.ts', import.meta.url), 'utf8')
const { code } = transformSync(source, { loader: 'ts', format: 'esm' })
const { PcmPlayoutPlanner, EchoGate, applyFadeIn, JITTER_HEADROOM_SEC, FRAME_DURATION_SEC, ECHO_HANGOVER_MS } =
  await import('data:text/javascript;base64,' + Buffer.from(code).toString('base64'))

test('PcmPlayoutPlanner absorbs WebView2 UI jitter up to 34 ms without gaps or clicks', () => {
  const planner = new PcmPlayoutPlanner()
  const first = planner.schedule(1.0)
  assert.equal(first.backlog, false)
  assert.equal(first.underrun, false)
  assert.equal(first.fadeIn, true)
  assert.ok(Math.abs(first.start - (1.0 + JITTER_HEADROOM_SEC)) < 1e-6)

  // Frame 2 arrives 28 ms late (well past the old 12 ms cliff, still inside 36 ms headroom)
  const second = planner.schedule(1.028)
  assert.equal(second.underrun, false)
  assert.equal(second.fadeIn, false)
  assert.ok(Math.abs(second.start - (first.start + FRAME_DURATION_SEC)) < 1e-6)
  assert.equal(planner.underruns, 0)
})

test('PcmPlayoutPlanner recovers cleanly with fade-in after a real stall and flags backlog', () => {
  const planner = new PcmPlayoutPlanner()
  planner.schedule(0.5)
  // Real stall: 120 ms later -> underrun counted and fade-in requested
  const recovered = planner.schedule(0.62)
  assert.equal(recovered.underrun, true)
  assert.equal(recovered.fadeIn, true)
  assert.equal(planner.underruns, 1)

  // Flood frames until backlog threshold (> 240 ms ahead)
  let sawBacklog = false
  for (let i = 0; i < 20; i++) {
    const step = planner.schedule(0.62)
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

test('applyFadeIn smoothly ramps the leading edge from 0 to prevent clicks', () => {
  const buf = new Float32Array(960).fill(0.5)
  applyFadeIn(buf, 96)
  assert.equal(buf[0], 0)
  assert.ok(buf[48] > 0.2 && buf[48] < 0.3)
  assert.equal(buf[96], 0.5)
})
