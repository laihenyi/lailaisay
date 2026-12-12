# Shared by the build, both packagers and the disposable installer smoke test.
$whisperWorkers = @(
    'lailaisay-whisper-cpu.exe',
    'lailaisay-whisper-avx2.exe',
    'lailaisay-whisper-vulkan.exe'
)
$cohereWorkers = @('lailaisay-cohere-cpu.exe', 'lailaisay-cohere-avx2.exe', 'lailaisay-cohere-vulkan.exe')
$bundledWhisperModel = 'ggml-small-q5_1.bin'
$bundledWhisperLicense = 'WHISPER-LICENSE.txt'
$speechPayload = $whisperWorkers + $cohereWorkers + @($bundledWhisperModel, $bundledWhisperLicense)

function Test-BundledWhisperModel {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    if ((Get-Item -LiteralPath $Path).Length -ne 190085487) { return $false }
    $expected = 'ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb'
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $expected
}
