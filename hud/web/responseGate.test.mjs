import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { transformSync } from 'esbuild'

const source = readFileSync(new URL('./responseGate.ts', import.meta.url), 'utf8')
const {code} = transformSync(source, {loader:'ts', format:'esm'})
const {ResponseGate,mediaReady} = await import('data:text/javascript;base64,'+Buffer.from(code).toString('base64'))
test('transport readiness alone never opens the input or playback gates',()=>{
  for(const active of [false,true]) for(const connected of [false,true]) for(const admitted of [false,true]){
    assert.equal(mediaReady({active,connected,admitted}),active&&connected&&admitted)
  }
})
const created = id => ({type:'response.created',response:{id}})
const done = id => ({type:'response.done',response:{id}})

test('stopping while an agent is thinking never cancels a finished audio response', () => {
  const gate = new ResponseGate()
  assert.equal(gate.receive(created('one')), 'admit')
  gate.receive(done('one'))
  assert.equal(gate.stop(true), undefined)
  assert.equal(gate.receive(created('late')), undefined)
  assert.ok(gate.quiet)
  gate.receive({type:'input_audio_buffer.speech_started'})
  assert.equal(gate.receive(created('one')), undefined)
  assert.equal(gate.receive(created('two')), 'admit')
  assert.ok(!gate.quiet)
})

test('playback-only stop has no network side effect and active interrupt is one-shot', () => {
  const gate = new ResponseGate()
  gate.receive(created('current'))
  gate.receive(done('different'))
  assert.equal(gate.stop(false), undefined)
  assert.ok(gate.quiet)
  const cancel = gate.stop(true)
  assert.equal(cancel.type, 'response.cancel')
  assert.equal(cancel.response_id, 'current')
  assert.equal(gate.stop(true), undefined)
})

test('only the idle error for this exact cancellation can be ignored once', () => {
  const gate = new ResponseGate()
  const error = (event_id,code='response_cancel_not_active') => ({type:'error',error:{event_id,code}})
  assert.equal(gate.receive(error(undefined)), 'provider_error')
  gate.receive(created('active'))
  const {event_id} = gate.stop(true)
  assert.equal(gate.receive(error('different')), 'provider_error')
  assert.equal(gate.receive(error(event_id,'permission_denied')), 'provider_error')
  assert.equal(gate.receive(error(event_id)), 'cancel_race')
  assert.equal(gate.receive(error(event_id)), 'provider_error')
})
