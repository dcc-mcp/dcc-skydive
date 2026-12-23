$ErrorActionPreference='Stop'
$manifest=Get-Content "$PSScriptRoot/../hud/assets/sources.json" -Raw|ConvertFrom-Json
foreach ($item in $manifest.files) {
    $path=(Resolve-Path (Join-Path "$PSScriptRoot/../hud" $item.file)).Path
    $sum=(Get-FileHash -LiteralPath $path).Hash
    if ($sum -ne $item.sha256){throw "Asset changed: $($item.file) from $($item.source)"}
}
