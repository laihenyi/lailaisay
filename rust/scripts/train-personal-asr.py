#!/usr/bin/env python3
"""Offline local personal ASR LoRA fine-tuning & dual-bench gating pipeline.

Design invariants:
- 100% local & completely isolated from packaged `.app` / `.pkg` bundles.
- Pure Python stdlib for validation and `--dry-run` (CI-safe with zero ML deps).
- Deduplicates personal clips by WAV SHA-256 and splits deterministically 85/15.
- Requires a REAL audio-backed `--general-manifest` (`>= 1` existing 16 kHz mono WAV);
  refuses text-only manifests such as `fixtures/bench_zh_tw.jsonl`.
- Never installs a candidate model unless BOTH `lailaisay-cli bench` gates pass:
  1. Personal val CER improvement >= 0.5% (`--max-cer-regression -0.005`)
  2. General audio CER forgetting <= 0.3% (`--max-cer-regression 0.003`)
- Installs atomically (`*.tmp` -> `os.replace`) into `models_dir()`.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import wave
from typing import Any

REQUIRED_SAMPLE_RATE = 16_000
REQUIRED_CHANNELS = 1
REQUIRED_SAMPLE_WIDTH = 2  # 16-bit PCM
MIN_RECOMMENDED_CLIPS = 30
IDEAL_CLIPS = 100
PERSONAL_MAX_CER_REGRESSION = -0.005
GENERAL_MAX_CER_REGRESSION = 0.003


def default_models_dir() -> Path:
    if sys.platform == "darwin":
        return (
            Path.home()
            / "Library"
            / "Application Support"
            / "com.yikai.lailaisay"
            / "models"
        )
    if sys.platform.startswith("win"):
        base = Path(os.environ.get("LOCALAPPDATA", str(Path.home())))
        return base / "lailaisay" / "models"
    return Path.home() / ".local" / "share" / "lailaisay" / "models"


def default_corpus_dir() -> Path:
    override = os.environ.get("TOK_CORPUS_DIR", "").strip()
    if override:
        return Path(override)
    return default_models_dir().parent / "personal_corpus"


def resolve_audio_path(entry: dict[str, Any], manifest_dir: Path) -> Path | None:
    raw = entry.get("audioPath") or entry.get("audio_path") or entry.get("audio")
    if not raw or not isinstance(raw, str):
        return None
    p = Path(raw)
    return p if p.is_absolute() else (manifest_dir / p)


def validate_wav_16k_mono(path: Path) -> tuple[bool, str, float]:
    if not path.is_file():
        return False, f"missing wav: {path}", 0.0
    try:
        with wave.open(str(path), "rb") as wf:
            sr = wf.getframerate()
            ch = wf.getnchannels()
            sw = wf.getsampwidth()
            frames = wf.getnframes()
    except Exception as exc:  # noqa: BLE001
        return False, f"invalid wav ({exc}): {path}", 0.0

    if sr != REQUIRED_SAMPLE_RATE or ch != REQUIRED_CHANNELS or sw != REQUIRED_SAMPLE_WIDTH:
        return (
            False,
            f"expected 16kHz mono 16-bit PCM, got {sr}Hz/{ch}ch/{sw * 8}-bit: {path}",
            0.0,
        )
    secs = frames / float(sr)
    if secs < 0.25 or secs > 30.0:
        return False, f"clip duration out of [0.25s, 30.0s] ({secs:.2f}s): {path}", secs
    return True, "ok", secs


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def load_jsonl_entries(manifest_path: Path) -> list[dict[str, Any]]:
    if not manifest_path.is_file():
        raise FileNotFoundError(f"manifest not found: {manifest_path}")
    entries: list[dict[str, Any]] = []
    for lineno, line in enumerate(manifest_path.read_text(encoding="utf-8").splitlines(), 1):
        stripped = line.strip()
        if not stripped:
            continue
        try:
            obj = json.loads(stripped)
        except json.JSONDecodeError as exc:
            raise ValueError(f"{manifest_path}:{lineno}: invalid JSON: {exc}") from exc
        if not isinstance(obj, dict):
            raise ValueError(f"{manifest_path}:{lineno}: expected JSON object")
        entries.append(obj)
    return entries


def load_and_split_corpus(corpus_dir: Path) -> dict[str, Any]:
    manifest = corpus_dir / "manifest.jsonl"
    raw_entries = load_jsonl_entries(manifest)

    seen_hashes: set[str] = set()
    valid: list[tuple[str, dict[str, Any], float]] = []
    skipped: list[str] = []

    for obj in raw_entries:
        target = (obj.get("expectedFinal") or obj.get("expectedLocal") or obj.get("reference") or "").strip()
        if not target:
            skipped.append(f"{obj.get('id', '?')}: empty target text")
            continue
        wav = resolve_audio_path(obj, corpus_dir)
        if wav is None:
            skipped.append(f"{obj.get('id', '?')}: missing audioPath")
            continue
        ok, reason, secs = validate_wav_16k_mono(wav)
        if not ok:
            skipped.append(f"{obj.get('id', '?')}: {reason}")
            continue
        digest = sha256_file(wav)
        if digest in seen_hashes:
            skipped.append(f"{obj.get('id', '?')}: duplicate wav sha256={digest[:10]}")
            continue
        seen_hashes.add(digest)
        norm_obj = dict(obj)
        norm_obj["audioPath"] = str(wav.resolve())
        norm_obj["expectedLocal"] = obj.get("expectedLocal") or target
        norm_obj["expectedFinal"] = target
        valid.append((digest, norm_obj, secs))

    # Deterministic 85/15 split ordered by audio content hash.
    valid.sort(key=lambda item: item[0])
    total = len(valid)
    val_count = max(1, round(total * 0.15)) if total >= 2 else 0
    val_items = valid[:val_count]
    train_items = valid[val_count:]

    return {
        "manifest": str(manifest),
        "total_raw": len(raw_entries),
        "valid_unique": total,
        "train": [x[1] for x in train_items],
        "val": [x[1] for x in val_items],
        "total_secs": round(sum(x[2] for x in valid), 2),
        "skipped": skipped,
    }


def validate_general_audio_manifest(manifest_path: Path) -> int:
    entries = load_jsonl_entries(manifest_path)
    manifest_dir = manifest_path.parent
    valid_audio = 0
    for obj in entries:
        wav = resolve_audio_path(obj, manifest_dir)
        if wav is None:
            continue
        ok, _, _ = validate_wav_16k_mono(wav)
        if ok:
            valid_audio += 1
    if valid_audio < 1:
        raise ValueError(
            f"--general-manifest ({manifest_path}) must contain at least 1 real existing "
            "16kHz mono WAV clip (text-only fixtures like bench_zh_tw.jsonl cannot measure "
            "acoustic catastrophic forgetting)."
        )
    return valid_audio


def write_jsonl(path: Path, rows: list[dict[str, Any]]) -> None:
    with path.open("w", encoding="utf-8") as f:
        for row in rows:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")


def run_bench_gate(
    cli_bin: Path,
    manifest: Path,
    backend: str,
    model_path: Path,
    baseline_json: Path,
    max_cer_regression: float,
    output_json: Path,
) -> None:
    cmd = [
        str(cli_bin),
        "bench",
        "--manifest",
        str(manifest),
        "--backend",
        backend,
        "--model",
        str(model_path),
        "--baseline",
        str(baseline_json),
        "--max-cer-regression",
        f"{max_cer_regression:.4f}",
        "--output",
        str(output_json),
    ]
    print(f"[bench-gate] running: {' '.join(cmd)}")
    proc = subprocess.run(cmd, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"bench gate failed (exit={proc.returncode}) for {manifest} "
            f"(max_cer_regression={max_cer_regression})"
        )


def atomic_install_model(
    candidate_bin: Path,
    models_dir: Path,
    base_name: str,
    metadata: dict[str, Any],
    activate: bool,
    settings_json: Path | None,
) -> Path:
    models_dir.mkdir(parents=True, exist_ok=True)
    stamp = dt.datetime.now().strftime("%Y%m%d")
    safe_base = "".join(c if (c.isalnum() or c in "-_") else "-" for c in base_name)
    dest_bin = models_dir / f"ggml-personal-{safe_base}-{stamp}.bin"
    dest_meta = dest_bin.with_suffix(".json")

    tmp_bin = dest_bin.with_suffix(".bin.tmp")
    tmp_meta = dest_meta.with_suffix(".json.tmp")
    shutil.copy2(candidate_bin, tmp_bin)
    tmp_meta.write_text(json.dumps(metadata, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    os.replace(tmp_bin, dest_bin)
    os.replace(tmp_meta, dest_meta)
    print(f"[install] atomically installed {dest_bin}")

    if activate and settings_json is not None and settings_json.is_file():
        data = json.loads(settings_json.read_text(encoding="utf-8"))
        data["selectedWhisperModel"] = str(dest_bin)
        tmp_cfg = settings_json.with_suffix(".json.tmp")
        tmp_cfg.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        os.replace(tmp_cfg, settings_json)
        print(f"[install] updated selectedWhisperModel in {settings_json}")
    return dest_bin


def train_lora_and_export(
    train_manifest: Path,
    base_model: str,
    work_dir: Path,
    epochs: int,
    lora_rank: int,
    lora_alpha: int,
    lr: float,
) -> Path:
    """Lazy-import MLX (Apple Silicon default) or PyTorch+PEFT for local LoRA fine-tuning."""
    is_apple_silicon = sys.platform == "darwin" and platform.machine() == "arm64"
    if is_apple_silicon:
        try:
            import mlx.core as mx  # type: ignore  # noqa: F401
            import mlx_whisper  # type: ignore  # noqa: F401
            engine = "mlx-whisper"
        except ImportError:
            engine = "peft"
    else:
        engine = "peft"

    if engine == "peft":
        try:
            import peft  # type: ignore  # noqa: F401
            import torch  # type: ignore  # noqa: F401
            import transformers  # type: ignore  # noqa: F401
        except ImportError as exc:
            raise RuntimeError(
                "Local training requires `mlx-whisper` (Apple Silicon) or `torch + transformers + peft`. "
                f"Install in an isolated venv and re-run (missing: {exc})."
            ) from exc

    raise RuntimeError(
        f"Training backend `{engine}` detected for base={base_model} "
        f"(train={train_manifest}, r={lora_rank}, alpha={lora_alpha}, lr={lr}, epochs={epochs}, "
        f"work_dir={work_dir}). Supply a converted candidate ggml via `--candidate-model` to run "
        "the mandatory dual-bench gate + atomic install directly, or extend this hook with your local "
        "whisper.cpp converter path."
    )


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Local personal ASR LoRA pipeline with mandatory dual lailaisay-cli bench gates."
    )
    p.add_argument(
        "--corpus",
        type=Path,
        default=default_corpus_dir(),
        help="Personal corpus directory containing manifest.jsonl and clips/*.wav",
    )
    p.add_argument(
        "--general-manifest",
        type=Path,
        required=True,
        help="REAL audio-backed general zh-TW manifest JSONL (catastrophic-forgetting gate).",
    )
    p.add_argument(
        "--base-model",
        default="breeze-asr-25",
        help="Base ASR model identifier (e.g. breeze-asr-25 or large-v3-turbo).",
    )
    p.add_argument(
        "--base-model-path",
        type=Path,
        default=None,
        help="Local ggml/gguf path of the baseline model for dual bench comparison.",
    )
    p.add_argument(
        "--candidate-model",
        type=Path,
        default=None,
        help="Optional already-merged candidate ggml .bin to gate and atomically install.",
    )
    p.add_argument("--backend", default="whisper", choices=["whisper", "qwen", "breeze"])
    p.add_argument("--cli-bin", type=Path, default=Path("target/release/lailaisay-cli"))
    p.add_argument("--models-dir", type=Path, default=default_models_dir())
    p.add_argument("--epochs", type=int, default=3)
    p.add_argument("--lora-rank", type=int, default=8)
    p.add_argument("--lora-alpha", type=int, default=16)
    p.add_argument("--lr", type=float, default=1e-4)
    p.add_argument("--activate", action="store_true", help="Write installed path to hex_settings.json")
    p.add_argument("--settings-json", type=Path, default=None)
    p.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate corpus, WAV headers, SHA-256 dedup, 85/15 split, and general audio manifest only.",
    )
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)

    try:
        general_count = validate_general_audio_manifest(args.general_manifest)
    except Exception as exc:  # noqa: BLE001
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2

    try:
        corpus = load_and_split_corpus(args.corpus)
    except Exception as exc:  # noqa: BLE001
        print(f"ERROR: failed to load personal corpus: {exc}", file=sys.stderr)
        return 2

    summary = {
        "corpus": corpus["manifest"],
        "valid_unique_clips": corpus["valid_unique"],
        "train_clips": len(corpus["train"]),
        "val_clips": len(corpus["val"]),
        "total_audio_secs": corpus["total_secs"],
        "skipped_count": len(corpus["skipped"]),
        "general_audio_clips": general_count,
        "gates": {
            "personal_val_max_cer_regression": PERSONAL_MAX_CER_REGRESSION,
            "general_audio_max_cer_regression": GENERAL_MAX_CER_REGRESSION,
        },
        "models_dir": str(args.models_dir),
    }
    print(json.dumps(summary, ensure_ascii=False, indent=2))

    if corpus["valid_unique"] < MIN_RECOMMENDED_CLIPS:
        print(
            f"WARNING: only {corpus['valid_unique']} unique clips (< {MIN_RECOMMENDED_CLIPS} minimum, "
            f"{IDEAL_CLIPS}+ recommended for stable LoRA adaptation).",
            file=sys.stderr,
        )

    if corpus["valid_unique"] < 2:
        print("ERROR: need at least 2 valid unique WAV clips to form train/val split.", file=sys.stderr)
        return 2

    if args.dry_run:
        print("[dry-run] corpus & general audio manifest validated cleanly.")
        return 0

    if args.base_model_path is None or not args.base_model_path.is_file():
        print("ERROR: --base-model-path is required for dual bench gating.", file=sys.stderr)
        return 2
    if not args.cli_bin.is_file():
        print(f"ERROR: lailaisay-cli binary not found at {args.cli_bin}", file=sys.stderr)
        return 2

    with tempfile.TemporaryDirectory(prefix="lailaisay-lora-") as tmp:
        work_dir = Path(tmp)
        train_jsonl = work_dir / "train.jsonl"
        val_jsonl = work_dir / "val.jsonl"
        write_jsonl(train_jsonl, corpus["train"])
        write_jsonl(val_jsonl, corpus["val"])

        candidate_bin = args.candidate_model
        if candidate_bin is None:
            candidate_bin = train_lora_and_export(
                train_jsonl,
                args.base_model,
                work_dir,
                args.epochs,
                args.lora_rank,
                args.lora_alpha,
                args.lr,
            )

        base_val_json = work_dir / "base_val.json"
        base_gen_json = work_dir / "base_gen.json"
        cand_val_json = work_dir / "cand_val.json"
        cand_gen_json = work_dir / "cand_gen.json"

        # Baseline measurements
        for manifest, out_json in ((val_jsonl, base_val_json), (args.general_manifest, base_gen_json)):
            cmd = [
                str(args.cli_bin),
                "bench",
                "--manifest",
                str(manifest),
                "--backend",
                args.backend,
                "--model",
                str(args.base_model_path),
                "--output",
                str(out_json),
            ]
            if subprocess.run(cmd, check=False).returncode != 0:
                print(f"ERROR: baseline bench failed for {manifest}", file=sys.stderr)
                return 1

        # Mandatory dual bench gates
        try:
            run_bench_gate(
                args.cli_bin,
                val_jsonl,
                args.backend,
                candidate_bin,
                base_val_json,
                PERSONAL_MAX_CER_REGRESSION,
                cand_val_json,
            )
            run_bench_gate(
                args.cli_bin,
                args.general_manifest,
                args.backend,
                candidate_bin,
                base_gen_json,
                GENERAL_MAX_CER_REGRESSION,
                cand_gen_json,
            )
        except RuntimeError as exc:
            print(f"GATE REJECTED (model NOT installed): {exc}", file=sys.stderr)
            return 3

        metadata = {
            "baseModel": args.base_model,
            "createdAt": dt.datetime.now(dt.timezone.utc).isoformat(),
            "trainClips": len(corpus["train"]),
            "valClips": len(corpus["val"]),
            "generalClips": general_count,
            "lora": {"rank": args.lora_rank, "alpha": args.lora_alpha, "lr": args.lr, "epochs": args.epochs},
            "personalValGate": PERSONAL_MAX_CER_REGRESSION,
            "generalGate": GENERAL_MAX_CER_REGRESSION,
        }
        atomic_install_model(
            candidate_bin,
            args.models_dir,
            args.base_model,
            metadata,
            args.activate,
            args.settings_json,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
