import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { transformSync } from 'esbuild'

const source = readFileSync(new URL('./localSpeech.ts', import.meta.url), 'utf8')
const { code } = transformSync(source, { loader: 'ts', format: 'esm' })
const { LocalVoiceSpeaker, summarizeForSpeech, pickVoice } = await import(
  'data:text/javascript;base64,' + Buffer.from(code).toString('base64')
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
})

test('pickVoice prefers natural Chinese OneCore voices for zh and English voices for en', () => {
  const voices = [
    { name: 'Microsoft Kangkang - Chinese (Simplified, PRC)', lang: 'zh-CN' },
    { name: 'Microsoft Yaoyao - Chinese (Simplified, PRC)', lang: 'zh-CN' },
    { name: 'Microsoft Zira Desktop - English (United States)', lang: 'en-US' },
  ]
  assert.equal(pickVoice(voices, '我收到了，正在分析中').name, 'Microsoft Yaoyao - Chinese (Simplified, PRC)')
  assert.equal(pickVoice(voices, 'Opening Blender now').name, 'Microsoft Zira Desktop - English (United States)')
})

test('LocalVoiceSpeaker respects mute, preempts on high priority, and cancels cleanly on barge-in', () => {
  let cancelled = 0
  let spoken = []
  let activeUtterance = null
  const states = []
  let clock = 1000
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
  })

  assert.equal(speaker.speak('我收到了，正在分析中', { priority: 'normal' }), true)
  assert.equal(speaker.isSpeaking(), true)
  assert.deepEqual(spoken, ['我收到了，正在分析中'])

  // Low-priority chatter does not interrupt ongoing speech
  clock += 500
  assert.equal(speaker.speak('正在查看窗口', { priority: 'low' }), false)

  // High-priority result preempts cleanly
  clock += 500
  assert.equal(speaker.speak('已经完成了', { priority: 'high' }), true)
  assert.equal(spoken.at(-1), '已经完成了')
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
