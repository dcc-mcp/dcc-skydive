param([string]$Root="$PSScriptRoot/../.work")
$ErrorActionPreference='Stop'
$env:DCC_SKYDIVE_TEST_MODEL=(Get-ChildItem "$Root/vendor/*x-asr*" -Directory).FullName
$env:DCC_SKYDIVE_TEST_VOICE=(Resolve-Path "$Root/voice").Path
$results = & cargo test --manifest-path hud/Cargo.toml --release --locked --no-run --message-format=json
if ($LASTEXITCODE) {throw 'HUD test build failed'}
$executables = @($results | ForEach-Object {
    $entry = $_ | ConvertFrom-Json -Depth 32
    if ($entry.reason -eq 'compiler-artifact' -and $entry.profile.test -and $entry.executable) { $entry.executable }
})
if ($executables.Count -ne 1) {throw "Expected one client test executable, got $($executables.Count)"}
# New Cargo versions put test executables in a per-crate directory. Windows
# searches the application directory before its own (older) ONNX Runtime DLL.
$exe=$executables[0]
$directory=Split-Path -Parent $exe
$bin=Join-Path $env:CARGO_TARGET_DIR 'release'
foreach ($name in 'sherpa-onnx-c-api.dll','onnxruntime.dll','onnxruntime_providers_shared.dll') {
    $from=Join-Path $bin $name
    $to=Join-Path $directory $name
    if ($from -ne $to) { Copy-Item -LiteralPath $from -Destination $to -Force }
}
Write-Host "Running native client suite from $directory"
& $exe --include-ignored --skip configured_ --nocapture | Out-Host
if ($LASTEXITCODE) {throw "Native HUD tests failed with status $LASTEXITCODE"}
