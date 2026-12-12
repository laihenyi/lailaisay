"""Exercise the packaged Windows host, its actual workers and the offline fallback."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

FULL = "cohere-transcribe-2.0-Q8_0.gguf"
NANO = "cohere-transcribe-2.0-nano-Q8_0.gguf"
BUNDLED = "ggml-small-q5_1.bin"


def check_result(result, engine, fallback, language="en", *, baseline=False):
    log = result.stderr
    if result.returncode:
        raise RuntimeError(f"Speech missing or app exited with {result.returncode}")
    if language == "zh-TW":
        text = "".join(result.stdout.split()).replace("9", "九").replace("5", "五")
        if not all(part in text for part in ("開放時間", "早上九點", "下午五點")):
            raise RuntimeError("Expected Traditional Chinese text and both times")
    elif "country" not in result.stdout.lower():
        raise RuntimeError("Expected English speech")
    if fallback:
        attempts = ["trying Cohere GPU Vulkan", "trying Cohere CPU 相容模式", "trying Whisper"]
        positions = [log.find(item) for item in attempts]
        if min(positions) < 0 or positions != sorted(positions):
            raise RuntimeError("Expected Cohere GPU, Cohere CPU, then Whisper")
        if not any("已回退至 Whisper" in line and fallback in line for line in log.splitlines()):
            raise RuntimeError(f"Wrong fallback, expected {fallback}")
    elif engine == "whisper":
        if "Whisper inference completed" not in log or "trying Cohere" in log or BUNDLED not in log:
            raise RuntimeError("Expected the explicitly selected bundled Whisper model")
    elif f"[lailaisay-stt] {engine} inference " not in log or "trying Whisper" in log:
        raise RuntimeError(f"Expected real {engine} inference without Whisper")
    elif baseline:
        if "trying Cohere CPU 相容模式" not in log:
            raise RuntimeError("Expected the compatible Cohere CPU worker")
    elif "trying Cohere CPU AVX2" in log and "trying Cohere CPU 相容模式" in log:
        raise RuntimeError("Cohere AVX2 failed on a supported runner")


def exercise(app, assets, installed):
    weights = assets / "Cohere 語音測試"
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

        def recognize(model, engine=None, fallback=None, language="en", *, executable=app):
            chinese = language == "zh-TW"
            audio = assets / ("lailaisay-zh.wav" if chinese else "lailaisay-jfk.wav")
            settings = json.dumps(dict(outputLanguage=language, preferTraditionalChinese=chinese,
                                       selectedWhisperModel=str(model)))
            config.write_text(settings, encoding="utf-8")
            # Read valid selections from settings like the tray does. Force the damaged
            # file through the worker path to exercise native load failure and retry.
            args = [executable, "--once", "--backend", "auto", "--file", audio]
            if fallback:
                args += ["--model", model]
            result = subprocess.run(args, env=env, cwd=scratch, capture_output=True,
                                    encoding="utf-8", errors="replace", timeout=720)
            print(result.stderr, result.stdout, flush=True)
            check_result(result, engine, fallback, language, baseline=executable != app)
            if config.read_text(encoding="utf-8") != settings:
                raise RuntimeError("Smoke test changed the user's model selection")
            label = "installed" if installed else ("portable" if executable == app else "portable-cpu")
            print(f"PASS {label} {engine or fallback} {language}", flush=True)

        # Damage a separate fixture, never the verified download. No local Whisper exists yet.
        broken = scratch / NANO
        broken.write_bytes(b"GGUF")
        recognize(app.parent / BUNDLED, engine="whisper", language="zh-TW")
        for language in ("en", "zh-TW"):
            recognize(weights / FULL, engine="cohere-transcribe", language=language)
            recognize(weights / NANO, engine="cohere-transcribe-nano", language=language)
            recognize(broken, fallback=BUNDLED, language=language)
        if not installed:
            # Prove the portable worker can still run on its own, with the same
            # recording, model and runner as the accelerated path. Keep the ZIP intact.
            cpu = scratch / "cpu"
            cpu.mkdir()
            for binary in (app, app.parent / "lailaisay-cohere-cpu.exe", *app.parent.glob("*.dll")):
                (cpu / binary.name).hardlink_to(binary)
            recognize(weights / NANO, engine="cohere-transcribe-nano", language="zh-TW",
                      executable=cpu / app.name)
            # A user-installed model takes precedence over the bundled fallback.
            local = cache / "ggml-small.bin"
            local.hardlink_to(assets / "lailaisay-small.bin")
            recognize(broken, fallback=local.name)
            # Even a corrupt local Whisper must not strand the recording.
            local.unlink()
            local.write_bytes(b"invalid")
            recognize(broken, fallback=BUNDLED)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path)
    parser.add_argument("--assets", required=True, type=Path)
    parser.add_argument("--installed", action="store_true")
    args = parser.parse_args()
    exercise(args.app.resolve(strict=True), args.assets.resolve(strict=True), args.installed)
