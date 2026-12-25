import { useEffect, useRef } from 'react'
import { createRoot } from 'react-dom/client'
import { AgentModelSelector, type AgentModelSelectorOption } from './AgentModelSelector'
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

function LocalizedAgentModelSelector(props: {
  models: readonly AgentModelSelectorOption[]
  value: string
  onChange: (value: string) => void | Promise<void>
  disabled?: boolean
}) {
  const hostRef = useRef<HTMLDivElement>(null)
  const translate = (key: string, fallback: string) =>
    typeof window.t === 'function' ? window.t(key) : fallback
  useEffect(() => {
    const input = hostRef.current?.querySelector('input')
    if (!input) return
    input.placeholder = translate('ui.models.search_placeholder', 'Search models…')
    input.setAttribute('aria-label', translate('ui.models.search_aria', 'Search models'))
  })
  return (
    <div ref={hostRef}>
      <AgentModelSelector
        models={props.models}
        value={props.value}
        onChange={props.onChange}
        disabled={props.disabled}
        label={translate('ui.models.active_label', 'Model')}
        emptyLabel={translate('ui.models.empty', 'No models available')}
        compact
      />
    </div>
  )
}

const root = createRoot(document.getElementById("models")!)
window.renderModels = (catalog, onChange) => {
  root.render(
    <LocalizedAgentModelSelector
      models={catalog.models}
      value={catalog.model}
      onChange={onChange}
      disabled={catalog.disabled}
    />,
  )
}
