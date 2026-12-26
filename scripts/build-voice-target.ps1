param([string]$Output = "$PSScriptRoot/../.work/voice-target")
$ErrorActionPreference = 'Stop'
$root = (New-Item -ItemType Directory -Path $Output -Force).FullName
$framework = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319'
$exe = Join-Path $root 'DccSkyDiveControlForm.exe'
$source = (Resolve-Path -LiteralPath "$PSScriptRoot/../benchmarks/windows-voice/ControlForm.cs").Path
if (Test-Path $exe) { throw 'Use a fresh directory for the test target.' }
& "$framework/csc.exe" /nologo /target:winexe /codepage:65001 /optimize+ "/out:$exe" `
    "/r:$framework/WPF/PresentationFramework.dll" "/r:$framework/WPF/PresentationCore.dll" `
    "/r:$framework/WPF/WindowsBase.dll" "/r:$framework/System.Xaml.dll" `
    $source
if ($LASTEXITCODE) { throw 'Control form build failed' }
Get-FileHash -LiteralPath $exe
