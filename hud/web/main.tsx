import { createRoot } from 'react-dom/client'
import { AgentModelSelector } from './AgentModelSelector'
import { mountAgentUiStream } from './agentUiStream'
import { playUiSound } from './desktop/uiSounds'
import { handleVoicePeer } from './voicePeer'

window.playSkyDiveSound = playUiSound
window.skyDivePeer = handleVoicePeer

// The legacy HUD owns its timeline. Expose an explicit mount point so Agent UI
// can be adopted by a host without wrapping or replacing window.receive.
window.mountAgentUiStream = container => mountAgentUiStream(container)

const root = createRoot(document.getElementById("models")!)
const streamHost = document.getElementById("agent-stream")
const streamMount = streamHost ? mountAgentUiStream(streamHost) : null
window.renderModels = (catalog, onChange) => {
  root.render(<AgentModelSelector
    models={catalog.models} value={catalog.choice?.model ?? catalog.model ?? ''}
    onChange={onChange} disabled={catalog.disabled}
    label="执行模型" compact
  />)
}
window.dispatchAgentStream = event => {
  if (!streamHost) return
  streamHost.hidden = false
  streamMount?.dispatch(event)
}
window.resetAgentStream = () => {
  if (!streamHost) return
  streamMount?.reset()
  streamHost.hidden = true
}
