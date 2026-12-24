/**
 * Context-aware, non-repetitive conversational voice replies for local TTS and
 * the floating Buddy status pill. Keeps acknowledgements brief, human, and tied
 * to what the user actually asked—avoiding robotic repeated "收到了" phrasing.
 */

const KNOWN_APPS: Array<[RegExp, string]> = [
  [/blender|布兰德|布伦德|布兰达|布兰迪/i, 'Blender'],
  [/maya|玛雅/i, 'Maya'],
  [/houdini|胡迪尼/i, 'Houdini'],
  [/3ds\s*max|3d\s*max/i, '3ds Max'],
  [/unreal|虚幻/i, 'Unreal'],
  [/photoshop|\bps\b/i, 'Photoshop'],
  [/nuke/i, 'Nuke'],
  [/powerpoint|\bppt\b|幻灯片|演示文稿/i, 'PowerPoint'],
  [/excel|表格/i, 'Excel'],
  [/\bword\b|文档/i, 'Word'],
  [/chrome|谷歌浏览器/i, 'Chrome'],
  [/\bedge\b/i, 'Edge'],
  [/浏览器/i, '浏览器'],
  [/notepad|记事本/i, '记事本'],
  [/calculator|计算器/i, '计算器'],
  [/mspaint|画图/i, '画图'],
]

function detectApp(text: string): string {
  for (const [pattern, name] of KNOWN_APPS) {
    if (pattern.test(text)) return name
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
  if (/[?？]$/.test(t)) return true
  return /^(什么是|为什么|怎么|如何|能不能|可以吗|有没有|介绍一下|帮我查|帮我看看|告诉我|what\b|why\b|how\b|can you\b|is there\b)/i.test(
    t,
  )
}

function isOpenIntent(text: string): boolean {
  return /^(帮我|请)?(打开|启动|开一下|切到|切换到|回到|open\b|launch\b|start\b|switch to\b)/i.test(
    text.trim(),
  )
}

function isActionIntent(text: string): boolean {
  return /(创建|新建|生成|做一个|建一个|画一个|添加|加上|改一下|改成|换成|设置|调整|点击|点一下|勾选|关闭|保存|导出|删除|移动|缩放|旋转|create\b|make\b|add\b|click\b|set\b|change\b|save\b|export\b)/i.test(
    text,
  )
}

export class SpeechStyle {
  private lastByBucket = new Map<string, number>()
  private lastAckApp = ''
  private lastAckAt = -Infinity
  private now: () => number

  constructor(now: () => number = () => Date.now()) {
    this.now = now
  }

  private pick(bucket: string, options: string[]): string {
    if (!options.length) return ''
    if (options.length === 1) return options[0]
    const prev = this.lastByBucket.get(bucket)
    const next = prev === undefined ? 0 : (prev + 1) % options.length
    this.lastByBucket.set(bucket, next)
    return options[next]
  }

  greeting(rtc: boolean): { spoken: string; notice: string; pill: string } {
    if (rtc) {
      return {
        spoken: '',
        notice: '已接通，直接说就行。',
        pill: '已接通，请说',
      }
    }
    const spoken = this.pick('greet', [
      '我在，直接说就行。',
      '在听呢，请说。',
      '你好，想做什么直接告诉我。',
    ])
    return {
      spoken,
      notice: spoken,
      pill: '在听呢，请说',
    }
  }

  ack(userText: string): { spoken: string; pill: string } {
    const raw = (userText || '').trim()
    const app = detectApp(raw)
    this.lastAckApp = app
    this.lastAckAt = this.now()

    if (raw && isEnglishText(raw)) {
      if (isOpenIntent(raw) && app) {
        return {
          spoken: this.pick('en-open', [`Opening ${app}.`, `Sure, opening ${app}.`]),
          pill: `正在打开 ${app}…`,
        }
      }
      if (isQuestionText(raw)) {
        return {
          spoken: this.pick('en-q', ['Let me check.', 'One moment, checking.']),
          pill: '正在查找…',
        }
      }
      return {
        spoken: this.pick('en-act', ['On it.', 'Sure, right away.', 'Working on it.']),
        pill: app ? `正在处理 ${app}…` : '处理中…',
      }
    }

    if (isOpenIntent(raw) && app) {
      return {
        spoken: this.pick('zh-open', [
          `好，这就打开 ${app}。`,
          `行，马上帮你开 ${app}。`,
          `好的，这就切到 ${app}。`,
        ]),
        pill: `正在打开 ${app}…`,
      }
    }

    if (isQuestionText(raw)) {
      return {
        spoken: this.pick('zh-q', [
          '我看看，马上告诉你。',
          '好，我来查一下。',
          '嗯，我想一下。',
        ]),
        pill: '思考中…',
      }
    }

    if (app && isActionIntent(raw)) {
      return {
        spoken: this.pick('zh-app-act', [
          `好，马上在 ${app} 里处理。`,
          `行，这就去 ${app} 里弄。`,
          `没问题，先帮你处理 ${app}。`,
        ]),
        pill: `正在处理 ${app}…`,
      }
    }

    if (isActionIntent(raw)) {
      return {
        spoken: this.pick('zh-act', [
          '好，这就帮你弄。',
          '没问题，马上开始。',
          '行，这就安排。',
          '好的，马上处理。',
        ]),
        pill: '正在处理…',
      }
    }

    return {
      spoken: this.pick('zh-gen', [
        '好，我来看看。',
        '嗯，马上处理。',
        '行，这就帮你看。',
      ]),
      pill: '正在理解…',
    }
  }

  /**
   * Spoken announcement when computer-use locks onto an app window.
   * Suppressed when we just announced the same app a moment ago so the assistant
   * never stutters or repeats itself back-to-back.
   */
  bound(appName: string): { spoken: string; pill: string } {
    const clean = (appName || '').trim()
    const elapsed = this.now() - this.lastAckAt
    const sameAppFresh =
      clean &&
      this.lastAckApp &&
      clean.toLowerCase().includes(this.lastAckApp.toLowerCase()) &&
      elapsed < 5000
    const pill = clean ? `操控 ${clean} 中` : '正在操控'
    if (!clean || sameAppFresh) {
      return { spoken: '', pill }
    }
    return {
      spoken: this.pick('bound', [
        `切到 ${clean} 了，开始动手。`,
        `已经进到 ${clean}，这就操作。`,
        `${clean} 准备好了，马上开始。`,
      ]),
      pill,
    }
  }

  consent(pendingPlan: boolean): string {
    if (pendingPlan) {
      return this.pick('consent-plan', [
        '准备好了，确认一下我就继续。',
        '计划好了，你点下确认我就动手。',
      ])
    }
    return this.pick('consent-req', [
      '这一步需要你确认一下。',
      '需要你授权一下，点确认我就继续。',
    ])
  }

  focusReview(): string {
    return this.pick('focus', [
      '窗口切走了，点下确认我就接着做。',
      '目标窗口变了，你核对一下我就继续。',
    ])
  }

  stopped(paused: boolean, uncertain: boolean): string {
    if (uncertain) return '已经停下了，刚才那一步建议你核对一下。'
    if (paused) return this.pick('pause', ['好，先暂停一下。', '行，先停在这。'])
    return this.pick('stop', ['好，停下来了。', '行，已经停了。'])
  }

  /** Only speak meaningful milestones; stay quiet on noisy internal ticks. */
  shouldSpeakComputerStatus(msg: string): boolean {
    const t = (msg || '').trim()
    if (!t) return false
    if (
      /^(正在查看窗口|正在分析|正在等待|正在识别|正在准备|正在截图|步骤\s*\d|画面|已发送|已下发)/.test(
        t,
      )
    ) {
      return false
    }
    return /(正在打开|正在启动|等待你|请先|需要|切换|完成)/.test(t)
  }
}
