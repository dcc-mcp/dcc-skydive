import assert from 'node:assert/strict'
import { test } from 'node:test'
import { buildSync } from 'esbuild'
import { fileURLToPath } from 'node:url'

const { outputFiles } = buildSync({
  entryPoints: [fileURLToPath(new URL('./agentUiStreamState.ts', import.meta.url))],
  bundle: true,
  format: 'cjs',
  write: false,
})
const module = {}
new Function('module', outputFiles[0].text)(module)
const { EMPTY_AGENT_STREAM_STATE, createAgentStreamStore, reduceAgentStream } = module.exports

test('maps a regular HUD turn without coupling to the existing DOM', () => {
  const starting = reduceAgentStream(EMPTY_AGENT_STREAM_STATE, { op: 'starting', id: 't1', message: '连接模型' }, 10)
  const partial = reduceAgentStream(starting, { op: 'partial', id: 't1', text: '打开浏览器' }, 20)
  const done = reduceAgentStream(partial, { op: 'result', id: 't1', text: '已打开浏览器' }, 30)
  assert.equal(starting.status, 'thinking')
  assert.equal(partial.transcript, '打开浏览器')
  assert.equal(done.status, 'done')
  assert.equal(done.output, '已打开浏览器')
  assert.equal(done.startedAt, 10)
  assert.equal(done.endedAt, 30)
})

test('appends live deltas and avoids duplicate cumulative prefixes', () => {
  let state = reduceAgentStream(EMPTY_AGENT_STREAM_STATE, { op: 'live', event: 'live.connected', data: { callId: 'c1' } }, 1)
  state = reduceAgentStream(state, { op: 'live', event: 'live.reply.delta', data: { delta: '先' } }, 2)
  state = reduceAgentStream(state, { op: 'live', event: 'live.reply.delta', data: { delta: '先打开' } }, 3)
  state = reduceAgentStream(state, { op: 'live', event: 'live.reply.delta', data: { delta: '浏览器' } }, 4)
  assert.equal(state.output, '先打开浏览器')
  assert.equal(state.status, 'streaming')
})

test('maps execution, approval, cancellation and failure to visible states', () => {
  const running = reduceAgentStream(EMPTY_AGENT_STREAM_STATE, {
    op: 'live', event: 'live.run.progress', data: { stage: 'started', progress: 0.25, message: '读取目标窗口' },
  }, 10)
  const paused = reduceAgentStream(running, { op: 'live', event: 'live.approval.requested', data: { message: '需要确认' } }, 20)
  const failed = reduceAgentStream(paused, { op: 'live', event: 'live.reply.done', data: { failed: true, message: '目标窗口已关闭' } }, 30)
  assert.equal(running.status, 'running')
  assert.equal(running.progress, 25)
  assert.equal(paused.status, 'paused')
  assert.equal(failed.status, 'error')
  assert.equal(failed.error, '目标窗口已关闭')
})

test('store publishes only through the explicit adapter surface', () => {
  const store = createAgentStreamStore()
  let notifications = 0
  const unsubscribe = store.subscribe(() => notifications++)
  store.dispatch({ op: 'starting', id: 't2' }, 100)
  store.dispatch({ op: 'live', event: 'live.reply.delta', data: { delta: 'ok' } }, 110)
  unsubscribe()
  store.dispatch({ op: 'result', id: 't2', text: 'done' }, 120)
  assert.equal(notifications, 2)
  assert.equal(store.getSnapshot().output, 'done')
})

test('keeps replay timestamps deterministic when a live call changes turn identity', () => {
  const first = reduceAgentStream(EMPTY_AGENT_STREAM_STATE, { op: 'starting', id: 'first' }, 5)
  const second = reduceAgentStream(first, { op: 'live', event: 'live.connected', data: { callId: 'second' } }, 25)
  assert.equal(second.turnId, 'second')
  assert.equal(second.startedAt, 25)
  assert.equal(second.title, 'DCC SkyDive')
})

test('settles thinking for host lifecycle outcomes', () => {
  const thinking = reduceAgentStream(EMPTY_AGENT_STREAM_STATE, { op: 'starting', id: 'turn-1' }, 10)
  const cases = [
    [{ op: 'working', message: '正在执行' }, 'running', '正在执行'],
    [{ op: 'ended' }, 'done', '已结束'],
    [{ op: 'error', message: '服务启动失败' }, 'error', '服务启动失败'],
    [{ op: 'warning', message: '服务启动失败' }, 'error', '服务启动失败'],
    [{ op: 'plan_failed', message: '规划失败' }, 'error', '规划失败'],
    [{ op: 'stopped' }, 'paused', '已停止'],
  ]

  for (const [event, status, subtitle] of cases) {
    const settled = reduceAgentStream(thinking, event, 20)
    assert.equal(settled.status, status, event.op)
    assert.equal(settled.subtitle, subtitle, event.op)
    if (event.op !== 'working') assert.equal(settled.endedAt, 20, event.op)
  }
})

test('keeps the failure reason when a service startup error is nested in data', () => {
  const thinking = reduceAgentStream(EMPTY_AGENT_STREAM_STATE, { op: 'starting', id: 'turn-2' }, 10)
  const failed = reduceAgentStream(thinking, {
    op: 'error',
    data: { message: '服务启动失败', runId: 'turn-2' },
  }, 20)
  assert.equal(failed.status, 'error')
  assert.equal(failed.error, '服务启动失败')
  assert.equal(failed.turnId, 'turn-2')
})
