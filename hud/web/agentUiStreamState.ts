export type AgentStreamStatus =
  | 'idle'
  | 'thinking'
  | 'streaming'
  | 'running'
  | 'done'
  | 'error'
  | 'paused'

export interface AgentStreamState {
  turnId: string
  status: AgentStreamStatus
  title: string
  subtitle: string
  transcript: string
  output: string
  error: string
  progress?: number
  startedAt?: number
  endedAt?: number
  model?: string
  effort?: string
}

export interface AgentStreamEvent {
  op?: string
  event?: string
  id?: string
  turnId?: string
  text?: string
  message?: string
  delta?: string
  model?: string
  effort?: string
  status?: string
  error?: string
  pending?: boolean
  verified?: boolean
  failed?: boolean
  cancelled?: boolean
  data?: Record<string, unknown>
  proposal?: string
  [key: string]: unknown
}

export const EMPTY_AGENT_STREAM_STATE: AgentStreamState = {
  turnId: '',
  status: 'idle',
  title: 'DCC SkyDive',
  subtitle: '等待指令',
  transcript: '',
  output: '',
  error: '',
}

const STATUS_SET = new Set<AgentStreamStatus>([
  'idle', 'thinking', 'streaming', 'running', 'done', 'error', 'paused',
])

function record(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : undefined
}

function text(value: unknown): string | undefined {
  return typeof value === 'string' && value.length > 0 ? value : undefined
}

function payload(event: AgentStreamEvent): Record<string, unknown> {
  return record(event.data) ?? event
}

function firstText(...values: unknown[]): string | undefined {
  for (const value of values) {
    const result = text(value)
    if (result !== undefined) return result
  }
  return undefined
}

function eventId(event: AgentStreamEvent, data: Record<string, unknown>): string {
  return firstText(event.turnId, event.id, data.turnId, data.callId, data.runId) ?? ''
}

function appendDelta(current: string, delta: string): string {
  // Some providers resend the complete prefix in a delta event. Avoid showing
  // the same prefix twice while preserving true incremental chunks.
  if (!current) return delta
  if (delta === current) return current
  if (delta.startsWith(current)) return delta
  return current + delta
}

function progressOf(data: Record<string, unknown>): number | undefined {
  const raw = data.progress ?? data.percent
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return undefined
  const value = raw <= 1 ? raw * 100 : raw
  return Math.max(0, Math.min(100, value))
}

function freshTurn(state: AgentStreamState, id: string, now: number): AgentStreamState {
  return {
    ...EMPTY_AGENT_STREAM_STATE,
    title: state.title,
    turnId: id || state.turnId || 'active',
    status: 'thinking',
    subtitle: '正在准备',
    startedAt: now,
  }
}

function preserveTurn(state: AgentStreamState, id: string, now: number): AgentStreamState {
  return id && state.turnId && id !== state.turnId ? freshTurn(state, id, now) : state
}

function beginTurn(state: AgentStreamState, id: string, now: number): AgentStreamState {
  const next = state.status === 'idle'
    || state.status === 'done'
    || state.status === 'error'
    || state.status === 'paused'
    ? freshTurn(state, id, now)
    : preserveTurn(state, id, now)
  return { ...next, startedAt: next.startedAt ?? now }
}

function finish(state: AgentStreamState, status: AgentStreamStatus, subtitle: string, now: number): AgentStreamState {
  return { ...state, status, subtitle, endedAt: now }
}

/** Convert host and live-call events into the one state contract used by the UI. */
export function normalizeAgentStreamEvent(raw: unknown): AgentStreamEvent | null {
  const event = record(raw)
  if (!event) return null
  if (typeof event.op === 'string' || typeof event.event === 'string') {
    return event as AgentStreamEvent
  }
  return null
}

/**
 * Pure reducer for DCC SkyDive's existing `window.receive` event vocabulary.
 * `now` is injectable so replay tests do not depend on the wall clock.
 */
export function reduceAgentStream(
  previous: AgentStreamState = EMPTY_AGENT_STREAM_STATE,
  raw: unknown,
  now = Date.now(),
): AgentStreamState {
  const event = normalizeAgentStreamEvent(raw)
  if (!event) return previous

  const data = payload(event)
  const kind = event.event ?? event.op ?? ''
  const id = eventId(event, data)

  if (event.op === 'starting') {
    const next = freshTurn(previous, id, now)
    return {
      ...next,
      subtitle: firstText(event.message, data.message) ?? '正在准备',
      model: firstText(event.model, data.model),
      effort: firstText(event.effort, data.effort),
    }
  }

  if (event.op === 'partial') {
    const next = previous.status === 'idle' || previous.status === 'done' || previous.status === 'error'
      ? freshTurn(previous, id, now)
      : preserveTurn(previous, id, now)
    const transcript = firstText(event.text, data.text) ?? next.transcript
    return { ...next, status: 'thinking', subtitle: '正在听取', transcript }
  }

  if (event.op === 'user') {
    return {
      ...preserveTurn(previous, id, now),
      transcript: firstText(event.text, data.text) ?? previous.transcript,
      subtitle: '已收到指令',
    }
  }

  if (event.op === 'result') {
    const output = firstText(event.text, data.text, event.message) ?? previous.output
    return finish({ ...preserveTurn(previous, id, now), output }, 'done', '已完成', now)
  }

  if (event.op === 'status') {
    const nextStatus = event.status
    const status = typeof nextStatus === 'string' && STATUS_SET.has(nextStatus as AgentStreamStatus)
      ? nextStatus as AgentStreamStatus
      : previous.status
    return {
      ...previous,
      status,
      subtitle: firstText(event.message, data.message) ?? previous.subtitle,
    }
  }

  if (event.op === 'working') {
    const next = beginTurn(previous, id, now)
    return {
      ...next,
      status: 'running',
      subtitle: firstText(event.message, data.message) ?? '正在执行',
    }
  }

  if (event.op === 'ended') {
    const error = firstText(event.error, data.error, event.message, data.message)
    const next = preserveTurn(previous, id, now)
    return error
      ? finish({ ...next, error }, 'error', error, now)
      : finish(next, 'done', firstText(event.message, data.message) ?? '已结束', now)
  }

  if (event.op === 'error' || event.op === 'warning' || event.op === 'lost' || event.op === 'plan_failed') {
    const message = firstText(event.error, data.error, event.message, data.message)
      ?? (event.op === 'warning' ? '执行警告' : '执行失败')
    return finish({ ...preserveTurn(previous, id, now), error: message }, 'error', message, now)
  }

  if (event.op === 'stopped') {
    const next = preserveTurn(previous, id, now)
    return finish(next, 'paused', firstText(event.message, data.message) ?? (event.paused ? '已暂停' : '已停止'), now)
  }

  if (event.op === 'rtc_caption') {
    return {
      ...preserveTurn(previous, id, now),
      transcript: firstText(event.text, data.text) ?? previous.transcript,
      subtitle: '实时转写',
    }
  }

  if (event.op !== 'live') return previous

  switch (kind) {
    case 'live.connected':
      {
        const next = preserveTurn(previous, id, now)
      return {
        ...next,
        status: 'thinking',
        subtitle: '实时会话已连接',
        startedAt: next.startedAt ?? now,
      }
      }
    case 'live.transcript.done':
      return {
        ...preserveTurn(previous, id, now),
        status: 'thinking',
        subtitle: '正在规划',
        transcript: firstText(data.text, event.text) ?? previous.transcript,
      }
    case 'live.reply.delta': {
      const delta = firstText(event.delta, data.delta, data.text, event.text)
      if (!delta) return previous
      return {
        ...preserveTurn(previous, id, now),
        status: 'streaming',
        subtitle: '正在输出',
        output: appendDelta(previous.output, delta),
      }
    }
    case 'live.run.progress': {
      const stage = firstText(data.stage, event.message) ?? 'running'
      const output = firstText(data.message, data.text, event.text)
      return {
        ...preserveTurn(previous, id, now),
        status: stage === 'done' || stage === 'completed' ? 'running' : 'running',
        subtitle: output ?? `正在执行 · ${stage}`,
        output: output ? appendDelta(previous.output, output) : previous.output,
        progress: progressOf(data) ?? previous.progress,
      }
    }
    case 'live.approval.requested':
      return {
        ...preserveTurn(previous, id, now),
        status: 'paused',
        subtitle: '等待确认',
        error: firstText(data.message, event.message) ?? '',
      }
    case 'live.reply.done': {
      const output = firstText(data.text, event.text, event.proposal, data.proposal) ?? previous.output
      if (event.failed === true || data.failed === true) {
        return finish({ ...previous, output, error: firstText(data.message, event.message) ?? '执行失败' }, 'error', '执行失败', now)
      }
      if (event.cancelled === true || data.cancelled === true) {
        return finish({ ...previous, output }, 'paused', '已暂停', now)
      }
      return finish({ ...previous, output, progress: 100 }, 'done', '已完成', now)
    }
    case 'live.transcript.rejected':
      return finish({ ...previous, error: firstText(data.message, event.message) ?? '语音未识别' }, 'error', '未识别', now)
    case 'live.interrupted':
      return finish(previous, 'paused', '已暂停', now)
    case 'live.closed':
      return previous.status === 'idle' ? previous : finish(previous, 'done', '会话结束', now)
    default:
      return previous
  }
}

export interface AgentStreamStore {
  getSnapshot: () => AgentStreamState
  dispatch: (event: unknown, now?: number) => AgentStreamState
  reset: (now?: number) => AgentStreamState
  subscribe: (listener: () => void) => () => void
}

export function createAgentStreamStore(initial: AgentStreamState = EMPTY_AGENT_STREAM_STATE): AgentStreamStore {
  let current = initial
  const listeners = new Set<() => void>()
  const publish = () => listeners.forEach((listener) => listener())
  return {
    getSnapshot: () => current,
    dispatch: (event, now = Date.now()) => {
      current = reduceAgentStream(current, event, now)
      publish()
      return current
    },
    reset: (now = Date.now()) => {
      current = { ...EMPTY_AGENT_STREAM_STATE, startedAt: now }
      publish()
      return current
    },
    subscribe: (listener) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
  }
}
