"""A correct transcript alone must not let the wrong Windows engine pass CI."""
from pathlib import Path
from subprocess import CompletedProcess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import test_windows_cohere as smoke


class WindowsSpeechTests(unittest.TestCase):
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

    def test_fallback_requires_gpu_then_cpu_then_the_expected_whisper(self):
        attempts = ["trying Cohere GPU Vulkan", "trying Cohere CPU", "trying Whisper CPU"]
        selected = f"Cohere 無法辨識，已回退至 Whisper CPU 相容模式（{smoke.TINY}）"
        result = CompletedProcess([], 0, "your country", "\n".join(attempts + [selected]))
        smoke.check_result(result, None, smoke.TINY)
        with self.assertRaisesRegex(RuntimeError, "Wrong fallback"):
            smoke.check_result(result, None, "ggml-small.bin")
        for wrong in [attempts[1:], attempts[::2], attempts[::-1]]:
            result.stderr = "\n".join(wrong + [selected])
            with self.assertRaisesRegex(RuntimeError, "Expected Cohere GPU"):
                smoke.check_result(result, None, smoke.TINY)
