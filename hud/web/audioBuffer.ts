/**
 * Click-free playout scheduler and soft speaker-echo ducking for Desktop WebRTC
 * PCM frames forwarded from Rust `cpal`. Pure TypeScript so Node unit tests can
 * verify jitter/underrun/drift/echo behavior deterministically without WebView2.
 */

export const FRAME_DURATION_SEC = 0.02;
export const JITTER_HEADROOM_SEC = 0.056;
export const DRIFT_TRIM_SEC = 0.16;
export const SILENCE_RMS_THRESHOLD = 0.0015;
export const MIN_QUIET_FRAMES_FOR_TRIM = 6;
export const MAX_BACKLOG_SEC = 0.8;
export const ECHO_HANGOVER_MS = 260;

export interface ScheduleDecision {
  start: number;
  fadeIn: boolean;
  skip: boolean;
  backlog: boolean;
  underrun: boolean;
}

/**
 * Schedules 20 ms PCM buffers onto a Web Audio timeline with enough jitter
 * headroom for WebView2 UI stalls and WASAPI bursts, silent-frame clock-drift
 * trimming (e.g. RDP virtual mic running slightly faster than AudioContext),
 * and smooth fade-in on recovery so gaps never inject clicks into Realtime ASR.
 */
export class PcmPlayoutPlanner {
  endsAt = 0;
  underruns = 0;
  backlogDrops = 0;
  driftTrims = 0;
  scheduledFrames = 0;
  private peakRms = 0;
  private noiseFloor = Infinity;
  private quietStreak = 0;
  private sinceLastTrim = 0;

  reset(): void {
    this.endsAt = 0;
    this.peakRms = 0;
    this.noiseFloor = Infinity;
    this.quietStreak = 0;
    this.sinceLastTrim = 0;
  }

  private isSustainedSilence(micRms: number): boolean {
    if (micRms > this.peakRms) this.peakRms = micRms;
    else this.peakRms *= 0.999;
    if (micRms < this.noiseFloor) this.noiseFloor = micRms;
    else this.noiseFloor = this.noiseFloor * 0.995 + micRms * 0.005;

    // Never treat a single low-energy frame (e.g. quiet speech at 0.003 RMS right
    // after a delivery burst) as silence. Require digital zero or sustained
    // floor-level noise (<= SILENCE_RMS_THRESHOLD and near the tracked floor),
    // without requiring a fresh speech peak that decays during long AI replies.
    const floorSilence =
      micRms === 0 ||
      (micRms <= SILENCE_RMS_THRESHOLD && micRms <= this.noiseFloor * 1.35);
    if (floorSilence) {
      this.quietStreak += 1;
    } else {
      this.quietStreak = 0;
    }
    this.sinceLastTrim += 1;
    return this.quietStreak >= MIN_QUIET_FRAMES_FOR_TRIM && this.sinceLastTrim >= 2;
  }

  schedule(nowSec: number, micRms = 1): ScheduleDecision {
    const queued = this.endsAt > 0 ? this.endsAt - nowSec : 0;
    if (queued > MAX_BACKLOG_SEC) {
      this.backlogDrops += 1;
      return { start: this.endsAt, fadeIn: false, skip: false, backlog: true, underrun: false };
    }
    const trimmable = this.isSustainedSilence(micRms);
    // Gently bleed off small clock-skew buildup (e.g. +0.5% RDP mic vs AudioContext)
    // only on confirmed sustained silence so quiet speech frames are never clipped
    // and long calls never drift into a false backlog disconnect.
    if (queued > DRIFT_TRIM_SEC && trimmable) {
      this.driftTrims += 1;
      this.sinceLastTrim = 0;
      return { start: this.endsAt, fadeIn: false, skip: true, backlog: false, underrun: false };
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
    return { start, fadeIn: fresh || underrun, skip: false, backlog: false, underrun };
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
