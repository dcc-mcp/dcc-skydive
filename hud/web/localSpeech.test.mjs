import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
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

test('summarizeForSpeech cleans technical prefixes, paths, URLs, and JSON wrappers', () => {
  assert.equal(summarizeForSpeech('模型回复 · 已打开 Blender · 3 次操作'), '已打开 Blender')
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

test('LocalVoiceSpeaker respects mute, avoids mid-sentence normal preemption, cancels delayed acks, and preempts on high', () => {
  let cancelled = 0
  let spoken = []
  let activeUtterance = null
  const states = []
  let clock = 1000
  let scheduled = null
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

  // Delayed ack gets suppressed when a fast result arrives first
  speaker.scheduleAck('好，这就帮你弄。', 240)
  assert.ok(scheduled)
  assert.equal(speaker.speak('已经完成了', { priority: 'high' }), true)
  assert.equal(scheduled, null)
  assert.deepEqual(spoken, ['已经完成了'])

  // Finish previous utterance, then speak a normal ack
  activeUtterance?.onend?.()
  clock += 3000
  assert.equal(speaker.speak('好，这就打开 Blender。', { priority: 'normal' }), true)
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

test('SpeechStyle adapts replies to context, rotates without repeating, and avoids duplicate app chatter', () => {
  let clock = 1000
  const style = new SpeechStyle(() => clock)

  const a1 = style.ack('打开 Blender 创建十个小球')
  assert.match(a1.spoken, /Blender/)
  assert.doesNotMatch(a1.spoken, /收到/)

  // Immediately binding to Blender right after announcing Blender should stay quiet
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
