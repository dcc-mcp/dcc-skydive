/**
 * Subtle, zero-dependency Web Audio UI micro-sounds for microphone toggles,
 * speaker mute, live call connect/hang-up, and browser element comment pins.
 *
 * Users can mute UI feedback sounds via `localStorage['dcc.uiSounds'] = 'off'`.
 */

export type UiSoundKind =
  | 'mic-on'
  | 'mic-off'
  | 'speaker-on'
  | 'speaker-off'
  | 'call-connect'
  | 'call-end'
  | 'pin-drop';

let sharedCtx: AudioContext | null = null;

function isUiSoundsEnabled(): boolean {
  if (typeof window === 'undefined') return false;
  try {
    return window.localStorage.getItem('dcc.uiSounds') !== 'off';
  } catch {
    return true;
  }
}

export function setUiSoundsEnabled(enabled: boolean): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem('dcc.uiSounds', enabled ? 'on' : 'off');
  } catch {
    // Ignore storage errors.
  }
}

function getAudioContext(): AudioContext | null {
  if (typeof window === 'undefined' || typeof AudioContext === 'undefined') return null;
  try {
    if (!sharedCtx || sharedCtx.state === 'closed') {
      sharedCtx = new AudioContext();
    }
    if (sharedCtx.state === 'suspended') {
      void sharedCtx.resume().catch(() => undefined);
    }
    return sharedCtx;
  } catch {
    return null;
  }
}

function playTone(
  ctx: AudioContext,
  freqStart: number,
  freqEnd: number,
  durationSec: number,
  delaySec = 0,
  peakGain = 0.055,
  type: OscillatorType = 'sine',
): void {
  const start = ctx.currentTime + delaySec;
  const osc = ctx.createOscillator();
  const gain = ctx.createGain();
  osc.type = type;
  osc.frequency.setValueAtTime(freqStart, start);
  if (freqEnd !== freqStart) {
    osc.frequency.exponentialRampToValueAtTime(Math.max(40, freqEnd), start + durationSec);
  }
  gain.gain.setValueAtTime(0.0001, start);
  gain.gain.exponentialRampToValueAtTime(peakGain, start + Math.min(0.014, durationSec * 0.3));
  gain.gain.exponentialRampToValueAtTime(0.0001, start + durationSec);

  osc.connect(gain);
  gain.connect(ctx.destination);
  osc.start(start);
  osc.stop(start + durationSec + 0.015);
}

export function playUiSound(kind: UiSoundKind): void {
  if (!isUiSoundsEnabled()) return;
  const ctx = getAudioContext();
  if (!ctx) return;

  switch (kind) {
    case 'mic-on':
      playTone(ctx, 520, 780, 0.075, 0, 0.055, 'sine');
      break;
    case 'mic-off':
      playTone(ctx, 600, 360, 0.08, 0, 0.05, 'sine');
      break;
    case 'speaker-on':
      playTone(ctx, 640, 860, 0.06, 0, 0.045, 'triangle');
      break;
    case 'speaker-off':
      playTone(ctx, 480, 320, 0.06, 0, 0.045, 'triangle');
      break;
    case 'call-connect':
      playTone(ctx, 523.25, 523.25, 0.08, 0, 0.05, 'sine');
      playTone(ctx, 659.25, 659.25, 0.11, 0.075, 0.055, 'sine');
      break;
    case 'call-end':
      playTone(ctx, 520, 420, 0.08, 0, 0.045, 'sine');
      playTone(ctx, 390, 290, 0.11, 0.075, 0.045, 'sine');
      break;
    case 'pin-drop':
      playTone(ctx, 740, 980, 0.055, 0, 0.045, 'sine');
      break;
  }
}
