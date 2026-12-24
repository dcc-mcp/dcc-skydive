/**
 * Zero-dependency Web Audio dialing ringback and connected greeting chime for
 * DCC Buddy Voice. Kept separate from pinned upstream desktop/uiSounds.ts.
 */

let ringCtx: AudioContext | null = null;
let ringTimer: ReturnType<typeof setInterval> | null = null;
let ringActiveNodes: Array<{ osc: OscillatorNode; gain: GainNode }> = [];

function isSoundsEnabled(): boolean {
  if (typeof window === 'undefined') return false;
  try {
    return window.localStorage.getItem('dcc.uiSounds') !== 'off';
  } catch {
    return true;
  }
}

function getContext(): AudioContext | null {
  if (typeof window === 'undefined' || typeof AudioContext === 'undefined') return null;
  try {
    if (!ringCtx || ringCtx.state === 'closed') {
      ringCtx = new AudioContext();
    }
    if (ringCtx.state === 'suspended') {
      void ringCtx.resume().catch(() => undefined);
    }
    return ringCtx;
  } catch {
    return null;
  }
}

function stopRingNodes(): void {
  const ctx = ringCtx;
  for (const { osc, gain } of ringActiveNodes) {
    try {
      if (ctx) {
        const now = ctx.currentTime;
        gain.gain.cancelScheduledValues?.(now);
        gain.gain.setValueAtTime(0.0001, now);
      }
      osc.stop();
    } catch {
      // Oscillator may have already ended.
    }
    try {
      osc.disconnect();
      gain.disconnect();
    } catch {
      // Ignore cleanup errors.
    }
  }
  ringActiveNodes = [];
}

function playRingBurst(ctx: AudioContext): void {
  stopRingNodes();
  const start = ctx.currentTime;
  const durationSec = 0.85;
  const peakGain = 0.024;
  // Gentle dual-tone ringback (440 Hz + 480 Hz) with smooth attack/release.
  for (const freq of [440, 480]) {
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = 'sine';
    osc.frequency.setValueAtTime(freq, start);
    gain.gain.setValueAtTime(0.0001, start);
    gain.gain.exponentialRampToValueAtTime(peakGain, start + 0.035);
    gain.gain.setValueAtTime(peakGain, start + durationSec - 0.06);
    gain.gain.exponentialRampToValueAtTime(0.0001, start + durationSec);
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start(start);
    osc.stop(start + durationSec + 0.02);
    ringActiveNodes.push({ osc, gain });
  }
}

/** Play a subtle repeating phone ringback tone while a live call is dialing. */
export function startDialTone(): void {
  stopDialTone();
  if (!isSoundsEnabled()) return;
  const ctx = getContext();
  if (!ctx) return;
  playRingBurst(ctx);
  ringTimer = setInterval(() => {
    if (!isSoundsEnabled()) {
      stopDialTone();
      return;
    }
    const activeCtx = getContext();
    if (!activeCtx) {
      stopDialTone();
      return;
    }
    playRingBurst(activeCtx);
  }, 3000);
}

/** Immediately stop any active dialing ringback tone and release nodes. */
export function stopDialTone(): void {
  if (ringTimer !== null) {
    clearInterval(ringTimer);
    ringTimer = null;
  }
  stopRingNodes();
}

/** Warm ascending three-note chime confirming a live call connected and is ready. */
export function playConnectedChime(): void {
  if (!isSoundsEnabled()) return;
  const ctx = getContext();
  if (!ctx) return;
  const notes: Array<[number, number, number]> = [
    [523.25, 0, 0.08],
    [659.25, 0.075, 0.08],
    [783.99, 0.15, 0.13],
  ];
  for (const [freq, delay, duration] of notes) {
    const start = ctx.currentTime + delay;
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = 'sine';
    osc.frequency.setValueAtTime(freq, start);
    gain.gain.setValueAtTime(0.0001, start);
    gain.gain.exponentialRampToValueAtTime(0.045, start + 0.015);
    gain.gain.exponentialRampToValueAtTime(0.0001, start + duration);
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start(start);
    osc.stop(start + duration + 0.015);
  }
}
