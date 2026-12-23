# Local Windows speech synthesis. No microphone capture, networking or target input.
param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = "Stop"
$dir = New-Item -ItemType Directory -Path $Directory -Force
$voice = New-Object -ComObject SAPI.SpVoice
$voices = $voice.GetVoices()
$cases = [ordered]@{grid="show grid"; stop="stop"; fill="set title to blue sky"; click="click apply"; toggle="toggle grid"; confirm="confirm"; locate="find title"}
for($i=0;$i -lt $voices.Count;$i++) {
    $item = $voices.Item($i)
    if ($item.GetAttribute("Language") -like '409*') { $voice.Voice = $item; break }
}
function Write-VoiceWav([string]$Name,[string]$Text) {
    $stream = New-Object -ComObject SAPI.SpFileStream
    $stream.Format.Type = 18
    $stream.Open((Join-Path $dir.FullName ($Name + '.wav')),3,$false)
    try { $voice.AudioOutputStream=$stream; [void]$voice.Speak($Text,0) }
    finally { $stream.Close() }
}
foreach($c in $cases.GetEnumerator()) { Write-VoiceWav $c.Key $c.Value }
for($i=0;$i -lt $voices.Count;$i++) {
    $item = $voices.Item($i)
    if ($item.GetAttribute("Language") -eq '804') {
        $voice.Voice = $item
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
        break
    }
}
