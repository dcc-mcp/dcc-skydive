# Local Windows speech synthesis. No microphone capture, networking or target input.
param([Parameter(Mandatory)][string]$Directory, [switch]$LiveBenchmark)
$ErrorActionPreference = "Stop"
$dir = New-Item -ItemType Directory -Path $Directory -Force
$voice = New-Object -ComObject SAPI.SpVoice
$voices = $voice.GetVoices()
$cases = [ordered]@{grid="show grid"; stop="stop"; fill="set title to blue sky"; click="click apply"; toggle="toggle grid"; confirm="confirm"; locate="find title"}
for($i=0;$i -lt $voices.Count;$i++) {
    $item = $voices.Item($i)
    if ($item.GetAttribute("Language") -like '409*') { $voice.Voice = $item; break }
}
function Write-VoiceWav([string]$Name,[string]$Text,[int]$Format = 18) {
    $stream = New-Object -ComObject SAPI.SpFileStream
    $stream.Format.Type = $Format
    $stream.Open((Join-Path $dir.FullName ($Name + '.wav')),3,$false)
    try { $voice.AudioOutputStream=$stream; [void]$voice.Speak($Text,0) }
    finally { $stream.Close() }
}
if (!$LiveBenchmark) {
    foreach($c in $cases.GetEnumerator()) { Write-VoiceWav $c.Key $c.Value }
}
for($i=0;$i -lt $voices.Count;$i++) {
    $item = $voices.Item($i)
    if ($item.GetAttribute("Language") -eq '804') {
        $voice.Voice = $item
        if ($LiveBenchmark) {
            # SAPI 38 is mono, signed 16-bit PCM at 48 kHz for the call peer.
            Write-VoiceWav field '把标题填成白云' 38
            Write-VoiceWav pair '把标题填成蓝天，然后打开网格' 38
            Write-VoiceWav transfer '帮我打开 Maya，创建十个位置随机、互不重叠的小球，然后把这十个小球导出，导入到 Blender 里。' 38
            return
        }
        Write-VoiceWav zh-grid '显示网格'
        Write-VoiceWav zh-stop '停止'
        Write-VoiceWav Blender '帮我在 Blender 里创建一个马克杯'
        Write-VoiceWav PPT '把 PPT 这页标题改成微软雅黑'
        Write-VoiceWav zh-undo '撤销'
        Write-VoiceWav zh-confirm '确认执行'
        Write-VoiceWav zh-click '点击四十五'
        Write-VoiceWav zh-plan '帮我在语音测试画布里把标题填成蓝天，然后打开网格'
        Write-VoiceWav zh-clarify '帮我把字体改一下'
        Write-VoiceWav zh-cancel '取消操作'
        Write-VoiceWav zh-interrupt '现在停止执行'
        Write-VoiceWav zh-switch '不要了，改成把标题填成白云'
        Write-VoiceWav zh-change 'OK，我不需要了，改成把标题填成白云'
        Write-VoiceWav zh-halt '不要了'
        Write-VoiceWav zh-dictate '输入停止'
        break
    }
}
if ($LiveBenchmark) { throw 'A Mandarin SAPI voice is required for the live benchmark samples.' }
