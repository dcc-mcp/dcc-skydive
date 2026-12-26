// A verified ICE connection can be ready before the planning contract.
export function mediaReady(state: {active:boolean; connected:boolean; admitted:boolean}) {
  return state.active && state.connected && state.admitted
}

// Playback is local. Stopping the backend task goes through CueMesh. An
// optional RTC cancel applies only to a known, still-generating response.
export class ResponseGate {
  private current?: string
  private last?: string
  private cancelId?: string
  private sequence = 0
  private newSpeech = false
  quiet = false

  stop(cancelGeneration: boolean) {
    this.quiet = true
    this.newSpeech = false
    if (!cancelGeneration || !this.current) return
    const id = this.current
    this.current = undefined
    this.cancelId = 'skydive_cancel_' + ++this.sequence
    return {type: 'response.cancel', event_id: this.cancelId, response_id: id}
  }

  receive(event: Record<string, unknown>) {
    if (event.type === 'input_audio_buffer.speech_started') this.newSpeech = true
    if (event.type === 'error') {
      const error = event.error as {code?: string; event_id?: string} | undefined
      // A done event can race a cancel. A different error must still surface.
      if (this.cancelId && error?.event_id === this.cancelId &&
          error.code === 'response_cancel_not_active') {
        this.cancelId = undefined
        return 'cancel_race'
      }
      return 'provider_error'
    }
    const id = (event.response as {id?: unknown} | undefined)?.id
    if (typeof id !== 'string' || !id || id.length > 256) return
    if (event.type === 'response.done' && id === this.current) this.current = undefined
    if (event.type !== 'response.created' || id === this.last || (this.quiet && !this.newSpeech)) return
    this.last = this.current = id
    this.newSpeech = false
    this.quiet = false
    return 'admit'
  }
}
