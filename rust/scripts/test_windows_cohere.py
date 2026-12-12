"""Exercise the packaged Windows host, its actual workers and the offline fallback."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

FULL = "cohere-transcribe-2.0-Q8_0.gguf"
NANO = "cohere-transcribe-2.0-nano-Q8_0.gguf"
TINY = "ggml-tiny-q5_1.bin"


def check_result(result, engine, fallback):
    log = result.stderr
    if result.returncode or "country" not in result.stdout.lower():
        raise RuntimeError(f"Speech missing or app exited with {result.returncode}")
    if fallback:
        attempts = ["trying Cohere GPU Vulkan", "trying Cohere CPU", "trying Whisper"]
        positions = [log.find(item) for item in attempts]
        if min(positions) < 0 or positions != sorted(positions):
            raise RuntimeError("Expected Cohere GPU, Cohere CPU, then Whisper")
        if not any("已回退至 Whisper" in line and fallback in line for line in log.splitlines()):
            raise RuntimeError(f"Wrong fallback, expected {fallback}")
    elif f"[lailaisay-stt] {engine} inference " not in log or "trying Whisper" in log:
        raise RuntimeError(f"Expected real {engine} inference without Whisper")


def exercise(app, assets, installed):
    weights = assets / "Cohere 語音測試"
    audio = assets / "lailaisay-jfk.wav"
    with tempfile.TemporaryDirectory(dir=assets, prefix="離線 test ") as folder:
        scratch = Path(folder)
        cache = scratch / "models"
        cache.mkdir()
        config = scratch / "settings.json"
        env = {k: v for k, v in os.environ.items() if not k.startswith("TOK_")}
        env.update(TOK_MODELS_DIR=str(cache), TOK_CONFIG=str(config),
                   TOK_GLOSSARY=str(scratch / "glossary.json"),
                   TOK_CUSTOM_WORDS=str(scratch / "words.json"),
                   TOK_CORRECTION_HISTORY=str(scratch / "history.json"))

        def recognize(model, engine=None, fallback=None):
            settings = json.dumps(dict(outputLanguage="en", preferTraditionalChinese=False,
                                       selectedWhisperModel=str(model)))
            config.write_text(settings, encoding="utf-8")
            # Read valid selections from settings like the tray does. Force the damaged
            # file through the worker path to exercise native load failure and retry.
            args = [app, "--once", "--backend", "auto", "--file", audio]
            if fallback:
                args += ["--model", model]
            result = subprocess.run(args, env=env, cwd=scratch, capture_output=True,
                                    encoding="utf-8", errors="replace", timeout=720)
            print(result.stderr, result.stdout, flush=True)
            check_result(result, engine, fallback)
            if config.read_text(encoding="utf-8") != settings:
                raise RuntimeError("Smoke test changed the user's model selection")
            print(f"PASS {'installed' if installed else 'portable'} {engine or fallback}", flush=True)

        recognize(weights / FULL, engine="cohere-transcribe")
        recognize(weights / NANO, engine="cohere-transcribe-nano")
        # Damage a separate fixture, never the verified download. No local Whisper exists yet.
        broken = scratch / NANO
        broken.write_bytes(b"GGUF")
        recognize(broken, fallback=TINY)
        if not installed:
            # A user-installed model takes precedence over the bundled tiny fallback.
            local = cache / "ggml-small.bin"
            local.hardlink_to(assets / "lailaisay-small.bin")
            recognize(broken, fallback=local.name)
            # Even a corrupt local Whisper must not strand the recording.
            local.unlink()
            local.write_bytes(b"invalid")
            recognize(broken, fallback=TINY)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path)
    parser.add_argument("--assets", required=True, type=Path)
    parser.add_argument("--installed", action="store_true")
    args = parser.parse_args()
    exercise(args.app.resolve(strict=True), args.assets.resolve(strict=True), args.installed)
