param(
    [string]$Source="$PSScriptRoot/../.work/cuemesh-source",
    [string]$Destination="$PSScriptRoot/../.work/vendor/tools",
    [string]$Target="$PSScriptRoot/../.work/cuemesh-target"
)
$ErrorActionPreference='Stop'
$revision='fd3a3ee3121f7aba6e696f540ba7f0beeccfeeaf'
if ((git -C $Source rev-parse HEAD) -ne $revision -or (git -C $Source status --porcelain --untracked-files=no)) {
    throw "Expected an unmodified CueMesh checkout at $revision"
}
& cargo build --manifest-path "$Source/Cargo.toml" --target-dir $Target --release --locked --bin cuemesh
if ($LASTEXITCODE){throw 'CueMesh build failed'}
[void](New-Item -ItemType Directory -Force $Destination)
Copy-Item -LiteralPath "$Target/release/cuemesh.exe" -Destination "$Destination/cuemesh.exe" -Force
$env:DCC_SKYDIVE_CUEMESH_SHA256=(Get-FileHash -LiteralPath "$Destination/cuemesh.exe").Hash.ToLowerInvariant()
& "$Destination/cuemesh.exe" --version
if ($LASTEXITCODE){throw 'CueMesh executable failed'}
