import { createRoot } from 'react-dom/client'
import { AgentModelSelector } from './AgentModelSelector'
import { playUiSound, startDialTone, stopDialTone } from './desktop/uiSounds'
import { handleVoicePeer } from './voicePeer'

window.playBuddySound = playUiSound
window.startBuddyRing = startDialTone
window.stopBuddyRing = stopDialTone
window.buddyPeer = handleVoicePeer

const root = createRoot(document.getElementById("models")!)
window.renderModels = (catalog, onChange) => {
  root.render(<AgentModelSelector
    models={catalog.models} value={catalog.model}
    onChange={onChange} disabled={catalog.disabled}
    label="执行模型" compact
  />)
}
