# Wrap the already-tested complete app folder in an Inno Setup per-user installer.
[CmdletBinding()]
param(
    [string]$PayloadDir = '',
    [string]$Version = '',
    [string]$IsccPath = '',
    [string]$VcRedistDir = '',
    [string]$OutDir = '',
    [switch]$VersionOnly
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Version) {
    $manifest = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    $match = [regex]::Match($manifest, '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"')
    if (-not $match.Success) { throw 'Workspace release version missing' }
    $build = if ($env:GITHUB_RUN_NUMBER) { [int]$env:GITHUB_RUN_NUMBER } else { 0 }
    $Version = "$($match.Groups[1].Value).$build"
}
if ($Version -notmatch '^\d+\.\d+\.\d+\.\d+$' -or
    @($Version.Split('.') | Where-Object { [int64]$_ -gt 65535 }).Count -gt 0) {
    throw 'Installer version must contain four integers in 0..65535'
}
# The portable packager uses this same version before any installer tools or payload are needed.
if ($VersionOnly) { return $Version }
. (Join-Path $PSScriptRoot 'windows-speech-payload.ps1')
. (Join-Path $PSScriptRoot 'windows-runtime.ps1')
if (-not $PayloadDir) { $PayloadDir = Join-Path $root 'dist/windows/lailaisay' }
$PayloadDir = (Resolve-Path -LiteralPath $PayloadDir).Path
foreach ($file in ($speechPayload + @('lailaisay-app.exe', 'lailaisay-diagnostics.cmd', 'FONT-LICENSE.txt', 'LICENSE'))) {
    $path = Join-Path $PayloadDir $file
    if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or
        ($Version -ne '0.0.0.0' -and (Get-Item -LiteralPath $path).Length -eq 0)) {
        throw "Incomplete payload: $file"
    }
}
# The zero-version CI fixture only exercises Inno Setup's file layout.
if ($Version -ne '0.0.0.0' -and -not (Test-BundledWhisperModel (Join-Path $PayloadDir $bundledWhisperModel))) {
    throw "Bad size or SHA-256 for $bundledWhisperModel"
}
if (-not $IsccPath) {
    $IsccPath = Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6/ISCC.exe'
}
if (-not (Test-Path $IsccPath)) { throw 'Install Inno Setup 6.5+ or pass -IsccPath' }
$chinese = Join-Path $root 'windows/Languages/ChineseTraditional.isl'
if (-not (Test-Path $chinese)) { throw 'Bundled Traditional Chinese language file missing' }

$runtime = Resolve-WindowsRuntime -VcRedistDir $VcRedistDir

if (-not $OutDir) { $OutDir = Join-Path $root 'dist/windows/installer' }
$output = $OutDir
$staging = Join-Path $output 'payload'
New-Item -ItemType Directory -Force $output | Out-Null
if (Test-Path $staging) { Remove-Item $staging -Recurse -Force }
New-Item -ItemType Directory $staging | Out-Null
# Always source the app-local runtime from the Visual Studio redistributables.
Get-ChildItem -LiteralPath $PayloadDir | Where-Object { $_.Extension -ne '.dll' } |
    Copy-Item -Destination $staging -Recurse
Write-WindowsRuntimeAndBuildInfo -Destination $staging -Version $Version -Runtime $runtime
& $IsccPath "/DAppVersion=$Version" "/DPayloadDir=$staging" "/DInstallerOutputDir=$output" (Join-Path $root 'windows/lailaisay.iss')
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed ($LASTEXITCODE)" }
$installer = Join-Path $output "lailaisay-Setup-$Version-x64.exe"
if (-not (Test-Path $installer)) { throw 'Installer output missing' }
$hash = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLowerInvariant()
# Use one LF so macOS shasum -c can read this file as well.
Set-Content -LiteralPath "$installer.sha256" -Encoding ASCII -NoNewline -Value "$hash  $(Split-Path $installer -Leaf)`n"
Write-Host "Installer: $installer"
