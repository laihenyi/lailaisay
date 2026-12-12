# lailaisay Rust workspace

lailaisay is a Rust desktop dictation application for macOS and Windows. Application logic, UI, audio coordination, hotkeys, paste and settings are maintained in this workspace. There is no separate application implementation or model picker from the predecessor.

Speech recognition uses transcribe.cpp for Cohere and whisper.cpp for Whisper. macOS uses Metal. Windows runs each engine in separate Vulkan and CPU processes to keep the native ggml libraries isolated.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `lailaisay-app` | egui settings, tray, recording and pipeline coordination |
| `lailaisay-core` | Settings, text processing, punctuation, dictionary and hotkey state |
| `lailaisay-stt` | Audio, Whisper adapters and isolated Windows workers |
| `lailaisay-enhance` | Optional Ollama, Groq and Gemini text polish |
| `lailaisay-input` | Native global keyboard hooks and permission status |
| `lailaisay-paste` | Paste to the previously active application |
| `lailaisay-cli` | Command-line processing and transcription |

## Validation

```sh
cargo test --workspace --features lailaisay-stt/process-whisper
cargo run -p lailaisay-cli -- process --text '去台南。'
cargo run -p lailaisay-app -- --once
```

The no-argument `--once` path uses the fixture backend without microphone, paste, or permission prompts. A real model can be tested with:

```sh
cargo run -p lailaisay-app --release --features whisper -- --once \
  --backend whisper --model /path/ggml-small.bin --file /path/speech.wav
```

## Desktop builds

- [macOS build and smoke checks](MAC_SMOKE.md)
- [macOS Developer ID + notarization](MAC_SMOKE.md#outside-app-store-developer-id--notarization)
- [Mac App Store (sandbox) variant, certificates and upload](APP_STORE.md) — `--features appstore`, `./scripts/package-macos-app.sh --app-store`, `fastlane mac …`
- [Windows build, installer and diagnostics](WINDOWS.md)
- [Release checklist](../RELEASE_CHECKLIST.md)

The model menu lists usable local ggml/gguf files from the application cache, `TOK_WHISPER_MODEL`, and MacWhisper. The catalog downloads multilingual tiny, base, small, medium, large-v3 and large-v3-turbo. 

**Cohere Transcribe 2.0 (macOS with `qwen`, Windows with `scripts/build-windows.ps1`).** The first-run wizard recommends full Q8 (準確模式, about 2.4 GB). The optional [Nano Q8 model](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf) (極速模式, about 528 MB) can reduce latency at a possible cost in accuracy. The downloader verifies each pinned file's SHA-256 before installation. Both modes use the existing `selectedWhisperModel` path. To switch, open 設定 → 語音模型, choose a mode and save.

**Windows Whisper fallback.** The host uses `windows-cohere` and launches separate Vulkan and CPU workers for the selected Cohere model. On failure it retries the same recording with a local Whisper model, then the bundled multilingual Small Q5_1 model. The saved preference survives fallback. A successful silence result stays empty. See [WINDOWS.md](WINDOWS.md) for build and diagnostic details.

**Qwen3-ASR & Breeze-ASR-25 (macOS, `--features qwen`).** The catalog downloads Qwen3-ASR 1.7B/0.6B GGUF files (`Qwen3-ASR-*.gguf`, from `handy-computer/Qwen3-ASR-*-gguf`) and optional Taiwan-Mandarin Breeze-ASR-25 GGUF (`Breeze-ASR-25-*.gguf`, MediaTek Research, Apache 2.0). They run through [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) (ggml, Metal), selected by file name in `lailaisay_stt::open_auto`; dynamic contextual vocabulary goes in as the prompt (capped and gated on detected speech to avoid silence prompt-echo). transcribe.cpp is linked as shared libraries because a static copy collides with whisper.cpp's ggml symbols: `package-macos-app.sh` copies and signs them in `Contents/Frameworks` (both Developer ID and Mac App Store `--app-store` variants), and `cargo run` finds them through an rpath to the build directory. If a GGUF model fails to load, the app falls back to a Whisper model and says why in settings. Try it without the app: `cargo run -p lailaisay-cli --features qwen,whisper -- transcribe --model Qwen3-ASR-1.7B-Q4_K_M.gguf --file x.wav`.

**Continuous learning, Voice Dojo, and offline eval/LoRA.** Weighted multi-signal correction history (`correction_history.json`) learns from explicit Quick-Fix edits (`修正上一句並學習…` tray menu or Dictionary tab), local 12-second post-paste AX observation (non-App-Store macOS), and optional AI-polish reference diffs (capped below auto-apply until corroborated), with one-click suppression (`封鎖`). Run offline CER/WER benchmarks with `cargo run -p lailaisay-cli -- bench --dataset crates/lailaisay-core/testdata/bench_zh_tw.jsonl`. The collapsible Voice Dojo in the Dictionary tab lets users practice hard phrases locally; optional local corpus samples (`savePersonalCorpus`, off by default) can be used with the offline dual-bench-gated LoRA script `scripts/train-personal-asr.py`.

Optional AI polish is separate from speech recognition; Ollama is not needed for local Whisper.

## Existing user data

First launch shows a setup wizard (choose a speech model → grant system permissions → dictate one sentence to try it). Until it is finished it reappears on every launch, and the tray shows a reminder; existing installs with a working model and permissions never see it. Manual checks: [MAC_SMOKE.md](MAC_SMOKE.md).

The product name and binaries are now lailaisay. The macOS bundle identifier is now `com.yikai.lailaisay`; grant macOS permissions again after upgrading. Existing settings are retained, and an empty model cache imports weights from the legacy `xyz.2qs.Tok` cache:

- The macOS release uses `com.yikai.lailaisay`. Ad-hoc builds use `com.yikai.lailaisay.preview` with separate permissions. Both use `~/Library/Application Support/com.yikai.lailaisay/models`.
- macOS settings and dictionaries: `~/Documents/hex_settings.json`, `hex_custom_words.json`, `hex_phonetic_glossary.json`; correction history uses `correction_history.json` in the same directory.
- Windows data: `%APPDATA%\Tok`, including `settings.json` and `models`.
- Linux data/config paths retain the existing `tok` directory.
- Existing `TOK_*` environment overrides and camelCase JSON fields remain supported. Examples: `TOK_CONFIG`, `TOK_MODELS_DIR`, `TOK_WHISPER_MODEL`, `TOK_CUSTOM_WORDS`, `TOK_GROQ_API_KEY`, `TOK_GEMINI_API_KEY`.
- The Windows installer retains its stable AppId and running-app mutex to upgrade the earlier Rust release. A fresh installation uses `%LOCALAPPDATA%\Programs\lailaisay`; upgrades reuse the registered installation directory.

These are persisted data/API compatibility contracts, not dependencies on an older language runtime. Third-party attribution remains in [LICENSE](../LICENSE), [NOTICE](../NOTICE) and the bundled font license.
