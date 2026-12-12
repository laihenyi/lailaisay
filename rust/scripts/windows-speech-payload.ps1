# Shared by the build, both packagers and the disposable installer smoke test.
$whisperWorkers = @(
    'lailaisay-whisper-cpu.exe',
    'lailaisay-whisper-avx2.exe',
    'lailaisay-whisper-vulkan.exe'
)
$cohereWorkers = @('lailaisay-cohere-cpu.exe', 'lailaisay-cohere-vulkan.exe')
$bundledWhisperModel = 'ggml-tiny-q5_1.bin'
$bundledWhisperLicense = 'WHISPER-LICENSE.txt'
$speechPayload = $whisperWorkers + $cohereWorkers + @($bundledWhisperModel, $bundledWhisperLicense)

function Test-BundledWhisperModel {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    if ((Get-Item -LiteralPath $Path).Length -ne 32152673) { return $false }
    $expected = '818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7'
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $expected
}
