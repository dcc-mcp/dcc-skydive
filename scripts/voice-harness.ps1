param(
    [ValidateSet('offline', 'package', 'all')]
    [string]$Mode = 'offline',
    [string]$TraceManifest,
    [string]$MediaDirectory,
    [string]$PackageDirectory,
    [string]$Report = "$PSScriptRoot/../dist/voice-harness-report.json"
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot/..").Path
$started = Get-Date
$results = [ordered]@{}

function Invoke-HarnessStep([string]$Name, [scriptblock]$Action) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $output = @()
    $code = 0
    try {
        $output = @(& $Action 2>&1 | ForEach-Object { $_.ToString() })
        $code = $LASTEXITCODE
    } catch {
        $output += $_.Exception.Message
        $code = 1
    }
    $clock.Stop()
    $results[$Name] = [ordered]@{
        exit_code = $code
        duration_ms = [Math]::Round($clock.Elapsed.TotalMilliseconds, 1)
        output_tail = @($output | Select-Object -Last 18)
    }
    if ($code -ne 0) {
        throw "Harness step failed: $Name"
    }
}

Set-Location $repo
$env:CMAKE_POLICY_VERSION_MINIMUM = '3.5'
$env:CARGO_NET_OFFLINE = 'true'
$env:DCC_CUA_NO_UPDATE_CHECK = '1'
$env:STAGECUT_NO_UPDATE_CHECK = '1'
$env:DCC_SKYDIVE_TEST_MODEL = (Get-ChildItem "$repo/.work/vendor/*x-asr*" -Directory | Select-Object -First 1).FullName
$env:DCC_SKYDIVE_TEST_VOICE = (Resolve-Path "$repo/.work/voice").Path
$native = Resolve-Path "$repo/.work/vendor/sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib/lib" -ErrorAction SilentlyContinue
if ($native) {
    $env:SHERPA_ONNX_LIB_DIR = $native.Path
    if (!$env:CARGO_TARGET_DIR) {
        $env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'dcc-skydive-voice/harness-target'
    }
    $testDllDirectory = New-Item -ItemType Directory -Force (Join-Path $env:CARGO_TARGET_DIR 'release/deps')
    foreach ($name in 'onnxruntime.dll','onnxruntime_providers_shared.dll','sherpa-onnx-c-api.dll','sherpa-onnx-cxx-api.dll') {
        Copy-Item -LiteralPath (Join-Path $native.Path $name) -Destination $testDllDirectory.FullName -Force
    }
    $env:PATH = "$($native.Path);$env:CARGO_TARGET_DIR/release;$env:PATH"
}

if ($Mode -in @('offline', 'all')) {
    Invoke-HarnessStep 'rustfmt' {
        vx cargo fmt --all -- --check
    }
    Invoke-HarnessStep 'core_tests' {
        vx cargo test --locked --release
    }
    Invoke-HarnessStep 'hud_tests' {
        vx cargo test --locked --release --manifest-path hud/Cargo.toml -- --include-ignored --skip configured_
    }
    Invoke-HarnessStep 'hud_clippy' {
        vx cargo clippy --locked --release --manifest-path hud/Cargo.toml --all-targets -- -D warnings
    }
    Invoke-HarnessStep 'web_tests' {
        vx node@24.22.3 --test hud/web/agentUiStream.test.mjs hud/web/sounds.test.mjs hud/web/responseGate.test.mjs hud/web/voicePeer.test.mjs
    }
    Invoke-HarnessStep 'python_tests' {
        vx python@3.11.18 -m unittest discover -s scripts -p 'test_voice*.py'
    }
    Invoke-HarnessStep 'python_lint' {
        vx ruff check scripts/voice_latency.py scripts/test_voice_latency.py
    }
}

if ($TraceManifest) {
    if (!$MediaDirectory) {
        throw 'MediaDirectory is required with TraceManifest'
    }
    $csv = [IO.Path]::ChangeExtension([IO.Path]::GetFullPath($Report), '.csv')
    Invoke-HarnessStep 'voice_latency_evidence' {
        vx python@3.11.18 scripts/voice_latency.py $TraceManifest --media $MediaDirectory --csv $csv
    }
    $results.voice_latency_csv = $csv
}

if ($Mode -in @('package', 'all')) {
    if (!$PackageDirectory) {
        throw 'PackageDirectory is required in package mode'
    }
    Invoke-HarnessStep 'package_smoke' {
        & "$PSScriptRoot/smoke.ps1" -Output $PackageDirectory
    }
}

$gitHead = (& git rev-parse HEAD).Trim()
$reportObject = [ordered]@{
    schema = 1
    started_at = $started.ToUniversalTime().ToString('o')
    finished_at = (Get-Date).ToUniversalTime().ToString('o')
    git_head = $gitHead
    git_branch = (& git branch --show-current).Trim()
    mode = $Mode
    steps = $results
}

$reportPath = [IO.Path]::GetFullPath($Report)
New-Item -ItemType Directory -Force -Path (Split-Path $reportPath) | Out-Null
$reportObject | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8 -LiteralPath $reportPath
Write-Output "Voice harness report: $reportPath"
