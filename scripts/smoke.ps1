param([string]$Output="$PSScriptRoot/../dist",[string]$Fixtures="$PSScriptRoot/../.work/voice",[string]$Portable)
$ErrorActionPreference='Stop'
function Test-DccSkyDiveInstallerVersion([string]$Path, [string]$Expected) {
    # Inspect the actual installer in read-only mode. An administrative
    # extraction alone cannot detect a second product at the same version.
    $installer=New-Object -ComObject WindowsInstaller.Installer
    $database=$installer.OpenDatabase($Path,0)
    $properties=@{}
    $view=$database.OpenView('SELECT `Property`,`Value` FROM `Property`')
    $view.Execute()
    while ($row=$view.Fetch()) { $properties[$row.StringData(1)]=$row.StringData(2) }
    $view.Close()
    $family='{1DB5FD79-57DD-473C-B351-7A07D69F322F}'
    if ($properties.ProductVersion -ne $Expected -or $properties.UpgradeCode -ne $family) {
        throw 'Installer version or upgrade family mismatch'
    }
    $view=$database.OpenView('SELECT `ActionProperty`,`VersionMin`,`VersionMax`,`Attributes`,`UpgradeCode` FROM `Upgrade`')
    $view.Execute()
    $upgrade=$downgrade=$false
    while ($row=$view.Fetch()) {
        if ($row.StringData(5) -ne $family) {continue}
        $flags=$row.IntegerData(4)
        if ($row.StringData(1) -eq 'WIX_UPGRADE_DETECTED') {
            $upgrade=(!$row.StringData(2) -and $row.StringData(3) -eq $Expected -and ($flags -band 514) -eq 0)
        }
        if ($row.StringData(1) -eq 'WIX_DOWNGRADE_DETECTED') {
            $downgrade=($row.StringData(2) -eq $Expected -and !$row.StringData(3) -and ($flags -band 2) -ne 0)
        }
    }
    $view.Close()
    if (!$upgrade -or !$downgrade) {throw 'MSI lacks version-scoped upgrade and downgrade checks'}
    Write-Host "Verified MSI upgrade rules for DCC SkyDive Voice $Expected."
}
$root=(Resolve-Path $Output).Path
$work=(New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ("dcc-skydive-"+[guid]::NewGuid().ToString('N')))).FullName
try {
    $archives=@(Get-ChildItem "$root/*.zip" | Where-Object { $_.BaseName -match '^dcc-skydive-voice-\d+\.\d+\.\d+-windows-x64$' })
    $installers=@(Get-ChildItem "$root/*.msi")
    if ($archives.Count -ne 1 -or $installers.Count -ne 1) {throw 'Expected exactly one ZIP and MSI'}
    if ($archives[0].BaseName -ne $installers[0].BaseName -or $archives[0].BaseName -notmatch '^dcc-skydive-voice-(\d+\.\d+\.\d+)-windows-x64$') {
        throw 'Installer and ZIP version labels must agree'
    }
    $version=$Matches[1]
    Test-DccSkyDiveInstallerVersion $installers[0].FullName $version
    $packageRoot=(New-Item -ItemType Directory "$work/portable").FullName
    $msi=(New-Item -ItemType Directory "$work/installer").FullName
    if (!$Portable) {
        $portableZip=@(Get-ChildItem "$root/*-portable.zip")
        if ($portableZip.Count -eq 1) { $Portable=$portableZip[0].FullName }
    }
    $portableArchiveRoot=$null
    if ($Portable) {
        if (!(Test-Path -LiteralPath $Portable)) { throw "Portable archive is missing: $Portable" }
        $portableArchiveRoot=(New-Item -ItemType Directory "$work/portable-only").FullName
        & tar -xf $Portable -C $portableArchiveRoot
        if ($LASTEXITCODE -ne 0) {throw 'Portable ZIP extraction failed'}
    }
    & tar -xf $archives[0].FullName -C $packageRoot
    if ($LASTEXITCODE -ne 0) {throw 'ZIP extraction failed'}
    $parameters = @('/a',('"' + $installers[0].FullName + '"'),'/qn','/norestart',('TARGETDIR="' + $msi + '"'))
    $process=Start-Process msiexec.exe -WindowStyle Hidden -ArgumentList $parameters -PassThru -Wait
    if ($process.ExitCode -ne 0){throw "MSI administrative extraction failed $($process.ExitCode)"}
    $installed=Join-Path $msi 'DccSkyDive/Voice'
    $expected = @(Get-ChildItem $packageRoot -File -Recurse | ForEach-Object { [IO.Path]::GetRelativePath($packageRoot,$_.FullName) })
    $actual = @(Get-ChildItem $installed -File -Recurse | ForEach-Object { [IO.Path]::GetRelativePath($installed,$_.FullName) })
    if ((Compare-Object $expected $actual) -or $expected -notcontains 'dcc-skydive.exe') {
        throw 'Package inventories differ or the main client is missing'
    }
    foreach ($file in Get-ChildItem $packageRoot -Recurse -File) {
        $peer=Join-Path $installed ([IO.Path]::GetRelativePath($packageRoot, $file.FullName))
        if ((Get-FileHash $file.FullName).Hash -ne (Get-FileHash $peer).Hash) {throw "MSI mismatch for $($file.Name)"}
    }
    $runtimeDirectories=@($installed,$packageRoot)
    if ($portableArchiveRoot) { $runtimeDirectories += $portableArchiveRoot }
    foreach ($bin in $runtimeDirectories) {
        $audio=(Resolve-Path "$Fixtures/stop.wav").Path
        $test=Start-Process "$bin/dcc-skydive.exe" -ArgumentList @('--self-test',('"' + $audio + '"'),'stop') -WindowStyle Hidden -PassThru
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
        if (!(Test-Path "$bin/dccmcp.exe")) {throw "DCC MCP is missing from $bin"}
        $runtime = & "$bin/cua/dcc-cua.exe" manifest | ConvertFrom-Json -Depth 80
        if (Test-Path "$bin/dcc-skydive-cli.exe") {
            $cliVersion=& "$bin/dcc-skydive-cli.exe" --version
            if ($LASTEXITCODE -ne 0 -or $cliVersion -ne "dcc-skydive-cli $version"){throw 'CLI version mismatch'}
            Write-Host $cliVersion
            $catalog = & "$bin/dcc-skydive-cli.exe" keyboard | ConvertFrom-Json
            if ($catalog.schema -ne 'dcc-cua/windows-keyboard/v1' -or $catalog.keys.Count -ne 134) {throw 'Missing key catalog'}
            foreach ($field in 'keys','modifiers') {
                if (Compare-Object $catalog.$field.name $runtime.runtime.keyboard.$field.name) { throw "DCC-CUA $field differs from the client" }
            }
            $chord = & "$bin/dcc-skydive-cli.exe" keyboard --chord 'Ctrl+Alt+Shift+Win+F24' | ConvertFrom-Json
            if (($chord.keys -join '+') -ne 'Ctrl+Alt+Shift+Win+F24') {throw 'Four-modifier smoke test failed'}
        } else {
            Write-Host 'Optional dcc-skydive-cli omitted from this minimal package.'
        }
        if (Test-Path "$bin/dcc-skydive-powerpoint.exe") {
            Write-Host 'Optional PowerPoint adapter included.'
        }
    }
    Write-Host 'Both extracted packages passed the real speech decoder and executable checks.'
} finally {
    $temp=(Resolve-Path ([IO.Path]::GetTempPath())).Path.TrimEnd('\')
    $path=(Resolve-Path -LiteralPath $work).Path
    if ((Split-Path $path -Parent) -eq $temp -and (Split-Path $path -Leaf) -match '^dcc-skydive-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $path -Recurse -Force
    }
}
