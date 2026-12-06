[CmdletBinding()]
param(
    [string]$Version = "0.1.0-alpha.7",
    [string]$Configuration = "Release",
    [string]$Runtime = "win-x64",
    [string]$Dotnet = "",
    [string]$Iscc = ""
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$project = Join-Path $repoRoot "src\ShemBuild.App\ShemBuild.App.csproj"
$installerScript = Join-Path $repoRoot "installer\ShemBuild.iss"

if (-not $Dotnet) {
    $Dotnet = Get-Command dotnet -ErrorAction SilentlyContinue |
        Select-Object -First 1 -ExpandProperty Source
}
if (-not $Dotnet) {
    $candidate = Join-Path $env:LOCALAPPDATA "dotnet10\dotnet.exe"
    if (Test-Path $candidate) {
        $Dotnet = $candidate
    }
}
if (-not $Dotnet -or -not (Test-Path $Dotnet)) {
    throw "The .NET SDK was not found. Install the .NET 10 SDK or pass -Dotnet <path>."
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
    throw "Version must be a semantic version without build metadata, for example 0.1.0-alpha.7."
}
$numericCore = $Matches["core"]
$versionInfoVersion = "$numericCore.0"

$artifacts = Join-Path $repoRoot "artifacts"
$publishRoot = Join-Path $artifacts "publish"
$publishDir = Join-Path $publishRoot "ShemBuild-$Version-$Runtime"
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

Write-Host "Publishing ShemBuild $Version ($Runtime)..."
& $Dotnet publish $project `
    -c $Configuration `
    -r $Runtime `
    --self-contained true `
    -p:Platform=x64 `
    -p:WindowsAppSDKSelfContained=true `
    -p:PublishSingleFile=false `
    -p:PublishTrimmed=false `
    -p:Version=$Version `
    -o $publishDir
if ($LASTEXITCODE -ne 0) {
    throw "dotnet publish failed with exit code $LASTEXITCODE."
}

$appExe = Join-Path $publishDir "ShemBuild.App.exe"
if (-not (Test-Path $appExe)) {
    throw "Published application executable was not found at $appExe."
}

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
