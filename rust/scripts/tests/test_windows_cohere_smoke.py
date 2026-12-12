"""A correct transcript alone must not let the wrong Windows engine pass CI."""
from pathlib import Path
from subprocess import CompletedProcess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import test_windows_cohere as smoke


class WindowsSpeechTests(unittest.TestCase):
    def test_manual_whisper_requires_a_direct_load_of_the_bundled_model(self):
        log = f"whisper.cpp load {smoke.BUNDLED}\nWhisper inference completed"
        result = CompletedProcess([], 0, "your country", log)
        smoke.check_result(result, "whisper", None)
        for wrong in (log.replace(smoke.BUNDLED, "ggml-small.bin"), "trying Cohere CPU\n" + log):
            result.stderr = wrong
            with self.assertRaisesRegex(RuntimeError, "explicitly selected"):
                smoke.check_result(result, "whisper", None)

    def test_mandarin_requires_traditional_chinese_and_correct_times(self):
        result = CompletedProcess([], 0, "開放時間早上9點至下午五點。", "[lailaisay-stt] cohere-transcribe inference 1.0s")
        smoke.check_result(result, "cohere-transcribe", None, "zh-TW")
        for wrong in ("开放时间早上九点至下午五点", "開放時間早上酒店至下午五點", "開放時間早上九點至下午六點"):
            result.stdout = wrong
            with self.subTest(wrong=wrong), self.assertRaisesRegex(RuntimeError, "Traditional Chinese"):
                smoke.check_result(result, "cohere-transcribe", None, "zh-TW")

    def test_whisper_or_the_wrong_cohere_variant_cannot_satisfy_the_primary_test(self):
        nano = "cohere-transcribe-nano"
        log = f"[lailaisay-stt] {nano} inference 0.250s"
        result = CompletedProcess([], 0, "your country", log)
        smoke.check_result(result, nano, None)
        with self.assertRaisesRegex(RuntimeError, "Expected real"):
            smoke.check_result(result, "cohere-transcribe", None)
        result.stderr += "\n[lailaisay-stt] trying Whisper CPU"
        with self.assertRaisesRegex(RuntimeError, "Expected real"):
            smoke.check_result(result, nano, None)

    def test_avx2_failure_cannot_mask_a_broken_build_and_the_baseline_is_exercised(self):
        engine = "cohere-transcribe-nano"
        trace = f"[lailaisay-stt] {engine} inference 1.0s"
        result = CompletedProcess([], 0, "your country", "trying Cohere CPU AVX2\n" + trace)
        smoke.check_result(result, engine, None)
        with self.assertRaisesRegex(RuntimeError, "compatible Cohere"):
            smoke.check_result(result, engine, None, baseline=True)
        result.stderr = result.stderr.replace(trace, "trying Cohere CPU 相容模式\n" + trace)
        smoke.check_result(result, engine, None, baseline=True)
        with self.assertRaisesRegex(RuntimeError, "Cohere AVX2 failed"):
            smoke.check_result(result, engine, None)

    def test_fallback_requires_gpu_then_cpu_then_the_expected_whisper(self):
        attempts = ["trying Cohere GPU Vulkan", "trying Cohere CPU 相容模式", "trying Whisper CPU"]
        selected = f"Cohere 無法使用，已回退至 Whisper CPU 相容模式（{smoke.BUNDLED}）"
        result = CompletedProcess([], 0, "your country", "\n".join(attempts + [selected]))
        smoke.check_result(result, None, smoke.BUNDLED)
        with self.assertRaisesRegex(RuntimeError, "Wrong fallback"):
            smoke.check_result(result, None, "ggml-small.bin")
        for wrong in [attempts[1:], attempts[::2], attempts[::-1],
                      [attempts[0], "trying Cohere CPU AVX2", attempts[-1]]]:
            result.stderr = "\n".join(wrong + [selected])
            with self.assertRaisesRegex(RuntimeError, "Expected Cohere GPU"):
                smoke.check_result(result, None, smoke.BUNDLED)
