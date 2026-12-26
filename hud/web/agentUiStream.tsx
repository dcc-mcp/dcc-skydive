import { AgentStreamingCard, type AgentStreamingStatus } from '@auroraview/agent-ui/streaming-cards'
import { createRoot, type Root } from 'react-dom/client'
import { useSyncExternalStore } from 'react'
import {
  createAgentStreamStore,
  EMPTY_AGENT_STREAM_STATE,
  type AgentStreamState,
  type AgentStreamStore,
} from './agentUiStreamState'

const LABELS = {
  idle: '待机', thinking: '思考中', streaming: '输出中', running: '执行中',
  done: '完成', error: '失败', paused: '已暂停', expand: '展开', collapse: '收起', progress: '进度',
} as const

export interface AgentUiStreamProps { state: AgentStreamState; className?: string }

/** The only SkyDive-specific adapter around the shared Agent UI stream card. */
export function AgentUiStream({ state, className = '' }: AgentUiStreamProps) {
  return (
    <div className={`dcc-skydive-agent-ui ${className}`.trim()} data-testid="agent-ui-stream">
      <AgentStreamingCard
        title={state.title}
        subtitle={state.subtitle}
        status={state.status as AgentStreamingStatus}
        streamingText={state.output}
        liveClock={state.status === 'thinking' || state.status === 'streaming' || state.status === 'running'}
        clockKey={state.turnId || 'dcc-skydive'}
        progress={state.progress}
        variant="inline"
        labels={LABELS}
        footer={(
          <>
            {state.transcript && <div data-testid="agent-stream-transcript">听到：{state.transcript}</div>}
            {state.error && <div data-testid="agent-stream-error">{state.error}</div>}
          </>
        )}
      />
    </div>
  )
}

function MountedAgentUiStream({ store }: { store: AgentStreamStore }) {
  const state = useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot)
  return <AgentUiStream state={state} />
}

export interface AgentUiStreamMount {
  dispatch: AgentStreamStore['dispatch']
  reset: AgentStreamStore['reset']
  getSnapshot: AgentStreamStore['getSnapshot']
  unmount: () => void
}

export function mountAgentUiStream(container: Element): AgentUiStreamMount {
  const store = createAgentStreamStore(EMPTY_AGENT_STREAM_STATE)
  const root: Root = createRoot(container)
  root.render(<MountedAgentUiStream store={store} />)
  return {
    dispatch: store.dispatch,
    reset: store.reset,
    getSnapshot: store.getSnapshot,
    unmount: () => root.unmount(),
  }
}
