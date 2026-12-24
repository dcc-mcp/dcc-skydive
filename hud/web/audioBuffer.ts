/**
 * Click-free playout scheduler and soft speaker-echo ducking for Desktop WebRTC
 * PCM frames forwarded from Rust `cpal`. Pure TypeScript so Node unit tests can
 * verify jitter/underrun/echo behavior deterministically without WebView2.
 */

export const FRAME_DURATION_SEC = 0.02;
export const JITTER_HEADROOM_SEC = 0.036;
export const MAX_BACKLOG_SEC = 0.24;
export const ECHO_HANGOVER_MS = 260;

export interface ScheduleDecision {
  start: number;
  fadeIn: boolean;
  backlog: boolean;
  underrun: boolean;
}

/**
 * Schedules 20 ms PCM buffers onto a Web Audio timeline with enough jitter
 * headroom for WebView2 UI stalls and smooth fade-in on recovery so gaps never
 * inject step-function clicks into upstream Realtime ASR.
 */
export class PcmPlayoutPlanner {
  endsAt = 0;
  underruns = 0;
  backlogDrops = 0;
  scheduledFrames = 0;

  reset(): void {
    this.endsAt = 0;
  }

  schedule(nowSec: number): ScheduleDecision {
    if (this.endsAt > nowSec + MAX_BACKLOG_SEC) {
      this.backlogDrops += 1;
      return { start: this.endsAt, fadeIn: false, backlog: true, underrun: false };
    }
    const fresh = this.endsAt === 0;
    const underrun = !fresh && nowSec > this.endsAt - 0.002;
    let start: number;
    if (fresh || underrun) {
      if (underrun) this.underruns += 1;
      start = nowSec + JITTER_HEADROOM_SEC;
    } else {
      start = this.endsAt;
    }
    this.endsAt = start + FRAME_DURATION_SEC;
    this.scheduledFrames += 1;
    return { start, fadeIn: fresh || underrun, backlog: false, underrun };
  }
}

/**
 * Half-duplex echo guard for raw Rust-captured mic streams where Chromium's
 * getUserMedia AEC is not in the capture path. Attenuates mic frames while
 * remote TTS is audible on speakers (plus a brief room-reverb hangover), while
 * allowing strong close-talk speech to punch through for barge-in.
 */
export class EchoGate {
  private lastAudibleAt = -Infinity;
  private peakOutputRms = 0;
  duckedFrames = 0;
  bargeInFrames = 0;

  noteOutput(rms: number, nowMs: number, audible: boolean): void {
    if (audible) {
      this.lastAudibleAt = nowMs;
      this.peakOutputRms = Math.max(rms, this.peakOutputRms * 0.85);
    } else if (nowMs - this.lastAudibleAt > ECHO_HANGOVER_MS) {
      this.peakOutputRms = 0;
    }
  }

  reset(): void {
    this.lastAudibleAt = -Infinity;
    this.peakOutputRms = 0;
  }

  gain(micRms: number, nowMs: number): number {
    if (nowMs - this.lastAudibleAt > ECHO_HANGOVER_MS) {
      return 1;
    }
    const bargeThreshold = Math.max(0.065, this.peakOutputRms * 1.8);
    if (micRms >= bargeThreshold) {
      this.bargeInFrames += 1;
      return 1;
    }
    this.duckedFrames += 1;
    return 0.06;
  }
}

/** Apply a linear 2 ms (96-sample @ 48 kHz) fade-in to prevent step clicks. */
export function applyFadeIn(pcm: Float32Array, samples = 96): void {
  const n = Math.min(samples, pcm.length);
  for (let i = 0; i < n; i++) {
    pcm[i] *= i / n;
  }
}
