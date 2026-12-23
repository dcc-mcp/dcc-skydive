param([string]$Output="$PSScriptRoot/../dist",[string]$Fixtures="$PSScriptRoot/../.work/voice")
$ErrorActionPreference='Stop'
$root=(Resolve-Path $Output).Path
$work=(New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ("dcc-buddy-"+[guid]::NewGuid().ToString('N')))).FullName
try {
    $archives=@(Get-ChildItem "$root/*.zip")
    $installers=@(Get-ChildItem "$root/*.msi")
    if ($archives.Count -ne 1 -or $installers.Count -ne 1) {throw 'Expected exactly one ZIP and MSI'}
    $portable=(New-Item -ItemType Directory "$work/portable").FullName
    $msi=(New-Item -ItemType Directory "$work/installer").FullName
    & tar -xf $archives[0].FullName -C $portable
    if ($LASTEXITCODE -ne 0) {throw 'ZIP extraction failed'}
    $parameters = @('/a',('"' + $installers[0].FullName + '"'),'/qn','/norestart',('TARGETDIR="' + $msi + '"'))
    $process=Start-Process msiexec.exe -WindowStyle Hidden -ArgumentList $parameters -PassThru -Wait
    if ($process.ExitCode -ne 0){throw "MSI administrative extraction failed $($process.ExitCode)"}
    $installed=Join-Path $msi 'DccBuddy/Voice'
    $expected = @(Get-ChildItem $portable -File -Recurse | ForEach-Object { [IO.Path]::GetRelativePath($portable,$_.FullName) })
    $actual = @(Get-ChildItem $installed -File -Recurse | ForEach-Object { [IO.Path]::GetRelativePath($installed,$_.FullName) })
    if ((Compare-Object $expected $actual) -or $expected -notcontains 'dcc-buddy-powerpoint.exe') {
        throw 'Package inventories differ or the document adapter is missing'
    }
    foreach ($file in Get-ChildItem $portable -Recurse -File) {
        $peer=Join-Path $installed ([IO.Path]::GetRelativePath($portable, $file.FullName))
        if ((Get-FileHash $file.FullName).Hash -ne (Get-FileHash $peer).Hash) {throw "MSI mismatch for $($file.Name)"}
    }
    foreach ($bin in @($installed,$portable)) {
        $audio=(Resolve-Path "$Fixtures/stop.wav").Path
        $test=Start-Process "$bin/dcc-buddy-voice.exe" -ArgumentList @('--self-test',('"' + $audio + '"'),'stop') -WindowStyle Hidden -PassThru
        if (!$test.WaitForExit(60000)){
            $test.Kill($true)
            $test.WaitForExit()
            throw "Packaged speech test timed out for $bin"
        }
        if ($test.ExitCode -ne 0){ throw "Packaged speech test failed for $bin" }
        & "$bin/cua/dcc-cua.exe" --version
        if ($LASTEXITCODE -ne 0){throw 'DCC-CUA runtime failed'}
        & "$bin/dccmcp.exe" --version
        if ($LASTEXITCODE -ne 0){throw 'DCC MCP failed'}
        & "$bin/cuemesh.exe" --version
        if ($LASTEXITCODE -ne 0){throw 'CueMesh failed'}
        & "$bin/dcc-buddy-cli.exe" --version
        if ($LASTEXITCODE -ne 0){throw 'CLI failed'}
        $catalog = & "$bin/dcc-buddy-cli.exe" keyboard | ConvertFrom-Json
        $runtime = & "$bin/cua/dcc-cua.exe" manifest | ConvertFrom-Json -Depth 80
        if ($catalog.schema -ne 'dcc-cua/windows-keyboard/v1' -or $catalog.keys.Count -ne 134) {throw 'Missing key catalog'}
        foreach ($field in 'keys','modifiers') {
            if (Compare-Object $catalog.$field.name $runtime.runtime.keyboard.$field.name) { throw "DCC-CUA $field differs from the client" }
        }
        $chord = & "$bin/dcc-buddy-cli.exe" keyboard --chord 'Ctrl+Alt+Shift+Win+F24' | ConvertFrom-Json
        if (($chord.keys -join '+') -ne 'Ctrl+Alt+Shift+Win+F24') {throw 'Four-modifier smoke test failed'}
    }
    Write-Host 'Both extracted packages passed the real speech decoder and executable checks.'
} finally {
    $temp=(Resolve-Path ([IO.Path]::GetTempPath())).Path.TrimEnd('\')
    $path=(Resolve-Path -LiteralPath $work).Path
    if ((Split-Path $path -Parent) -eq $temp -and (Split-Path $path -Leaf) -match '^dcc-buddy-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $path -Recurse -Force
    }
}
