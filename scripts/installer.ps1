# Per-user MSI, no service registration, startup tasks or elevation.
param([string]$Root,[string]$Output,[string]$Wix,[string]$Version)
$ErrorActionPreference='Stop'
$xml = [System.Text.StringBuilder]::new()
function Add-WixLine([string]$line) { [void]$xml.AppendLine($line) }
Add-WixLine @"
<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi">
  <Product Id="*" Name="DCC Buddy Voice" Version="$Version" Language="1033"
      Manufacturer="DCC-MCP" UpgradeCode="1DB5FD79-57DD-473C-B351-7A07D69F322F">
    <Package InstallerVersion="500" Compressed="yes" InstallScope="perUser" Platform="x64" />
    <MajorUpgrade DowngradeErrorMessage="A newer version of DCC Buddy Voice is installed." />
    <MediaTemplate EmbedCab="yes" CompressionLevel="medium" />
    <Icon Id="Buddy.ico" SourceFile="$([Security.SecurityElement]::Escape((Resolve-Path "$PSScriptRoot/../hud/assets/app.ico").Path))" />
    <Property Id="ARPPRODUCTICON" Value="Buddy.ico" />
    <Directory Id="TARGETDIR" Name="SourceDir">
      <Directory Id="ProgramMenuFolder" />
      <Directory Id="LocalAppDataFolder">
        <Directory Id="VoiceRoot" Name="DccBuddy">
          <Directory Id="INSTALLDIR" Name="Voice">
"@
foreach ($sub in @('','model','cua','notices')) {
    $id = if ($sub) { "dir_$sub" } else { 'INSTALLDIR' }
    if ($sub) { Add-WixLine "<Directory Id=""$id"" Name=""$sub"">" }
    $files = Get-ChildItem -LiteralPath (Join-Path $Root $sub) -File | Sort-Object Name
    foreach ($file in $files) {
        $name = $file.Name
        $component = ($id + '_' + $name) -replace '[^A-Za-z0-9_]','_'
        $source = [Security.SecurityElement]::Escape($file.FullName)
        $seed=[Text.Encoding]::UTF8.GetBytes("DccBuddy.Voice.v1/$sub/$name")
        $guid=[Guid]::new([byte[]]([Security.Cryptography.SHA256]::HashData($seed)[0..15]))
        Add-WixLine "<Component Id=""$component"" Guid=""$guid"" Win64=""yes"">"
        Add-WixLine "<RegistryValue Root=""HKCU"" Key=""Software\DccBuddy\Voice\Files"" Name=""$component"" Value=""1"" Type=""integer"" KeyPath=""yes"" />"
        Add-WixLine "<File Id=""f_$component"" Source=""$source"" Name=""$name"" />"
        if ($name -eq 'dcc-buddy-voice.exe') {
            Add-WixLine '<Shortcut Id="VoiceShortcut" Name="DCC Buddy Voice" Directory="ProgramMenuFolder" Target="[INSTALLDIR]dcc-buddy-voice.exe" WorkingDirectory="INSTALLDIR" Icon="Buddy.ico" />'
            Add-WixLine '<RemoveFolder Id="RemoveVoice" Directory="INSTALLDIR" On="uninstall" />'
            Add-WixLine '<RemoveFolder Id="RemoveRootIfEmpty" Directory="VoiceRoot" On="uninstall" />'
        }
        if ($sub -and $file.Name -eq $files[0].Name) { Add-WixLine "<RemoveFolder Id=""Remove_$id"" Directory=""$id"" On=""uninstall"" />" }
        Add-WixLine '</Component>'
    }
    if ($sub) { Add-WixLine '</Directory>' }
}
Add-WixLine '</Directory></Directory></Directory></Directory><Feature Id="App" Title="DCC Buddy Voice" Level="1">'
foreach ($id in [regex]::Matches($xml.ToString(),'<Component Id="([^"]+)"')) {
    Add-WixLine ('<ComponentRef Id="'+$id.Groups[1].Value+'"/>')
}
Add-WixLine '</Feature></Product></Wix>'
$xml.ToString() | Set-Content -Encoding UTF8 -LiteralPath "$Root/voice.wxs"
& "$Wix/candle.exe" -nologo -arch x64 -out "$Root/voice.wixobj" "$Root/voice.wxs"
if ($LASTEXITCODE -ne 0) { throw 'WiX compilation failed' }
& "$Wix/light.exe" -nologo -spdb -out $Output "$Root/voice.wixobj"
if ($LASTEXITCODE -ne 0) { throw 'MSI validation failed' }
