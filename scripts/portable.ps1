param(
    [Parameter(Mandatory)][string]$Bin,
    [Parameter(Mandatory)][string]$Cua,
    [Parameter(Mandatory)][string]$CueMesh,
    [string]$Directory = "$PSScriptRoot/../.work/vendor",
    [string]$Output = "$PSScriptRoot/../dist",
    [switch]$IncludePowerPoint,
    [switch]$IncludeCli
)

$ErrorActionPreference = 'Stop'
$manifest = Get-Content -LiteralPath "$PSScriptRoot/../hud/Cargo.toml"
$version = ($manifest | Select-String '^version = "(\d+\.\d+\.\d+)"$').Matches.Groups[1].Value
if (!$version) { throw 'Could not read the voice package version' }
$name = "dcc-skydive-voice-$version-windows-x64-portable"
$root = (New-Item -ItemType Directory -Force $Output).FullName
$folder = Join-Path $root $name
if (Test-Path $folder) { throw "Output already exists: $folder" }
New-Item -ItemType Directory -Path $folder | Out-Null
New-Item -ItemType Directory -Path "$folder/model" | Out-Null
New-Item -ItemType Directory -Path "$folder/cua" | Out-Null

$core = @("$Bin/dcc-skydive.exe", "$Bin/dccmcp.exe")
if ($IncludePowerPoint) { $core += "$Bin/dcc-skydive-powerpoint.exe" }
if ($IncludeCli) { $core += "$Bin/dcc-skydive-cli.exe" }
Copy-Item -LiteralPath $core -Destination $folder
Copy-Item -LiteralPath "$Bin/onnxruntime.dll","$Bin/onnxruntime_providers_shared.dll","$Bin/sherpa-onnx-c-api.dll" -Destination $folder
Copy-Item -LiteralPath $CueMesh -Destination "$folder/cuemesh.exe"
$model = Get-ChildItem -LiteralPath $Directory -Directory -Filter '*x-asr*' | Select-Object -First 1
if (!$model) { throw 'Pinned X-ASR model directory is missing' }
foreach ($file in 'tokens.txt','encoder.int8.onnx','decoder.onnx','joiner.int8.onnx') {
    Copy-Item -LiteralPath (Join-Path $model.FullName $file) -Destination "$folder/model" -Force
}

$driver = Split-Path -Parent (Resolve-Path -LiteralPath $Cua).Path
foreach ($leaf in 'dcc-cua.exe','dcc-cua-uia.exe','dcc_cua_sdk.dll') {
    Copy-Item -LiteralPath "$driver/$leaf" -Destination "$folder/cua/$leaf"
}

@'
@echo off
setlocal
start "DCC SkyDive" "%~dp0dcc-skydive.exe"
'@ | Set-Content -Encoding ascii "$folder/DCC SkyDive Portable.cmd"

@'
DCC SkyDive portable package

Double-click "DCC SkyDive Portable.cmd".
Keep every file and folder together. The package is unsigned and intended for local testing.
The main process is dcc-skydive.exe.
'@ | Set-Content -Encoding utf8 "$folder/README-portable.txt"

$archive = Join-Path $root "$name.zip"
tar -a -cf $archive -C $folder .
if ($LASTEXITCODE) { throw 'Portable ZIP creation failed' }
Get-FileHash $archive
Write-Output "Portable package: $archive"
