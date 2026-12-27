param(
    [Parameter(Mandatory)][string]$Bin,
    [string]$Directory = "$PSScriptRoot/../.work/vendor",
    [string]$Output = "$PSScriptRoot/../dist",
    [string]$Version,
    [Parameter(Mandatory)][string]$Cua,
    [string]$CueMesh,
    [switch]$IncludePowerPoint,
    [switch]$IncludeCli
)
$ErrorActionPreference = 'Stop'
$manifest = Get-Content -LiteralPath "$PSScriptRoot/../hud/Cargo.toml"
$clientVersion = ($manifest | Select-String '^version = "(\d+\.\d+\.\d+)"$').Matches.Groups[1].Value
if (!$Version) { $Version = $clientVersion }
if ($Version -ne $clientVersion) { throw 'Requested version differs from the voice client' }
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected an MSI version' }
$base = "dcc-skydive-voice-$Version-windows-x64"
$root = (New-Item -ItemType Directory -Force $Output).FullName
$vendor = (Resolve-Path $Directory).Path
$files = (New-Item -ItemType Directory -Path (Join-Path $root ([Guid]::NewGuid().ToString('N')))).FullName
try {
    foreach ($sub in @('model','cua','notices')) { New-Item -ItemType Directory (Join-Path $files $sub) | Out-Null }
    $core = @("$Bin/dcc-skydive.exe")
    if ($IncludePowerPoint) { $core += "$Bin/dcc-skydive-powerpoint.exe" }
    if ($IncludeCli) { $core += "$Bin/dcc-skydive-cli.exe" }
    Copy-Item -LiteralPath $core -Destination $files
    Copy-Item -LiteralPath "$Bin/onnxruntime.dll","$Bin/onnxruntime_providers_shared.dll","$Bin/sherpa-onnx-c-api.dll" -Destination $files
    if (!$CueMesh) { $CueMesh = "$vendor/tools/cuemesh.exe" }
    if (!$env:DCC_SKYDIVE_CUEMESH_SHA256 -or (Get-FileHash -LiteralPath $CueMesh).Hash -ne $env:DCC_SKYDIVE_CUEMESH_SHA256) {
        throw 'CueMesh is missing or differs from the pinned client build. Run scripts/build-cuemesh.ps1 first.'
    }
    Copy-Item -LiteralPath $CueMesh -Destination "$files/cuemesh.exe"
    Copy-Item -LiteralPath "$vendor/tools/dccmcp.exe" -Destination $files
    $driver = Split-Path -Parent (Resolve-Path -LiteralPath $Cua).Path
    if ((Split-Path -Leaf $Cua) -ne 'dcc-cua.exe') { throw 'Expected the DCC-CUA executable' }
    $pins = @{
        'dcc-cua.exe'=$env:DCC_SKYDIVE_CUA_SHA256
        'dcc-cua-uia.exe'=$env:DCC_SKYDIVE_CUA_UIA_SHA256
        'dcc_cua_sdk.dll'=$env:DCC_SKYDIVE_CUA_SDK_SHA256
    }
    foreach ($pair in $pins.GetEnumerator()) {
        $dest = Join-Path "$files/cua" $pair.Key
        Copy-Item -LiteralPath (Join-Path $driver $pair.Key) -Destination $dest
        if (!$pair.Value -or (Get-FileHash -LiteralPath $dest).Hash -ne $pair.Value) {
            throw "The packaged $($pair.Key) differs from the pinned client build."
        }
    }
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
