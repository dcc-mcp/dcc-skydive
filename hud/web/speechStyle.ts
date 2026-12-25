/**
 * Context-aware, non-repetitive conversational voice replies for local TTS and
 * the floating Buddy status pill. Keeps acknowledgements brief, human, and tied
 * to what the user actually asked—avoiding robotic repeated phrasing.
 */

declare global {
  interface Window {
    t?: (key: string, params?: Record<string, unknown>) => string
    tList?: (key: string, params?: Record<string, unknown>) => string[]
    i18nLocale?: string
  }
}

export interface SpeechTranslator {
  t: (key: string, params?: Record<string, unknown>) => string
  tList: (key: string, params?: Record<string, unknown>) => string[]
}

const defaultTranslator: SpeechTranslator = {
  t: (key, params) => {
    const fn = typeof window !== 'undefined' ? window.t : undefined
    return fn ? fn(key, params) : key
  },
  tList: (key, params) => {
    const fn = typeof window !== 'undefined' ? window.tList : undefined
    return fn ? fn(key, params) : [key]
  },
}

const KNOWN_APPS: Array<[RegExp, string, boolean]> = [
  [/blender|布兰德|布伦德|布兰达|布兰迪/i, 'Blender', false], // i18n-allow
  [/maya|玛雅/i, 'Maya', false], // i18n-allow
  [/houdini|胡迪尼/i, 'Houdini', false], // i18n-allow
  [/3ds\s*max|3d\s*max/i, '3ds Max', false],
  [/unreal|虚幻/i, 'Unreal', false], // i18n-allow
  [/photoshop|\bps\b/i, 'Photoshop', false],
  [/nuke/i, 'Nuke', false],
  [/powerpoint|\bppt\b|幻灯片|演示文稿/i, 'PowerPoint', false], // i18n-allow
  [/excel|表格/i, 'Excel', false], // i18n-allow
  [/\bword\b|文档/i, 'Word', false], // i18n-allow
  [/chrome|谷歌浏览器/i, 'Chrome', false], // i18n-allow
  [/\bedge\b/i, 'Edge', false],
  [/browser|浏览器/i, 'speech.app.browser', true], // i18n-allow
  [/notepad|记事本/i, 'speech.app.notepad', true], // i18n-allow
  [/calculator|计算器/i, 'speech.app.calculator', true], // i18n-allow
  [/mspaint|paint|画图/i, 'speech.app.paint', true], // i18n-allow
]

function detectApp(text: string, tr: SpeechTranslator): string {
  for (const [pattern, name, isKey] of KNOWN_APPS) {
    if (pattern.test(text)) return isKey ? tr.t(name) : name
  }
  return ''
}

function isEnglishText(text: string): boolean {
  let cjk = 0
  let latin = 0
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0
    if (code >= 0x4e00 && code <= 0x9fff) cjk += 1
    else if ((code >= 65 && code <= 90) || (code >= 97 && code <= 122)) latin += 1
  }
  return cjk === 0 && latin >= 3
}

function isQuestionText(text: string): boolean {
  const t = text.trim()
  if (/[?？]$/.test(t)) return true // i18n-allow
  return /^(什么是|为什么|怎么|如何|能不能|可以吗|有没有|介绍一下|帮我查|帮我看看|告诉我|what\b|why\b|how\b|can you\b|is there\b)/i.test( // i18n-allow
    t,
  )
}

function isOpenIntent(text: string): boolean {
  return /^(帮我|请)?(打开|启动|开一下|切到|切换到|回到|open\b|launch\b|start\b|switch to\b)/i.test( // i18n-allow
    text.trim(),
  )
}

function isActionIntent(text: string): boolean {
  return /(创建|新建|生成|做一个|建一个|画一个|添加|加上|改一下|改成|换成|设置|调整|点击|点一下|勾选|关闭|保存|导出|删除|移动|缩放|旋转|create\b|make\b|add\b|click\b|set\b|change\b|save\b|export\b)/i.test( // i18n-allow
    text,
  )
}

export class SpeechStyle {
  private lastByBucket = new Map<string, number>()
  private lastAckApp = ''
  private lastAckAt = -Infinity
  private now: () => number
  private tr: SpeechTranslator

  constructor(now: () => number = () => Date.now(), translator: SpeechTranslator = defaultTranslator) {
    this.now = now
    this.tr = translator
  }

  private pick(bucket: string, options: string[]): string {
    if (!options.length) return ''
    if (options.length === 1) return options[0]
    const prev = this.lastByBucket.get(bucket)
    const next = prev === undefined ? 0 : (prev + 1) % options.length
    this.lastByBucket.set(bucket, next)
    return options[next]
  }

  /** Record that an acknowledgement was actually spoken (not cancelled during the delay window). */
  markAckSpoken(app: string): void {
    this.lastAckApp = app
    this.lastAckAt = this.now()
  }

  greeting(rtc: boolean): { spoken: string; notice: string; pill: string } {
    if (rtc) {
      return {
        spoken: '',
        notice: this.tr.t('speech.greet.rtc_notice'),
        pill: this.tr.t('speech.pill.connected'),
      }
    }
    const spoken = this.pick('greet', this.tr.tList('speech.greet.local'))
    return {
      spoken,
      notice: spoken,
      pill: this.tr.t('speech.pill.listening'),
    }
  }

  ack(userText: string): { spoken: string; pill: string; app: string } {
    const raw = (userText || '').trim()
    const app = detectApp(raw, this.tr)

    if (raw && isEnglishText(raw)) {
      if (isOpenIntent(raw) && app) {
        return {
          spoken: this.pick('en-open', this.tr.tList('speech.ack.en_open', { app })),
          pill: this.tr.t('speech.pill.opening', { app }),
          app,
        }
      }
      if (isQuestionText(raw)) {
        return {
          spoken: this.pick('en-q', this.tr.tList('speech.ack.en_question')),
          pill: this.tr.t('speech.pill.searching'),
          app,
        }
      }
      return {
        spoken: this.pick('en-act', this.tr.tList('speech.ack.en_action')),
        pill: app ? this.tr.t('speech.pill.working_app', { app }) : this.tr.t('speech.pill.working'),
        app,
      }
    }

    if (isOpenIntent(raw) && app) {
      return {
        spoken: this.pick('open', this.tr.tList('speech.ack.open', { app })),
        pill: this.tr.t('speech.pill.opening', { app }),
        app,
      }
    }

    if (isQuestionText(raw)) {
      return {
        spoken: this.pick('q', this.tr.tList('speech.ack.question')),
        pill: this.tr.t('speech.pill.thinking'),
        app,
      }
    }

    if (app && isActionIntent(raw)) {
      return {
        spoken: this.pick('app-act', this.tr.tList('speech.ack.app_action', { app })),
        pill: this.tr.t('speech.pill.working_app', { app }),
        app,
      }
    }

    if (isActionIntent(raw)) {
      return {
        spoken: this.pick('act', this.tr.tList('speech.ack.action')),
        pill: this.tr.t('speech.pill.working'),
        app,
      }
    }

    return {
      spoken: this.pick('gen', this.tr.tList('speech.ack.generic')),
      pill: this.tr.t('speech.pill.understanding'),
      app,
    }
  }

  /**
   * Spoken announcement when computer-use locks onto an app window.
   * Suppressed only when an acknowledgement for the same app was actually spoken
   * a moment ago so the assistant never repeats itself back-to-back.
   */
  bound(appName: string): { spoken: string; pill: string } {
    const clean = (appName || '').trim()
    const elapsed = this.now() - this.lastAckAt
    const sameAppFresh =
      clean &&
      this.lastAckApp &&
      clean.toLowerCase().includes(this.lastAckApp.toLowerCase()) &&
      elapsed < 5000
    const pill = clean ? this.tr.t('speech.pill.acting_app', { app: clean }) : this.tr.t('speech.pill.acting')
    if (!clean || sameAppFresh) {
      return { spoken: '', pill }
    }
    return {
      spoken: this.pick('bound', this.tr.tList('speech.bound', { app: clean })),
      pill,
    }
  }

  consent(pendingPlan: boolean): string {
    if (pendingPlan) {
      return this.pick('consent-plan', this.tr.tList('speech.consent.plan'))
    }
    return this.pick('consent-req', this.tr.tList('speech.consent.request'))
  }

  focusReview(): string {
    return this.pick('focus', this.tr.tList('speech.focus_review'))
  }

  stopped(paused: boolean, uncertain: boolean): string {
    if (uncertain) return this.tr.t('speech.stopped.uncertain')
    if (paused) return this.pick('pause', this.tr.tList('speech.stopped.paused'))
    return this.pick('stop', this.tr.tList('speech.stopped.stopped'))
  }

  /** Only speak meaningful milestones; stay quiet on noisy internal ticks. */
  shouldSpeakComputerStatus(msg: string): boolean {
    const t = (msg || '').trim()
    if (!t) return false
    if (
      /^(正在查看窗口|正在分析|正在等待|正在识别|正在准备|正在截图|步骤\s*\d|画面|已发送|已下发|checking\b|analyzing\b|waiting\b|recognizing\b|preparing\b|capturing\b|step\s*\d|screen\b|sent\b|dispatched\b)/i.test( // i18n-allow
        t,
      )
    ) {
      return false
    }
    return /(正在打开|正在启动|等待你|请先|需要|切换|完成|opening\b|launching\b|waiting for\b|please\b|need\b|switch|done|complete)/i.test( // i18n-allow
      t,
    )
  }
}
