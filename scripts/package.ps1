param(
    [Parameter(Mandatory)][string]$Bin,
    [string]$Directory = "$PSScriptRoot/../.work/vendor",
    [string]$Output = "$PSScriptRoot/../dist",
    [string]$Version,
    [string]$Cua,
    [string]$CueMesh
)
$ErrorActionPreference = 'Stop'
$manifest = Get-Content -LiteralPath "$PSScriptRoot/../hud/Cargo.toml"
$clientVersion = ($manifest | Select-String '^version = "(\d+\.\d+\.\d+)"$').Matches.Groups[1].Value
if (!$Version) { $Version = $clientVersion }
if ($Version -ne $clientVersion) { throw 'Requested version differs from the voice client' }
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected an MSI version' }
$base = "dcc-buddy-voice-$Version-windows-x64"
$root = (New-Item -ItemType Directory -Force $Output).FullName
$vendor = (Resolve-Path $Directory).Path
$files = (New-Item -ItemType Directory -Path (Join-Path $root ([Guid]::NewGuid().ToString('N')))).FullName
try {
    foreach ($sub in @('model','cua','notices')) { New-Item -ItemType Directory (Join-Path $files $sub) | Out-Null }
    Copy-Item -LiteralPath "$Bin/dcc-buddy-voice.exe","$Bin/dcc-buddy-powerpoint.exe","$Bin/dcc-buddy-cli.exe" -Destination $files
    Copy-Item -LiteralPath "$Bin/onnxruntime.dll","$Bin/onnxruntime_providers_shared.dll","$Bin/sherpa-onnx-c-api.dll" -Destination $files
    if (!$CueMesh) { $CueMesh = "$vendor/tools/cuemesh.exe" }
    if (!$env:DCC_BUDDY_CUEMESH_SHA256 -or (Get-FileHash -LiteralPath $CueMesh).Hash -ne $env:DCC_BUDDY_CUEMESH_SHA256) {
        throw 'CueMesh is missing or differs from the pinned client build. Run scripts/build-cuemesh.ps1 first.'
    }
    Copy-Item -LiteralPath $CueMesh -Destination "$files/cuemesh.exe"
    Copy-Item -LiteralPath "$vendor/tools/dccmcp.exe" -Destination $files
    Copy-Item -LiteralPath "$vendor/cua/dcc-cua-uia.exe","$vendor/cua/dcc_cua_sdk.dll" -Destination "$files/cua"
    if (!$Cua) { $Cua = "$vendor/cua/dcc-cua.exe" }
    if (!$env:DCC_BUDDY_CUA_SHA256 -or (Get-FileHash -LiteralPath $Cua).Hash -ne $env:DCC_BUDDY_CUA_SHA256) {
        throw 'DCC-CUA is missing or differs from the pinned client build.'
    }
    Copy-Item -LiteralPath $Cua -Destination "$files/cua/dcc-cua.exe"
    $model = "$vendor/sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-int8-2026-06-05"
    Copy-Item -LiteralPath "$model/tokens.txt","$model/encoder.int8.onnx","$model/decoder.onnx","$model/joiner.int8.onnx" -Destination "$files/model"
    Copy-Item "$PSScriptRoot/../notices/*.txt","$PSScriptRoot/../hud/assets/selector.js.LEGAL.txt" -Destination "$files/notices"
    Copy-Item "$PSScriptRoot/../LICENSE","$PSScriptRoot/../README.md" -Destination $files
    & tar -a -cf "$root/$base.zip" -C $files .
    if ($LASTEXITCODE -ne 0) {throw 'ZIP creation failed'}
    & "$PSScriptRoot/installer.ps1" -Root $files -Output "$root/$base.msi" -Wix "$vendor/wix" -Version $Version
    $sums = foreach ($name in @("$base.zip","$base.msi")) {
        "$((Get-FileHash (Join-Path $root $name)).Hash.ToLowerInvariant())  $name"
    }
    $sums | Set-Content -Encoding ascii -LiteralPath "$root/SHA256SUMS"
    $sums
} finally {
    $resolved = (Resolve-Path -LiteralPath $files).Path
    if ((Split-Path $resolved -Parent) -eq $root -and (Split-Path $resolved -Leaf) -match '^[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
