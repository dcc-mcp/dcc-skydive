import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { runInNewContext } from 'node:vm'
import { transformSync } from 'esbuild'

const source = readFileSync(new URL('./localSpeech.ts', import.meta.url), 'utf8')
const { code } = transformSync(source, { loader: 'ts', format: 'esm' })
const { LocalVoiceSpeaker, summarizeForSpeech, splitIntoClauses, pickVoice } = await import(
  'data:text/javascript;base64,' + Buffer.from(code).toString('base64')
)

const styleSource = readFileSync(new URL('./speechStyle.ts', import.meta.url), 'utf8')
const { code: styleCode } = transformSync(styleSource, { loader: 'ts', format: 'esm' })
const { SpeechStyle } = await import(
  'data:text/javascript;base64,' + Buffer.from(styleCode).toString('base64')
)

function loadSpeechTranslator(locale) {
  const en = JSON.parse(readFileSync(new URL('../locales/en/speech.json', import.meta.url), 'utf8'))
  const over =
    locale === 'en'
      ? {}
      : JSON.parse(readFileSync(new URL(`../locales/${locale}/speech.json`, import.meta.url), 'utf8'))
  const messages = { ...en, ...over }
  const fill = (text, params) =>
    params ? text.replace(/\{(\w+)\}/g, (m, k) => (k in params ? String(params[k]) : m)) : text
  return {
    t: (key, params) => {
      const value = messages[key]
      const str = Array.isArray(value) ? value[0] : value
      return typeof str === 'string' ? fill(str, params) : key
    },
    tList: (key, params) => {
      const value = messages[key]
      const list = Array.isArray(value) ? value : typeof value === 'string' ? [value] : []
      return list.map((item) => fill(item, params))
    },
  }
}

test('summarizeForSpeech cleans technical prefixes, paths, URLs, and JSON wrappers', () => {
  assert.equal(summarizeForSpeech('模型回复 · 已打开 Blender · 3 次操作'), '已打开 Blender')
  assert.equal(summarizeForSpeech('Model reply · Opened Blender · 3 actions'), 'Opened Blender')
  assert.equal(
    summarizeForSpeech('{"ask":"你想把标题改成什么？"}'),
    '你想把标题改成什么？',
  )
  assert.equal(summarizeForSpeech('{"ready":true}'), '')
  assert.equal(
    summarizeForSpeech('路径 C:\\Users\\test\\file.blend 已保存 https://example.com/a'),
    '路径 已保存',
  )
  assert.equal(
    summarizeForSpeech('已完成 · **创建**了 `Cube`（exit code: 0）'),
    '创建了 Cube',
  )
})

test('pickVoice prefers natural Chinese OneCore voices for zh and English voices for en', () => {
  const voices = [
    { name: 'Microsoft Kangkang - Chinese (Simplified, PRC)', lang: 'zh-CN' },
    { name: 'Microsoft Yaoyao - Chinese (Simplified, PRC)', lang: 'zh-CN' },
    { name: 'Microsoft Zira Desktop - English (United States)', lang: 'en-US' },
  ]
  assert.equal(pickVoice(voices, '好，这就打开 Blender').name, 'Microsoft Yaoyao - Chinese (Simplified, PRC)')
  assert.equal(pickVoice(voices, 'Opening Blender now').name, 'Microsoft Zira Desktop - English (United States)')
})

test('LocalVoiceSpeaker respects mute, avoids mid-sentence normal preemption, cancels delayed acks, invokes onSpoken only when started, and preempts on high', () => {
  let cancelled = 0
  let spoken = []
  let activeUtterance = null
  const states = []
  let clock = 1000
  let scheduled = null
  let spokenMarks = 0
  const speaker = new LocalVoiceSpeaker({
    synth: {
      getVoices: () => [{ name: 'Microsoft Yaoyao', lang: 'zh-CN' }],
      speak: (u) => {
        activeUtterance = u
        spoken.push(u.text)
        u.onstart?.()
      },
      cancel: () => {
        cancelled += 1
      },
    },
    createUtterance: (text) => ({
      text,
      lang: 'zh-CN',
      rate: 1,
      pitch: 1,
      volume: 1,
      voice: null,
      onstart: null,
      onend: null,
      onerror: null,
    }),
    onStateChange: (s) => states.push(s),
    now: () => clock,
    setIntervalFn: () => 1,
    clearIntervalFn: () => {},
    setTimeoutFn: (cb) => {
      scheduled = cb
      return 7
    },
    clearTimeoutFn: () => {
      scheduled = null
    },
  })

  // Delayed ack gets suppressed when a fast result arrives first; onSpoken must NOT fire.
  speaker.scheduleAck('好，这就帮你弄。', 240, { onSpoken: () => { spokenMarks += 1 } })
  assert.ok(scheduled)
  assert.equal(speaker.speak('已经完成了', { priority: 'high' }), true)
  assert.equal(scheduled, null)
  assert.equal(spokenMarks, 0)
  assert.deepEqual(spoken, ['已经完成了'])

  // Finish previous utterance, then fire a delayed ack; onSpoken MUST fire when started.
  activeUtterance?.onend?.()
  clock += 3000
  speaker.scheduleAck('好，这就打开 Blender。', 240, { onSpoken: () => { spokenMarks += 1 } })
  assert.ok(scheduled)
  scheduled()
  assert.equal(spokenMarks, 1)
  assert.equal(speaker.isSpeaking(), true)

  // Another normal/low update must NOT chop off the in-flight ack mid-sentence
  clock += 300
  assert.equal(speaker.speak('切到 Blender 了，开始动手。', { priority: 'normal' }), false)
  assert.equal(speaker.speak('正在查看窗口', { priority: 'low' }), false)

  // High-priority result preempts cleanly
  clock += 500
  assert.equal(speaker.speak('Blender 已经打开了', { priority: 'high' }), true)
  assert.equal(spoken.at(-1), 'Blender 已经打开了')
  assert.ok(cancelled >= 2)

  // Barge-in stop cancels immediately and notifies state change
  speaker.stop()
  assert.equal(speaker.isSpeaking(), false)
  assert.equal(states.at(-1), false)

  // Finishing an old utterance after stop must not clobber state
  activeUtterance?.onend?.()
  assert.equal(speaker.isSpeaking(), false)

  // Muted speaker never speaks
  speaker.setMuted(true)
  clock += 5000
  assert.equal(speaker.speak('静音测试', { priority: 'high' }), false)
})

test('SpeechStyle adapts replies to context in zh-CN, rotates without repeating, and records ack history only when spoken', () => {
  let clock = 1000
  const style = new SpeechStyle(() => clock, loadSpeechTranslator('zh-CN'))

  const a1 = style.ack('打开 Blender 创建十个小球')
  assert.match(a1.spoken, /Blender/)
  assert.equal(a1.app, 'Blender')
  assert.doesNotMatch(a1.spoken, /收到/)

  // If the delayed ack was cancelled before speaking, bound() MUST still announce Blender.
  clock += 200
  const bUnspoken = style.bound('Blender 4.3')
  assert.match(bUnspoken.spoken, /Blender/)

  // Once the ack is actually spoken, binding to the same app within 5s stays quiet.
  style.markAckSpoken(a1.app)
  clock += 800
  assert.equal(style.bound('Blender 4.3').spoken, '')

  // Binding to a different app later speaks smoothly
  clock += 1000
  const bMaya = style.bound('Maya')
  assert.match(bMaya.spoken, /Maya/)

  // Consecutive actions never repeat the exact same phrase back-to-back
  const act1 = style.ack('创建一个立方体')
  const act2 = style.ack('把标题改成微软雅黑')
  assert.notEqual(act1.spoken, act2.spoken)
  assert.doesNotMatch(act1.spoken, /收到/)
  assert.doesNotMatch(act2.spoken, /收到/)

  // Questions get conversational lookup replies, and English stays English
  const q = style.ack('这个场景里有多少个物体？')
  assert.match(q.spoken, /看|查|想/)
  const en = style.ack('Open Blender and add a sphere')
  assert.match(en.spoken, /Blender/)

  // Internal visual loop ticks stay silent while real milestones speak
  assert.equal(style.shouldSpeakComputerStatus('正在查看窗口'), false)
  assert.equal(style.shouldSpeakComputerStatus('步骤 2：点击菜单'), false)
  assert.equal(style.shouldSpeakComputerStatus('正在打开 Blender'), true)
})

test('SpeechStyle produces natural English text for en locale catalog', () => {
  let clock = 1000
  const style = new SpeechStyle(() => clock, loadSpeechTranslator('en'))

  const greet = style.greeting(false)
  assert.ok(greet.spoken.length > 0)
  assert.doesNotMatch(greet.spoken, /[\u4e00-\u9fff]/)
  assert.doesNotMatch(greet.pill, /[\u4e00-\u9fff]/)

  const a1 = style.ack('Open Blender and create a sphere')
  assert.match(a1.spoken, /Blender/)
  assert.doesNotMatch(a1.pill, /[\u4e00-\u9fff]/)

  // Unspoken ack does not suppress bound announcement in en either
  assert.match(style.bound('Blender').spoken, /Blender/)
  style.markAckSpoken(a1.app)
  clock += 500
  assert.equal(style.bound('Blender').spoken, '')

  assert.equal(style.shouldSpeakComputerStatus('Checking window'), false)
  assert.equal(style.shouldSpeakComputerStatus('Opening Blender'), true)
  assert.doesNotMatch(style.stopped(true, false), /[\u4e00-\u9fff]/)
  assert.doesNotMatch(style.focusReview(), /[\u4e00-\u9fff]/)
})

test('splitIntoClauses and LocalVoiceSpeaker stream multi-clause replies sequentially and drop queue on stop', () => {
  const clauses = splitIntoClauses(
    '模型回复 · 第一步已经在 Blender 里创建了小球。第二步把材质调成了水滴玻璃！第三步渲染预览已就绪。第四步略过。',
  )
  assert.deepEqual(clauses, [
    '第一步已经在 Blender 里创建了小球。',
    '第二步把材质调成了水滴玻璃！',
    '第三步渲染预览已就绪。',
  ])

  const spoken = []
  let activeUtterance = null
  const states = []
  let clock = 5000
  const speaker = new LocalVoiceSpeaker({
    synth: {
      getVoices: () => [{ name: 'Microsoft Yaoyao', lang: 'zh-CN' }],
      speak: (u) => {
        activeUtterance = u
        spoken.push(u.text)
        u.onstart?.()
      },
      cancel: () => {},
    },
    createUtterance: (text) => ({
      text,
      lang: 'zh-CN',
      rate: 1,
      pitch: 1,
      volume: 1,
      voice: null,
      onstart: null,
      onend: null,
      onerror: null,
    }),
    onStateChange: (s) => states.push(s),
    now: () => clock,
    setIntervalFn: () => 1,
    clearIntervalFn: () => {},
    setTimeoutFn: () => 1,
    clearTimeoutFn: () => {},
  })

  assert.equal(
    speaker.speak('第一句先播报结果。第二句补充细节！第三句确认完成。', { priority: 'high' }),
    true,
  )
  assert.deepEqual(spoken, ['第一句先播报结果。'])
  assert.equal(speaker.isSpeaking(), true)

  // Finishing clause 1 seamlessly chains clause 2 without dropping speaking state
  activeUtterance?.onend?.()
  assert.deepEqual(spoken, ['第一句先播报结果。', '第二句补充细节！'])
  assert.equal(speaker.isSpeaking(), true)
  assert.equal(states.includes(false), false)

  // Barge-in stop during clause 2 clears remaining clause 3 immediately
  speaker.stop()
  assert.equal(speaker.isSpeaking(), false)
  activeUtterance?.onend?.()
  assert.deepEqual(spoken, ['第一句先播报结果。', '第二句补充细节！'])
})

test('a muted reminder stays silent and is not replayed when unmuted', () => {
  const calls = []
  const speaker = new LocalVoiceSpeaker({
    synth: { getVoices: () => [], speak: (u) => calls.push(u), cancel: () => {} },
    createUtterance: (text) => ({ text }),
    setIntervalFn: () => 1,
    clearIntervalFn: () => {},
  })
  const options = { priority: 'high' }
  speaker.setMuted(true)
  assert.equal(speaker.speak('Reminder one', options), false)
  speaker.setMuted(false)
  assert.equal(calls.length, 0)
  assert.equal(speaker.speak('Reminder two', options), true)
  assert.equal(calls.length, 1)
  assert.equal(calls[0].text, 'Reminder two')
  calls[0].onstart()
  calls[0].onend()
  assert.equal(calls.length, 1)
})

test('HUD shutdown cancels speech without queuing a stop acknowledgement', () => {
  // Exercise the shipped stopped handler without a WebView or an audio device.
  const hud = readFileSync(new URL('../assets/buddy.js', import.meta.url), 'utf8')
  const handler = hud.match(/case 'stopped':[\s\S]*?\bbreak\b/)
  assert.ok(handler)
  for (const flags of [{}, { closing: false }, { paused: true }, { uncertain: true },
    { closing: true }, { closing: true, uncertain: true }]) {
    const calls = []
    const noop = () => {}
    runInNewContext('switch (e.op) { ' + handler[0] + ' }', {
      e: { op: 'stopped', ...flags },
      stopLocalSpeech: () => calls.push('cancel'),
      say: (_text, options) => calls.push(options.priority),
      busy: false, pending: false, draft: false, responsePending: false, transcript: null,
      window: {}, $: () => ({}), t: key => key,
      clearPartialPreview: noop, clearTransientLog: noop, stopRing: noop,
      consent: noop, resetOrb: noop, formatRouteText: noop, approval: noop,
      setMood: noop, log: noop, notice: noop,
    })
    assert.deepEqual(calls, flags.closing ? ['cancel'] : ['cancel', 'high'], JSON.stringify(flags))
  }
})
