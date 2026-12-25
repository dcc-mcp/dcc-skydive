import { createRoot } from 'react-dom/client'
import { AgentModelSelector } from './AgentModelSelector'
import { playUiSound } from './desktop/uiSounds'
import { playConnectedChime, startDialTone, stopDialTone } from './dialTone'
import { LocalVoiceSpeaker } from './localSpeech'
import { SpeechStyle } from './speechStyle'
import { installBuddyAuditHooks } from './uiAudit'
import { handleVoicePeer } from './voicePeer'

installBuddyAuditHooks()

window.playBuddySound = playUiSound
window.startBuddyRing = startDialTone
window.stopBuddyRing = stopDialTone
window.playBuddyConnected = playConnectedChime
window.buddyPeer = handleVoicePeer

const localSpeaker = new LocalVoiceSpeaker({
  onStateChange: (speaking) => {
    window.onBuddySpeechState?.(speaking)
  },
  onLevel: (value) => {
    window.onBuddySpeechLevel?.(value)
  },
})
const speechStyle = new SpeechStyle()
window.speakBuddy = (text, opts) => localSpeaker.speak(text, opts)
window.scheduleBuddyAck = (text, delayMs, opts) => localSpeaker.scheduleAck(text, delayMs, opts)
window.cancelBuddyAck = () => localSpeaker.cancelPendingAck()
window.stopBuddySpeech = () => localSpeaker.stop()
window.setBuddySpeechMuted = (muted) => localSpeaker.setMuted(muted)
window.buddySpeechStyle = speechStyle

const root = createRoot(document.getElementById("models")!)
window.renderModels = (catalog, onChange) => {
  root.render(<AgentModelSelector
    models={catalog.models} value={catalog.model}
    onChange={onChange} disabled={catalog.disabled}
    label={window.t ? window.t('ui.models.active_label') : 'Model'} compact
  />)
}
