param(
    [Parameter(Mandatory = $true, ParameterSetName = 'TrialRoot')]
    [string]$TrialRoot,
    [Parameter(Mandatory = $true, ParameterSetName = 'Evidence')]
    [string]$Evidence,
    [Parameter(Mandatory = $true)]
    [string]$OutputDirectory,
    [switch]$FailOnGate,
    [switch]$SkipUnitTests
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$output = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Force -Path $output | Out-Null

function Invoke-SkydiveStep([string]$Name, [scriptblock]$Action) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    try {
        & $Action
        if ($LASTEXITCODE -eq 2) {
            $clock.Stop()
            Write-Output "${Name} reported a failed performance gate after $([Math]::Round($clock.Elapsed.TotalMilliseconds, 1)) ms"
            exit 2
        }
        if ($LASTEXITCODE -ne 0) {
            throw "step returned exit code $LASTEXITCODE"
        }
    } catch {
        $clock.Stop()
        throw "${Name} failed after $([Math]::Round($clock.Elapsed.TotalMilliseconds, 1)) ms. $($_.Exception.Message)"
    }
    $clock.Stop()
    Write-Output "$Name passed in $([Math]::Round($clock.Elapsed.TotalMilliseconds, 1)) ms"
}

Set-Location $repo

if (!$SkipUnitTests) {
    Invoke-SkydiveStep 'skydive latency unit tests' {
        vx python@3.11.18 -m unittest discover -s scripts -p 'skydive_test_*.py'
    }
    Invoke-SkydiveStep 'skydive latency lint' {
        vx ruff check scripts/skydive_latency_decompose.py scripts/skydive_test_latency_decompose.py
    }
}

$json = Join-Path $output 'skydive-latency-decomposition.json'
$csv = Join-Path $output 'skydive-latency-decomposition.csv'
if (Test-Path -LiteralPath $json -PathType Leaf) {
    throw "refusing to overwrite $json"
}
if (Test-Path -LiteralPath $csv -PathType Leaf) {
    throw "refusing to overwrite $csv"
}

$cliArgs = @('python@3.11.18', 'scripts/skydive_latency_decompose.py')
if ($TrialRoot) {
    $cliArgs += @('--trial-root', [IO.Path]::GetFullPath($TrialRoot))
} else {
    $cliArgs += @('--evidence', [IO.Path]::GetFullPath($Evidence))
}
$cliArgs += @('--json-out', $json, '--csv-out', $csv, '--quiet')
if ($FailOnGate) {
    $cliArgs += '--fail-on-gate'
}

Invoke-SkydiveStep 'skydive latency evidence audit' {
    & vx @cliArgs
}

Write-Output "JSON report $json"
Write-Output "CSV detail $csv"
