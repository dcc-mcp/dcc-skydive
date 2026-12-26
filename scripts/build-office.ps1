param([Parameter(Mandatory)][string]$Destination,[string]$Interop = "$PSScriptRoot/../.work/vendor/lib/net20/Microsoft.Office.Interop.PowerPoint.dll")
$ErrorActionPreference = 'Stop'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
New-Item -ItemType Directory -Force $Destination | Out-Null
$exe = Join-Path (Resolve-Path $Destination) 'dcc-skydive-powerpoint.exe'
& $compiler /nologo /optimize+ /target:exe "/link:$((Resolve-Path $Interop).Path)" /r:System.Web.Extensions.dll /r:System.Drawing.dll /r:Microsoft.CSharp.dll "/out:$exe" (Resolve-Path "$PSScriptRoot/../office/PowerPoint.cs").Path
if ($LASTEXITCODE -ne 0) { throw 'Could not build PowerPoint document adapter' }
