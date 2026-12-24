/**
 * Zero-footprint local voice feedback (phone-call style TTS) powered by the
 * WebView's built-in SpeechSynthesis engine (Windows OneCore Yaoyao/Huihui/Kangkang,
 * macOS AVSpeechSynthesizer). Zero extra model downloads, < 80 ms start latency,
 * 100% offline, with speech summarization, orb pulse callbacks, and instant barge-in.
 */

export interface VoiceLike {
  name: string;
  lang: string;
  default?: boolean;
}

export interface UtteranceLike {
  text: string;
  lang: string;
  rate: number;
  pitch: number;
  volume: number;
  voice: VoiceLike | null;
  onstart: (() => void) | null;
  onend: (() => void) | null;
  onerror: (() => void) | null;
}

export interface SpeechSynthLike {
  getVoices: () => VoiceLike[];
  speak: (utterance: UtteranceLike) => void;
  cancel: () => void;
  speaking?: boolean;
}

export interface LocalSpeechHooks {
  synth?: SpeechSynthLike | null;
  createUtterance?: (text: string) => UtteranceLike;
  onStateChange?: (speaking: boolean) => void;
  onLevel?: (level: number) => void;
  now?: () => number;
  setIntervalFn?: (cb: () => void, ms: number) => number;
  clearIntervalFn?: (id: number) => void;
  setTimeoutFn?: (cb: () => void, ms: number) => number;
  clearTimeoutFn?: (id: number) => void;
}

export interface SpeakOptions {
  /** 'high' interrupts any current speech immediately (results, errors, questions). */
  priority?: 'low' | 'normal' | 'high';
  /** Minimum ms between low/normal progress updates so the assistant never chatters. */
  minGapMs?: number;
  /** Force interrupting an in-flight utterance even for non-high priority. */
  interrupt?: boolean;
}

const MAX_SPOKEN_CHARS = 76;

/**
 * Condense HUD status/result/error text into crisp, natural phone-call speech.
 * Strips JSON blobs, Windows/Unix paths, URLs, PIDs, markdown, and noisy labels.
 */
export function summarizeForSpeech(raw: string): string {
  if (!raw) return '';
  let text = raw.trim();
  if (!text) return '';
  // Strip pure JSON payloads that leaked into UI messages
  if ((text.startsWith('{') && text.endsWith('}')) || (text.startsWith('[') && text.endsWith(']'))) {
    try {
      const parsed = JSON.parse(text) as Record<string, unknown>;
      const candidate = parsed.ask ?? parsed.message ?? parsed.text ?? parsed.evidence;
      if (typeof candidate === 'string' && candidate.trim()) {
        text = candidate.trim();
      } else {
        return '';
      }
    } catch {
      return '';
    }
  }
  text = text
    .replace(/^(模型回复|未操作|画面复核|当前画面|正在执行|回复失败|已完成|已暂停|需核对)\s*·\s*/u, '')
    .replace(/\s*·\s*\d+\s*次操作$/u, '')
    .replace(/\s*·\s*PID\s*\d+(\s*\/\s*HWND\s*\d+)?/gi, '')
    .replace(/[（(][^）)]*exit code[^）)]*[）)]/gi, '')
    .replace(/https?:\/\/\S+/gi, '')
    .replace(/[A-Za-z]:\\[^\s，。,；;)]+/g, '')
    .replace(/\/(?:Users|home|var|tmp|opt)\/[^\s，。,；;)]+/g, '')
    .replace(/[`*_#]+/g, '')
    .replace(/\s*·\s*/g, '，')
    .replace(/\s+/g, ' ')
    .trim();
  if (!text) return '';
  // Prefer the first 1-2 natural sentences if long
  const chars = Array.from(text);
  if (chars.length > MAX_SPOKEN_CHARS) {
    const slice = chars.slice(0, MAX_SPOKEN_CHARS).join('');
    const lastStop = Math.max(
      slice.lastIndexOf('。'),
      slice.lastIndexOf('！'),
      slice.lastIndexOf('？'),
      slice.lastIndexOf('，'),
      slice.lastIndexOf('. '),
    );
    text = lastStop >= 16 ? slice.slice(0, lastStop + 1).trim() : slice.trim();
  }
  return text;
}

function isMostlyEnglish(text: string): boolean {
  let cjk = 0;
  let latin = 0;
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (code >= 0x4e00 && code <= 0x9fff) cjk += 1;
    else if ((code >= 65 && code <= 90) || (code >= 97 && code <= 122)) latin += 1;
  }
  return cjk === 0 && latin >= 3;
}

/** Pick the most natural installed OneCore/OS voice for Chinese or English text. */
export function pickVoice(voices: VoiceLike[], text: string): VoiceLike | null {
  if (!voices.length) return null;
  if (isMostlyEnglish(text)) {
    const en = voices.filter((v) => /^en[-_]/i.test(v.lang));
    return (
      en.find((v) => /aria|jenny|guy|natural|online/i.test(v.name)) ??
      en.find((v) => /zira|david|samantha/i.test(v.name)) ??
      en[0] ??
      null
    );
  }
  const zh = voices.filter((v) => /^zh([-_](cn|hans|sg))?$/i.test(v.lang) || /^zh/i.test(v.lang));
  return (
    zh.find((v) => /xiaoxiao|yunxi|natural|online/i.test(v.name)) ??
    zh.find((v) => /yaoyao/i.test(v.name)) ??
    zh.find((v) => /huihui/i.test(v.name)) ??
    zh.find((v) => /kangkang|tingting|sinji/i.test(v.name)) ??
    zh[0] ??
    null
  );
}

export class LocalVoiceSpeaker {
  private synth: SpeechSynthLike | null;
  private createUtterance: (text: string) => UtteranceLike;
  private onStateChange?: (speaking: boolean) => void;
  private onLevel?: (level: number) => void;
  private now: () => number;
  private setIntervalFn: (cb: () => void, ms: number) => number;
  private clearIntervalFn: (id: number) => void;
  private setTimeoutFn: (cb: () => void, ms: number) => number;
  private clearTimeoutFn: (id: number) => void;

  private muted = false;
  private speaking = false;
  private lastLowAt = -Infinity;
  private lastText = '';
  private lastSpokenAt = -Infinity;
  private generation = 0;
  private pulseTimer: number | null = null;
  private pendingAckTimer: number | null = null;
  private pulsePhase = 0;

  constructor(hooks: LocalSpeechHooks = {}) {
    const globalSynth =
      typeof window !== 'undefined' && 'speechSynthesis' in window
        ? (window.speechSynthesis as unknown as SpeechSynthLike)
        : null;
    this.synth = hooks.synth !== undefined ? hooks.synth : globalSynth;
    this.createUtterance =
      hooks.createUtterance ??
      ((text: string) => new SpeechSynthesisUtterance(text) as unknown as UtteranceLike);
    this.onStateChange = hooks.onStateChange;
    this.onLevel = hooks.onLevel;
    this.now = hooks.now ?? (() => Date.now());
    this.setIntervalFn =
      hooks.setIntervalFn ??
      ((cb, ms) => (typeof window !== 'undefined' ? window.setInterval(cb, ms) : 0));
    this.clearIntervalFn =
      hooks.clearIntervalFn ??
      ((id) => {
        if (typeof window !== 'undefined') window.clearInterval(id);
      });
    this.setTimeoutFn =
      hooks.setTimeoutFn ??
      ((cb, ms) => (typeof window !== 'undefined' ? window.setTimeout(cb, ms) : 0));
    this.clearTimeoutFn =
      hooks.clearTimeoutFn ??
      ((id) => {
        if (typeof window !== 'undefined') window.clearTimeout(id);
      });
  }

  setMuted(muted: boolean): void {
    this.muted = muted;
    if (muted) this.stop();
  }

  isSpeaking(): boolean {
    return this.speaking;
  }

  private setSpeaking(active: boolean): void {
    if (this.speaking === active) return;
    this.speaking = active;
    if (active) {
      this.pulsePhase = 0;
      if (this.pulseTimer === null && this.onLevel) {
        this.pulseTimer = this.setIntervalFn(() => {
          if (!this.speaking) return;
          this.pulsePhase += 0.55;
          const level = 0.045 + 0.035 * Math.abs(Math.sin(this.pulsePhase)) + 0.015 * Math.abs(Math.sin(this.pulsePhase * 2.3));
          this.onLevel?.(level);
        }, 65);
      }
    } else if (this.pulseTimer !== null) {
      this.clearIntervalFn(this.pulseTimer);
      this.pulseTimer = null;
    }
    this.onStateChange?.(active);
  }

  cancelPendingAck(): void {
    if (this.pendingAckTimer !== null) {
      this.clearTimeoutFn(this.pendingAckTimer);
      this.pendingAckTimer = null;
    }
  }

  /**
   * Queue a brief conversational acknowledgement after a short grace window
   * (~220 ms). If the real answer, direct action, or window lock arrives within
   * that window, `cancelPendingAck()` suppresses the filler completely.
   */
  scheduleAck(raw: string, delayMs = 220, opts: SpeakOptions = {}): void {
    this.cancelPendingAck();
    if (this.muted || !this.synth || !raw) return;
    if (delayMs <= 0) {
      this.speak(raw, { priority: 'normal', ...opts });
      return;
    }
    this.pendingAckTimer = this.setTimeoutFn(() => {
      this.pendingAckTimer = null;
      this.speak(raw, { priority: 'normal', ...opts });
    }, delayMs);
  }

  stop(): void {
    this.cancelPendingAck();
    this.generation += 1;
    try {
      this.synth?.cancel();
    } catch {
      // Ignore WebView cleanup errors.
    }
    this.setSpeaking(false);
  }

  speak(raw: string, opts: SpeakOptions = {}): boolean {
    if (this.muted || !this.synth) return false;
    const text = summarizeForSpeech(raw);
    if (!text) return false;
    const priority = opts.priority ?? 'normal';
    const ts = this.now();

    // Any real speech supersedes a pending delayed thinking filler.
    this.cancelPendingAck();

    // Deduplicate identical phrase within 3.2 s
    if (text === this.lastText && ts - this.lastSpokenAt < 3200) return false;

    // Never chop off an in-flight sentence for routine progress updates;
    // only high-priority replies/results/errors or explicit interrupts preempt.
    if (priority === 'low') {
      const minGap = opts.minGapMs ?? 3600;
      if (this.speaking || ts - this.lastLowAt < minGap) return false;
      this.lastLowAt = ts;
    } else if (priority === 'normal') {
      if (this.speaking && !opts.interrupt) return false;
      if (opts.minGapMs && ts - this.lastSpokenAt < opts.minGapMs) return false;
    }

    const gen = ++this.generation;
    if (this.speaking || priority === 'high' || opts.interrupt) {
      try {
        this.synth.cancel();
      } catch {
        // Ignore cancel errors.
      }
    }
    const utter = this.createUtterance(text);
    const voices = this.synth.getVoices?.() ?? [];
    const voice = pickVoice(voices, text);
    const english = isMostlyEnglish(text);
    utter.voice = voice;
    utter.lang = voice?.lang || (english ? 'en-US' : 'zh-CN');
    utter.rate = english ? 1.05 : 1.02;
    utter.pitch = english ? 1.0 : 1.02;
    utter.volume = 0.95;

    utter.onstart = () => {
      if (this.generation === gen) this.setSpeaking(true);
    };
    const finish = () => {
      if (this.generation === gen) this.setSpeaking(false);
    };
    utter.onend = finish;
    utter.onerror = finish;

    this.lastText = text;
    this.lastSpokenAt = ts;
    // Mark speaking proactively so the Rust echo-guard arms BEFORE the first
    // audio syllable reaches the speakers (prevents self-triggering X-ASR).
    this.setSpeaking(true);
    try {
      this.synth.speak(utter);
      return true;
    } catch {
      this.setSpeaking(false);
      return false;
    }
  }
}
