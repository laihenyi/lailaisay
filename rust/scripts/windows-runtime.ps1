# Only the matching Visual Studio x64 CRT redistributables belong beside the app.
$requiredVcDlls = @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')

function Resolve-WindowsRuntime {
    param([string]$VcRedistDir)
    if (-not $VcRedistDir) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
        $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($LASTEXITCODE -ne 0 -or -not $vs) { throw 'Visual C++ redistributable directory not found' }
        $versions = Get-ChildItem -LiteralPath (Join-Path $vs 'VC/Redist/MSVC') -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending
        foreach ($candidate in $versions) {
            $x64 = Join-Path $candidate.FullName 'x64'
            if (-not (Test-Path -LiteralPath $x64 -PathType Container)) { continue }
            $crt = Get-ChildItem -LiteralPath $x64 -Directory -Filter 'Microsoft.VC*.CRT' | Select-Object -First 1
            if ($crt) { $VcRedistDir = $crt.FullName; break }
        }
    }
    if (-not $VcRedistDir) { throw 'x64 VC runtime not found; pass -VcRedistDir from the matching build tools' }
    $dir = Get-Item -LiteralPath $VcRedistDir
    # Apply the same source restriction to explicit paths. Never package System32.
    if ($dir.FullName.Replace('\', '/').TrimEnd('/') -notmatch '/VC/Redist/MSVC/\d+\.\d+\.\d+/x64/Microsoft\.VC\d+\.CRT$') {
        throw 'Use the Visual Studio VC/Redist/MSVC/<version>/x64/Microsoft.VC*.CRT directory'
    }
    foreach ($dll in $requiredVcDlls) {
        $path = Join-Path $dir.FullName $dll
        if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
            throw "Missing redistributable: $dll"
        }
    }
    $runtimeVersion = (Get-Item -LiteralPath (Join-Path $dir.FullName 'vcruntime140.dll')).VersionInfo.FileVersion
    if ([string]::IsNullOrWhiteSpace($runtimeVersion)) { throw 'Missing vcruntime140.dll file version' }
    return [pscustomobject]@{
        Dlls = @(Get-ChildItem -LiteralPath $dir.FullName -File -Filter '*.dll')
        Version = $runtimeVersion
    }
}

function Write-WindowsRuntimeAndBuildInfo {
    param([string]$Destination, [string]$Version, $Runtime)
    $info = [ordered]@{ version = $Version; commit = $env:GITHUB_SHA }
    if ($Runtime) {
        foreach ($dll in $Runtime.Dlls) {
            # ZIP paths must also match the release verifier on case-sensitive hosts.
            $target = Join-Path $Destination ($dll.Name.ToLowerInvariant())
            Copy-Item -LiteralPath $dll.FullName -Destination $target -Force
        }
        @'
Microsoft Visual C++ runtime files are redistributed from the Visual Studio
VC/Redist/MSVC/x64 CRT directory. Copyright Microsoft Corporation.
These files are subject to Microsoft's software license terms, not lailaisay's MIT license.
https://learn.microsoft.com/cpp/windows/redistributing-visual-cpp-files
App-local runtime updates are delivered with subsequent lailaisay releases.
lailaisay's bundled Noto font license is in FONT-LICENSE.txt.
The bundled Whisper model license is in WHISPER-LICENSE.txt.
'@ | Set-Content -LiteralPath (Join-Path $Destination 'THIRD-PARTY-NOTICES.txt') -Encoding UTF8
        $info.runtimeSourceVersion = $Runtime.Version
    }
    $info | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Destination 'build-info.json') -Encoding UTF8
}
