# Portable lailaisay folder for Windows (lailaisay-app.exe + README). Not an MSI.
#
#   cd rust
#   powershell -File scripts/package-windows.ps1
#   powershell -File scripts/package-windows.ps1 -Features mic,whisper,windows-cohere -Zip
#   powershell -File scripts/package-windows.ps1 -SkipBuild -BinPath target\release\lailaisay-app.exe
#
# Layout-only (CI / docs check, no real exe required):
#   powershell -File scripts/package-windows.ps1 -LayoutOnly
[CmdletBinding()]
param(
    [string]$Features = "mic,whisper,windows-cohere",
    [switch]$SkipBuild,
    [switch]$LayoutOnly,
    [switch]$Zip,
    [string]$BinPath = "",
    [string]$OutDir = "",
    [string]$VcRedistDir = ""
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'windows-speech-payload.ps1')
. (Join-Path $PSScriptRoot 'windows-runtime.ps1')
# windows-cohere enables Whisper transitively, including for custom feature lists.
$bundleSpeech = $Features -match '(^|[,/\s])(whisper|windows-cohere)($|[,\s])'
if (-not $OutDir) {
    $OutDir = Join-Path $Root "dist\windows\lailaisay"
}

function Write-AppReadme {
    param([string]$DestDir, [string]$BinName)
    $readme = @"
lailaisay (Windows)
=============

Hold-to-talk voice input. Notification-area tray: 開啟設定 / 修正上一句並學習… / 結束 lailaisay.
Closing Settings hides to the tray when the icon is present.

Run:

  .\$BinName

Choose Cohere Transcribe 2.0 Q8 for accuracy or Nano Q8 for speed in Settings.
Both engines try Vulkan first, then AVX2 on supported CPUs, then the compatible CPU worker.
The bundled multilingual Whisper Small Q5_1 model provides an offline fallback.
Includes pure-Rust VAD silence protection, Taiwan-Mandarin phonetic matching, confidence-gated
beam rescoring, and Quick-Fix correction learning (tray: 修正上一句並學習…).
The GPU worker is isolated: missing drivers or native GPU failures retry the same audio on CPU.

  ./scripts/build-windows.ps1

Default hotkey: Win+Shift+Space (⌘⇧Space in settings). Speak-to-Edit:
Alt+Shift+Space. Change the chord in Settings if Win+Shift fights another app.

Permissions:
  Settings → Privacy & security → Microphone → allow lailaisay (or this terminal).
  WH_KEYBOARD_LL does not show a TCC prompt. If the hook fails, allow lailaisay
  in antivirus / ransomware protection and relaunch.

See WINDOWS.md in the repo for paste limits, CI, and packaging notes.
No API keys or Ollama required. GPU use requires a compatible Vulkan driver.
Users do not need the Vulkan SDK. If GPU fails, update the display driver and
restart lailaisay to retry.
Keep all worker executables, $bundledWhisperModel and $bundledWhisperLicense beside lailaisay-app.exe.
"@
    Set-Content -Path (Join-Path $DestDir "README.txt") -Value $readme -Encoding UTF8
}

function Write-PortableArchive {
    param([string]$Directory, [switch]$IncludeChecksum)
    $zipPath = Join-Path (Split-Path -Parent $Directory) 'lailaisay-windows.zip'
    foreach ($file in @($zipPath, "$zipPath.sha256")) {
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
    }
    Compress-Archive -LiteralPath $Directory -DestinationPath $zipPath
    if ($IncludeChecksum) {
        $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        # macOS shasum -c treats the CR in a Windows line ending as part of the filename.
        Set-Content -LiteralPath "$zipPath.sha256" -Encoding ASCII -NoNewline -Value "$hash  $(Split-Path -Leaf $zipPath)`n"
    }
    Write-Host "Wrote $zipPath"
}

if (-not $LayoutOnly) {
    $version = & (Join-Path $PSScriptRoot 'package-windows-installer.ps1') -VersionOnly
}
function Initialize-PortableFolder {
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    Get-ChildItem -LiteralPath $OutDir -Force | Remove-Item -Recurse -Force
}

if ($LayoutOnly) {
    Initialize-PortableFolder
    $stub = Join-Path $OutDir "lailaisay-app.exe.txt"
    Set-Content -Path $stub -Value "lailaisay Windows layout stub. Build on Windows without -LayoutOnly." -Encoding UTF8
    Write-AppReadme -DestDir $OutDir -BinName "lailaisay-app.exe"
    $winMd = Join-Path $Root "WINDOWS.md"
    if (Test-Path $winMd) {
        Copy-Item $winMd (Join-Path $OutDir "WINDOWS.md")
    }
    Write-Host "Laid out $OutDir (layout-only stub)."
    if ($Zip) { Write-PortableArchive -Directory $OutDir }
    exit 0
}

$bin = $BinPath
if (-not $bin) {
    $rel = Join-Path $Root "target\release\lailaisay-app.exe"
    $debug = Join-Path $Root "target\debug\lailaisay-app.exe"
    if ($SkipBuild) {
        if (Test-Path $rel) { $bin = $rel }
        elseif (Test-Path $debug) { $bin = $debug }
        else {
            throw "lailaisay-app.exe not found. Pass -BinPath or build first."
        }
    } else {
        Push-Location $Root
        try {
            if ($bundleSpeech) {
                & (Join-Path $PSScriptRoot "build-windows.ps1")
            } else {
            $cargoArgs = @("build", "--release", "-p", "lailaisay-app")
            if ($Features) {
                $cargoArgs += @("--features", $Features)
            }
            Write-Host "cargo $($cargoArgs -join ' ')"
            & cargo @cargoArgs
            if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
            }
        } finally {
            Pop-Location
        }
        $bin = $rel
    }
}

if (-not (Test-Path -LiteralPath $bin -PathType Leaf)) {
    throw "lailaisay-app binary not found: $bin"
}

# Validate all speech assets before replacing an existing portable folder.
$sources = @()
$runtime = $null
if ($bundleSpeech) {
    $binDir = Split-Path -Parent (Resolve-Path -LiteralPath $bin).Path
    foreach ($file in $speechPayload) {
        $source = if ($file -eq $bundledWhisperLicense) {
            Join-Path $Root "windows/$file"
        } else {
            Join-Path $binDir $file
        }
        if (-not (Test-Path -LiteralPath $source -PathType Leaf) -or (Get-Item -LiteralPath $source).Length -eq 0) {
            throw "Missing speech payload: $source. Run scripts/build-windows.ps1 first."
        }
        if ($file -eq $bundledWhisperModel -and -not (Test-BundledWhisperModel $source)) {
            throw "Bad size or SHA-256 for $file"
        }
        $sources += $source
    }
    $runtime = Resolve-WindowsRuntime -VcRedistDir $VcRedistDir
}
Initialize-PortableFolder
$exeName = "lailaisay-app.exe"
Copy-Item -LiteralPath $bin -Destination (Join-Path $OutDir $exeName)
foreach ($source in $sources) { Copy-Item -LiteralPath $source -Destination $OutDir }
$diagnostics = @'
@echo off
cd /d "%~dp0"
powershell.exe -NoProfile -Command "$ErrorActionPreference='Stop'; $app=Join-Path (Get-Location) 'lailaisay-app.exe'; if (Get-Process -Name lailaisay-app -ErrorAction SilentlyContinue) { Write-Host 'Close all lailaisay processes before diagnostics.'; exit 2 }; $log=Join-Path $env:TEMP 'lailaisay-diagnostic.log'; $prefix=Join-Path $env:TEMP ('lailaisay-'+[DateTime]::Now.ToString('yyyyMMdd-HHmmss')); $started=Get-Date -Format o; $p=Start-Process -FilePath $app -PassThru -RedirectStandardOutput ($prefix+'.out') -RedirectStandardError ($prefix+'.err'); Write-Host ('lailaisay PID: '+$p.Id+' - close lailaisay to finish'); Write-Host ('Live log: '+$prefix+'.err'); $p.WaitForExit(); $p.Refresh(); $code=$p.ExitCode; if ($null -eq $code) { throw 'Process exit code unavailable' }; $hex='{0:X8}' -f [BitConverter]::ToUInt32([BitConverter]::GetBytes([int]$code),0); @('Started: '+$started; 'Finished: '+(Get-Date -Format o); 'Exe: '+$app; 'PID: '+$p.Id; 'SHA256: '+(Get-FileHash $app -Algorithm SHA256).Hash; 'CPU: '+(Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0').ProcessorNameString; '--- stderr ---'; Get-Content ($prefix+'.err'); '--- stdout ---'; Get-Content ($prefix+'.out'); 'Exit code: '+$code+' (0x'+$hex+')') | Set-Content $log -Encoding UTF8; Write-Host ('Exit code: '+$code+' (0x'+$hex+')'); Write-Host ('Log: '+$log)"
pause
'@
Set-Content -Path (Join-Path $OutDir "lailaisay-diagnostics.cmd") -Value $diagnostics -Encoding ASCII

Copy-Item (Join-Path $Root "crates\lailaisay-app\assets\fonts\OFL.txt") (Join-Path $OutDir "FONT-LICENSE.txt")
Write-AppReadme -DestDir $OutDir -BinName $exeName
$winMd = Join-Path $Root "WINDOWS.md"
if (Test-Path $winMd) {
    Copy-Item $winMd (Join-Path $OutDir "WINDOWS.md")
}
$license = Join-Path (Split-Path $Root) "LICENSE"
if (Test-Path $license) {
    Copy-Item $license (Join-Path $OutDir "LICENSE")
}
Write-WindowsRuntimeAndBuildInfo -Destination $OutDir -Version $version -Runtime $runtime

Write-Host "Copied $bin → $(Join-Path $OutDir $exeName)"
Write-Host "Portable folder: $OutDir"

if ($Zip) { Write-PortableArchive -Directory $OutDir -IncludeChecksum }

Write-Host ""
Write-Host "Run: $(Join-Path $OutDir $exeName)"
Write-Host "Tray: 開啟設定 / 修正上一句並學習… / 結束 lailaisay. Close Settings hides to the tray."
Write-Host "Hold Win+Shift+Space to dictate (SendInput Ctrl+V)."
