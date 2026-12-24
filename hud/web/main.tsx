import { createRoot } from 'react-dom/client'
import { AgentModelSelector } from './AgentModelSelector'
import { playUiSound } from './desktop/uiSounds'
import { playConnectedChime, startDialTone, stopDialTone } from './dialTone'
import { handleVoicePeer } from './voicePeer'

window.playBuddySound = playUiSound
window.startBuddyRing = startDialTone
window.stopBuddyRing = stopDialTone
window.playBuddyConnected = playConnectedChime
window.buddyPeer = handleVoicePeer

const root = createRoot(document.getElementById("models")!)
window.renderModels = (catalog, onChange) => {
  root.render(<AgentModelSelector
    models={catalog.models} value={catalog.model}
    onChange={onChange} disabled={catalog.disabled}
    label="执行模型" compact
  />)
}
