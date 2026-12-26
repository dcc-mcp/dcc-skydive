import assert from 'node:assert/strict'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { runInNewContext } from 'node:vm'
import { buildSync } from 'esbuild'

// Exercise the production IPC handler with in-memory tracks and no browser,
// audio device, network connection or clock.
test('playback requests preserve mic mute and a resume discards scheduled audio', async () => {
  const track = { enabled: true, stop() {} }
  const stream = { getAudioTracks: () => [track], getTracks: () => [track] }
  const scheduled = []
  const events = []
  let peer
  class AudioContext {
    currentTime = 1
    createMediaStreamDestination() { return { stream } }
    createGain() { return { gain: {}, connect: node => node } }
    createAnalyser() { return { connect() {}, getFloatTimeDomainData() {} } }
    createBuffer() { return { getChannelData: () => new Float32Array(960) } }
    createBufferSource() {
      return {
        connect() {}, disconnect() {},
        start() { scheduled.push(this) },
        stop() { this.stopped = true }
      }
    }
    async resume() {}
    async close() {}
  }
  class RTCPeerConnection {
    iceGatheringState = 'complete'
    constructor() { peer = this }
    addTrack() {}
    createDataChannel() { return this.channel = { close() {} } }
    async createOffer() { return { sdp: 'test' } }
    async setLocalDescription(offer) { this.localDescription = offer }
    close() {}
  }
  const {outputFiles} = buildSync({
    entryPoints: [fileURLToPath(new URL('./voicePeer.ts', import.meta.url))],
    bundle: true, format: 'cjs', write: false,
  })
  const module = {}
  runInNewContext(outputFiles[0].text, {
    module, AudioContext, RTCPeerConnection, atob, clearInterval() {},
    requestAnimationFrame() {}, cancelAnimationFrame() {},
    window: { setInterval() {}, ipc: { postMessage: msg => events.push(JSON.parse(msg).state) } },
  })
  const send = (op, fields = {}) => module.exports.handleVoicePeer({op, id: 1, ...fields})
  const frame = () => send('rtc_frame', { data: Buffer.alloc(1920).toString('base64') })
  send('rtc_open')
  await new Promise(resolve => setImmediate(resolve))
  assert.deepEqual(events, ['offer'])
  peer.connectionState = 'connected'
  peer.channel.onopen()
  assert.deepEqual(events, ['offer', 'connected'])
  send('rtc_mute', {muted: true})
  send('rtc_admit')
  send('rtc_quiet', {interrupt: false})
  send('rtc_quiet', {interrupt: true})
  frame()
  assert.equal(track.enabled, false)
  assert.equal(scheduled.length, 0)
  send('rtc_mute', {muted: false})
  frame()
  assert.equal(track.enabled, true)
  assert.equal(scheduled.length, 1)
  // Only the last state of a rapid mute/resume may reach the renderer.
  send('rtc_mute', {muted: false})
  assert.equal(scheduled[0].stopped, true)
  frame()
  send('rtc_mute', {muted: true})
  assert.equal(scheduled[1].stopped, true)
  send('rtc_close')
})
