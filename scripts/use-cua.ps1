param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'
# Bind all three outputs of one checkout before compiling the client.
$names = [ordered]@{
    DCC_SKYDIVE_CUA_SHA256 = 'dcc-cua.exe'
    DCC_SKYDIVE_CUA_UIA_SHA256 = 'dcc-cua-uia.exe'
    DCC_SKYDIVE_CUA_SDK_SHA256 = 'dcc_cua_sdk.dll'
}
$digests = @{}
foreach ($pair in $names.GetEnumerator()) {
    $file = Get-Item -LiteralPath (Join-Path $Directory $pair.Value)
    if ($file.PSIsContainer -or $file.LinkType -or !$file.Length) {
        throw "Missing or invalid DCC-CUA artifact $($pair.Value)"
    }
    $digests[$pair.Key] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
}
foreach ($pair in $digests.GetEnumerator()) {
    [Environment]::SetEnvironmentVariable($pair.Key, $pair.Value, 'Process')
    if ($env:GITHUB_ACTIONS -eq 'true' -and $env:GITHUB_ENV) {
        "$($pair.Key)=$($pair.Value)" >> $env:GITHUB_ENV
    }
}
