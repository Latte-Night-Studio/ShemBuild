[CmdletBinding()]
param(
    [string]$Version = "0.1.0-alpha.11",
    [string]$Cargo = "",
    [string]$Iscc = ""
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$cargoManifest = Join-Path $repoRoot "Cargo.toml"
$installerScript = Join-Path $repoRoot "installer\ShemBuild.iss"

if (-not $Cargo) {
    $Cargo = Get-Command cargo -ErrorAction SilentlyContinue |
        Select-Object -First 1 -ExpandProperty Source
}
if (-not $Cargo) {
    $candidate = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
    if (Test-Path $candidate) {
        $Cargo = $candidate
    }
}
if (-not $Cargo -or -not (Test-Path $Cargo)) {
    throw "The Rust toolchain (cargo) was not found. Install it with rustup or pass -Cargo <path>."
}

if (-not $Iscc) {
    $candidates = @(
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 7\ISCC.exe"),
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
        "C:\Program Files\Inno Setup 7\ISCC.exe",
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe"
    )
    $Iscc = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Iscc) {
    throw "Inno Setup compiler (ISCC.exe) was not found. Install Inno Setup 7 or pass -Iscc <path>."
}

if ($Version -notmatch "^(?<core>\d+\.\d+\.\d+)(?:-[0-9A-Za-z.-]+)?$") {
    throw "Version must be a semantic version without build metadata, for example 0.1.0-alpha.9."
}
$numericCore = $Matches["core"]
$versionInfoVersion = "$numericCore.0"

$manifestVersion = (Select-String -Path $cargoManifest -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
if ($manifestVersion -ne $Version) {
    throw "Cargo.toml declares version $manifestVersion, but -Version is $Version. Update the package version first; the app reports its Cargo version to the updater."
}

$artifacts = Join-Path $repoRoot "artifacts"
$publishRoot = Join-Path $artifacts "publish"
$publishDir = Join-Path $publishRoot "ShemBuild-$Version-win-x64"
$installerDir = Join-Path $artifacts "installer"
$setupPath = Join-Path $installerDir "ShemBuild-Setup-$Version-win-x64.exe"
$zipPath = Join-Path $installerDir "ShemBuild-v$Version-win-x64.zip"

New-Item -ItemType Directory -Force -Path $publishRoot, $installerDir | Out-Null
if (Test-Path $publishDir) {
    Remove-Item -Recurse -Force $publishDir
}
if (Test-Path $setupPath) {
    Remove-Item -Force $setupPath
}
if (Test-Path $zipPath) {
    Remove-Item -Force $zipPath
}

Write-Host "Building ShemBuild $Version (win-x64)..."
& $Cargo build --release --manifest-path $cargoManifest
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE."
}

$builtExe = Join-Path $repoRoot "target\release\shembuild-app.exe"
if (-not (Test-Path $builtExe)) {
    throw "Release executable was not found at $builtExe."
}

New-Item -ItemType Directory -Force -Path $publishDir | Out-Null
$appExe = Join-Path $publishDir "ShemBuild.App.exe"
Copy-Item -Path $builtExe -Destination $appExe -Force

$readmeTemplate = Join-Path $repoRoot "installer\README-ALPHA.txt"
$readme = [System.IO.File]::ReadAllText($readmeTemplate, [System.Text.Encoding]::UTF8)
$readme = $readme.Replace("__VERSION__", $Version)
[System.IO.File]::WriteAllText(
    (Join-Path $publishDir "README-ALPHA.txt"),
    $readme,
    [System.Text.UTF8Encoding]::new($false))

Write-Host "Building installer..."
& $Iscc `
    "/DAppVersion=$Version" `
    "/DVersionInfoVersion=$versionInfoVersion" `
    "/DPublishDir=$publishDir" `
    "/DOutputDir=$installerDir" `
    $installerScript
if ($LASTEXITCODE -ne 0) {
    throw "Inno Setup failed with exit code $LASTEXITCODE."
}
if (-not (Test-Path $setupPath)) {
    throw "Installer was not produced at $setupPath."
}

Write-Host "Creating portable ZIP..."
Compress-Archive -Path $publishDir -DestinationPath $zipPath -CompressionLevel Optimal

$files = @($setupPath, $zipPath)
$hashLines = foreach ($file in $files) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $file).Hash.ToLowerInvariant()
    "{0}  {1}" -f $hash, (Split-Path -Leaf $file)
}
$hashLines | Set-Content -Encoding ascii -Path (Join-Path $installerDir "SHA256SUMS.txt")

Write-Host ""
Write-Host "Artifacts:"
foreach ($file in $files) {
    $item = Get-Item $file
    Write-Host ("  {0}  ({1:N0} bytes)" -f $item.FullName, $item.Length)
}
Write-Host ""
$hashLines
