# Pinned, content-verified release dependencies. No machine-wide installation.
param([string]$Directory = "$PSScriptRoot/../.work/vendor")
$ErrorActionPreference = 'Stop'
$root = (New-Item -ItemType Directory -Force $Directory).FullName
$base = 'https://github.com'
$archives = @(
    @('dcc-cua-1.35.0-x86_64-pc-windows-msvc.zip','c3765a6928a816cb5eb7ab5d8d3378487fae297355247235ea4b1536f8a42b8b',"$base/dcc-mcp/dcc-cua/releases/download/v1.35.0"),
    @('dccmcp-0.23.4-windows-x86_64.zip','8f54e264c00c914f8e0b03aaf9d3b438bb2531f419c92543d7bb3003fa6d50ce',"$base/dcc-mcp/dcc-mcp-cli/releases/download/v0.23.4"),
    @('cuemesh-v0.14.1-windows-x86_64.zip','643d62ede5a0318a79e40d8f83d9d1570bd202d5771db4bd99f34e4109461f22',"$base/dcc-mcp/cuemesh/releases/download/v0.14.1"),
    @('sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib.tar.bz2','895a0160132486804490370626028fc97eac9c2fa3fcf6284b838ebbe4d15050',"$base/k2-fsa/sherpa-onnx/releases/download/v2.0.4"),
    @('sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-int8-2026-06-05.tar.bz2','14919f03b74d9001fc8f2689c2ab1ea42c436db269e8c809144492f41612bfff',"$base/k2-fsa/sherpa-onnx/releases/download/asr-models"),
    @('powerpoint.nupkg','47ae1e3bd8ef6be5560701bb3c88f58c571db0130f7e26cd138db746eaede253','https://api.nuget.org/v3-flatcontainer/microsoft.office.interop.powerpoint/15.0.4420.1018/microsoft.office.interop.powerpoint.15.0.4420.1018.nupkg'),
    @('wix314-binaries.zip','6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31',"$base/wixtoolset/wix3/releases/download/wix3141rtm")
)
function Expand-CheckedArchive([string]$source,[string]$folder,[string[]]$members) {
    $target = (New-Item -ItemType Directory -Force (Join-Path $root $folder)).FullName
    & tar -xf $source -C $target @members
    if ($LASTEXITCODE -ne 0) { throw "Unable to unpack $source" }
}
foreach ($item in $archives) {
    $file, $sha, $url = $item
    $path = Join-Path $root $file
    if ($url -notlike '*.nupkg') { $url = "$url/$file" }
    if (!(Test-Path -LiteralPath $path) -or (Get-FileHash $path).Hash -ne $sha) {
        Write-Host "Fetching $file"
        Invoke-WebRequest -Uri $url -OutFile "$path.download" -MaximumRetryCount 3 -RetryIntervalSec 5
        if ((Get-FileHash "$path.download").Hash -ne $sha) { throw "Invalid checksum for $file" }
        Move-Item -LiteralPath "$path.download" -Destination $path -Force
    }
    switch -Wildcard ($file) {
        'dcc-cua-*.zip' { Expand-CheckedArchive $path 'cua' @('dcc-cua.exe','dcc-cua-uia.exe','dcc_cua_sdk.dll') }
        'dccmcp-*.zip' { Expand-CheckedArchive $path 'tools' @('dccmcp.exe') }
        'cuemesh-*.zip' { Expand-CheckedArchive $path 'tools' @('cuemesh.exe') }
        'sherpa-onnx-v*-win-*-shared-*.tar.bz2' {
            # Keep linker inputs out of target/. A cached native directory can
            # exist even when its import libraries were omitted from the cache.
            Expand-CheckedArchive $path '.' @()
            $native = Join-Path $root ($file.Replace('.tar.bz2','') + '/lib')
            foreach ($library in 'sherpa-onnx-c-api.lib','onnxruntime.lib','sherpa-onnx-c-api.dll','onnxruntime.dll','onnxruntime_providers_shared.dll') {
                if (!(Test-Path -LiteralPath (Join-Path $native $library) -PathType Leaf)) {
                    throw "Verified archive is missing $library"
                }
            }
            $env:SHERPA_ONNX_LIB_DIR = (Resolve-Path -LiteralPath $native).Path
        }
        '*x-asr-*.tar.bz2' { Expand-CheckedArchive $path '.' @() }
        '*.nupkg' { Expand-CheckedArchive $path '.' @('lib/net20/Microsoft.Office.Interop.PowerPoint.dll') }
        'wix*.zip' { Expand-CheckedArchive $path 'wix' @() }
    }
}
Write-Host 'Verified release dependencies.'
