# Build isolated GPU / CPU workers. Different target dirs prevent CMake cache leakage.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'windows-speech-payload.ps1')

function Get-BundledWhisperModel {
    $destination = Join-Path $root "target/release/$bundledWhisperModel"
    if (Test-BundledWhisperModel $destination) { return }
    $revision = '5359861c739e955e79d9a303bcbc70fb988958b1'
    $url = "https://huggingface.co/ggerganov/whisper.cpp/resolve/$revision/$bundledWhisperModel"
    $partial = "$destination.$([guid]::NewGuid()).partial"
    try {
        curl.exe --fail --location --retry 3 --max-time 600 --output $partial $url
        if ($LASTEXITCODE -ne 0) { throw 'Bundled Whisper model download failed' }
        if (-not (Test-BundledWhisperModel $partial)) { throw "Bad size or SHA-256 for $bundledWhisperModel" }
        Move-Item -LiteralPath $partial -Destination $destination -Force
    } finally {
        if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial -Force }
    }
}

function Get-NativeOutput {
    param($Records, [string]$Crate)
    $native = @($Records | Where-Object {
        $_.reason -eq 'build-script-executed' -and $_.package_id -like "*#$Crate@*"
    })
    if ($native.Count -ne 1) { throw "Expected one $Crate build, got $($native.Count)" }
    return $native[0].out_dir
}

function Assert-WhisperRelease {
    param($Messages, [string]$Backend)
    $records = $Messages | ForEach-Object { ConvertFrom-Json -InputObject $_ }
    $out = Get-NativeOutput $records 'whisper-rs-sys'
    $cache = Join-Path $out 'build/CMakeCache.txt'
    $flags = Get-Content -LiteralPath $cache
    foreach ($lang in 'C', 'CXX') {
        $line = @($flags -cmatch "^CMAKE_${lang}_FLAGS_RELEASE:[^=]+=")
        if ($line.Count -ne 1) { throw "Missing Whisper $Backend $lang Release flags in $cache" }
        $argsUsed = ($line[0] -split '=', 2)[1] -split '\s+'
        foreach ($flag in '/O2', '/Ob2', '/DNDEBUG') {
            if ($argsUsed -cnotcontains $flag) { throw "Missing $flag for Whisper $Backend $lang in $cache" }
        }
    }
    Write-Host "Verified Whisper $Backend Release optimization: $cache"
}

# The two native libraries each statically link their own ggml. Never unify
# Whisper and Cohere features in the same Cargo invocation.
function Build-CohereWorker {
    param([string]$TargetDir, [switch]$Vulkan, [switch]$Avx2)
    if ($Avx2 -and $Vulkan) { throw 'AVX2 and Vulkan require separate Cohere workers' }
    $backend = if ($Vulkan) { 'vulkan' } elseif ($Avx2) { 'avx2' } else { 'cpu' }
    $feature = if ($Vulkan) { 'cohere-vulkan' } else { 'cohere-worker' }
    # Start each build from the same portable options, even after an AVX2 build.
    $options = foreach ($flag in $portableFlags) {
        $value = if ($Avx2 -and $flag -in @('AVX', 'AVX2', 'FMA', 'F16C')) { 'ON' } else { 'OFF' }
        "GGML_${flag}:BOOL=$value"
    }
    $env:TRANSCRIBE_CMAKE_ARGS = '-DTRANSCRIBE_X86_CONSERVATIVE=ON -D' + ($options -join ' -D')
    $workerArgs = @('--locked', '-p', 'lailaisay-stt', '--no-default-features', '--features', $feature)
    $deps = cargo tree @workerArgs --edges 'normal,build' --prefix none --color never
    if ($LASTEXITCODE -ne 0 -or $deps -match '^whisper-rs(-sys)? ') {
        throw "Cannot verify isolation from whisper-rs for $feature"
    }
    $workerArgs += @('--release', '--target-dir', $TargetDir, '--bin', 'lailaisay-cohere-worker',
        '--message-format=json-render-diagnostics')
    if ($Vulkan) {
        # transcribe-cpp-sys links vulkan-1 by name. Give the final Rust link
        # the import library location, without changing the user's LIB flags.
        $lib = Join-Path $env:VULKAN_SDK 'Lib'
        if (-not (Test-Path -LiteralPath (Join-Path $lib 'vulkan-1.lib'))) { throw "Missing vulkan-1.lib in $lib" }
        # SDK 1.4.309.0 puts the package in Lib/cmake but its imported
        # include path points one directory above the SDK. Use ggml's override.
        $spirv = Join-Path $lib 'cmake'
        if (Test-Path -LiteralPath (Join-Path $spirv 'SPIRV-HeadersConfig.cmake')) {
            $include = Join-Path $env:VULKAN_SDK 'Include'
            $env:TRANSCRIBE_CMAKE_ARGS += " -DSPIRV-Headers_DIR:PATH=`"$spirv`" -DGGML_VULKAN_SPIRV_INCLUDE_DIR:PATH=`"$include`""
        }
        $messages = cargo rustc @workerArgs -- -L "native=$lib"
    } else {
        $messages = cargo build @workerArgs
    }
    if ($LASTEXITCODE -ne 0) { throw "Cohere $backend worker build failed" }

    # Take paths from this Cargo invocation. A wildcard in target/release/build
    # misses split build directories and can pick up caches from older builds.
    $records = $messages | ForEach-Object { ConvertFrom-Json -InputObject $_ }
    $out = Get-NativeOutput $records 'transcribe-cpp-sys'
    $workers = @($records | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'lailaisay-cohere-worker' -and $_.executable
    })
    if ($workers.Count -ne 1) {
        throw "Ambiguous Cohere $backend output: $($workers.Count) executables"
    }
    $cache = Join-Path $out 'build/CMakeCache.txt'
    if (-not (Test-Path -LiteralPath $cache -PathType Leaf)) { throw "Missing transcribe.cpp $backend cache: $cache" }
    $flags = Get-Content -LiteralPath $cache
    foreach ($option in $options) {
        if ($flags -notcontains $option) { throw "Unsafe Cohere $backend CPU flag: expected $option in $cache" }
    }
    # Use the installed manifest that transcribe-cpp-sys used to link the worker.
    $linkFile = Join-Path $out 'lib/transcribe-link.json'
    if (-not (Test-Path -LiteralPath $linkFile -PathType Leaf)) { $linkFile = Join-Path $out 'lib64/transcribe-link.json' }
    $link = Get-Content -LiteralPath $linkFile -Raw | ConvertFrom-Json
    if ($link.shared -or $link.backend_dl -or $link.backends -notcontains 'cpu' -or
        ($link.backends -contains 'vulkan') -ne $Vulkan.IsPresent -or
        ($link.system_libs -contains 'vulkan-1') -ne $Vulkan.IsPresent) {
        throw "Unexpected native dependency in Cohere $backend build: $linkFile"
    }
    Write-Host "Verified Cohere $backend build: $cache, $linkFile"
    Copy-Item -LiteralPath $workers[0].executable -Destination "target/release/lailaisay-cohere-$backend.exe" -Force
}

Push-Location $root
$previousInclude = $env:CMAKE_PROJECT_INCLUDE
$previousCmakeArgs = $env:CMAKE_ARGS
$previousTranscribeArgs = $env:TRANSCRIBE_CMAKE_ARGS
$previousTranscribeDir = $env:TRANSCRIBE_DIR
try {
    $env:CMAKE_PROJECT_INCLUDE = Join-Path $root 'cmake/windows-portable.cmake'
    $messages = cargo build --locked --release --message-format=json-render-diagnostics -p lailaisay-app -p lailaisay-stt --features lailaisay-app/mic,lailaisay-app/whisper,lailaisay-app/windows-cohere --bin lailaisay-app --bin lailaisay-whisper-worker
    if ($LASTEXITCODE -ne 0) { throw 'CPU app/worker build failed' }
    Assert-WhisperRelease $messages 'cpu'
    Copy-Item target/release/lailaisay-whisper-worker.exe target/release/lailaisay-whisper-cpu.exe -Force

    $env:CMAKE_PROJECT_INCLUDE = Join-Path $root 'cmake/windows-avx2.cmake'
    $messages = cargo build --locked --release --message-format=json-render-diagnostics --target-dir target/windows-avx2 -p lailaisay-stt --features whisper --bin lailaisay-whisper-worker
    if ($LASTEXITCODE -ne 0) { throw 'AVX2 worker build failed' }
    Assert-WhisperRelease $messages 'avx2'
    Copy-Item target/windows-avx2/release/lailaisay-whisper-worker.exe target/release/lailaisay-whisper-avx2.exe -Force

    $env:CMAKE_PROJECT_INCLUDE = Join-Path $root 'cmake/windows-portable.cmake'
    $messages = cargo build --locked --release --message-format=json-render-diagnostics --target-dir target/windows-vulkan -p lailaisay-stt --features vulkan --bin lailaisay-whisper-worker
    if ($LASTEXITCODE -ne 0) { throw 'Vulkan worker build failed' }
    Assert-WhisperRelease $messages 'vulkan'
    Copy-Item target/windows-vulkan/release/lailaisay-whisper-worker.exe target/release/lailaisay-whisper-vulkan.exe -Force

    # Keep the transcribe.cpp source build portable even with an old CMake cache.
    # Its build script accepts CMAKE_ARGS after TRANSCRIBE_CMAKE_ARGS, and a
    # prebuilt TRANSCRIBE_DIR would bypass the source settings entirely.
    $env:CMAKE_PROJECT_INCLUDE = $null
    $env:CMAKE_ARGS = $null
    $env:TRANSCRIBE_DIR = $null
    $portableFlags = @('NATIVE', 'SSE42', 'AVX', 'AVX_VNNI', 'AVX2', 'BMI2', 'FMA', 'F16C',
        'AVX512', 'AVX512_VBMI', 'AVX512_VNNI', 'AVX512_BF16', 'AMX_TILE', 'AMX_INT8', 'AMX_BF16', 'OPENMP')
    # Short, independent roots keep nested Vulkan shader builds under MAX_PATH.
    $targets = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { Join-Path $root 'target' }
    Build-CohereWorker -TargetDir (Join-Path $targets 'tc')
    Build-CohereWorker -TargetDir (Join-Path $targets 'ta') -Avx2
    Build-CohereWorker -TargetDir (Join-Path $targets 'tv') -Vulkan
    Get-BundledWhisperModel
} finally {
    $env:CMAKE_PROJECT_INCLUDE = $previousInclude
    $env:CMAKE_ARGS = $previousCmakeArgs
    $env:TRANSCRIBE_CMAKE_ARGS = $previousTranscribeArgs
    $env:TRANSCRIBE_DIR = $previousTranscribeDir
    Pop-Location
}
