# 語音辨識持續進化與多訊號自我學習（Phase 1 → Phase 7）依序開發與測試計畫

> **執行原則：** 嚴格遵守「依序開發、依序測試」。**Phase N 必須完全通過當階段所有單元測試、工作區回歸、App Store 沙盒建置與 `bench` 閘門並建立獨立 commit 後，才可開始 Phase N+1。** 所有 `cargo` 命令皆於 `rust/` 目錄下執行，並預設開啟 `RUSTFLAGS="-D warnings"`。

**Goal:** 分 7 個嚴格遞進階段，從評測地基、零損耗音訊與信心度抽取、台灣華語在地模型（`Breeze-ASR-25`）、音素模糊匹配與動態 Top-K 詞庫、含 AI 潤稿參考的多訊號學習閉環、低信心 Beam Rescoring，一路推進至本機個人化 LoRA 微調，讓 `lailaisay` 的辨識準確率隨使用持續提升且零回歸。

**Spec:** `docs/superpowers/specs/2026-12-06-stt-continuous-learning-design.md`

---

## Global Constraints & Universal Baseline Gate

1. **相容性契約（不可破壞）**：
   - `hex_settings.json`（camelCase）、`hex_custom_words.json`、`hex_phonetic_glossary.json`、`correction_history.json` 與 `worker_protocol.rs` 所有新增欄位皆必須帶 `#[serde(default)]`（搭配 `skip_serializing_if`）並在 `LailaisaySettings::default()` 設妥預設值。
   - 保留既有 `TOK_*` 環境變數、`com.yikai.lailaisay`、`Local\Tok.Desktop.Running` 與 `xyz.2qs.Tok` 遷移行為。
2. **CI 與平台紅線**：
   - 全 repo 零 `.swift`/`.xcodeproj`/`.xcworkspace`，絕不追蹤 `.p8` 或 `phone_number.txt`。
   - `lailaisay-core` 維持純 Rust，不依賴 `whisper-rs` / `transcribe-cpp` / `cpal` / `egui`，Linux 預設 feature 必須隨時可編譯與測試。
   - `macOS` CI 開啟 `RUSTFLAGS="-D warnings"`：所有 `#[cfg(feature = "appstore")]`、`#[cfg(feature = "mic")]`、`#[cfg(feature = "qwen")]` 分支皆不得留下 unused import、unused variable 或 `dead_code`。
   - Mac App Store 版（`--features appstore`）：零第三方 AI 潤稿呼叫路徑、零 AX／Automation 符號、`apply_distribution_defaults` 強制關閉 `ai_enhancement_mode` 與 `observe_post_paste_corrections`，且 `notes.txt <= 4000` 字元。
3. **每個 Phase 結束必跑的共通基準閘門（Universal Baseline Gate）**：

```sh
cd rust
RUSTFLAGS="-D warnings" cargo test --workspace --features lailaisay-stt/process-whisper
RUSTFLAGS="-D warnings" cargo test -p lailaisay-paste --lib --features appstore
RUSTFLAGS="-D warnings" cargo check -p lailaisay-app --features appstore
RUSTFLAGS="-D warnings" cargo run -p lailaisay-app -- --once   # 輸出必須包含「去台南。」
```

---

## Sequential Dependency DAG

```text
Phase 1 (Eval + CLI bench + personal_corpus_dir + settings 基礎欄位)
  └─> Phase 2 (Zero-Loss 錄音 + Sinc FIR + 純 Rust VAD + 統一 UncertainSpan/mean_prob + worker_protocol)
        └─> Phase 3 (Breeze-ASR-25 GGUF 路由與目錄 + Qwen/Breeze 雙模式參數隔離)
              └─> Phase 4 (統一台灣華語音素/破音字 + 三區段信心度 PhoneticMatcher + 動態 Top-K RAG)
                    └─> Phase 5 (diff_align + 多訊號 CorrectionStore 含 AI 潤稿參考 + 雙向潤稿提示 + dictionary_ui 快修 + 非沙盒 AX 貼後觀察)
                          └─> Phase 6 (Whisper/Worker 低信心 Beam Rescoring + RTF 防護)
                                └─> Phase 7 (dojo.rs 訓練句 + 離線 train-personal-asr.py 雙 Bench 閘門 + 熱重載)
```

---

## Phase 1：離線評測基準 `bench` 與個人語料庫地基

**Entry Criteria:** `main` 工作樹乾淨且共通基準閘門通過。
**Exit Criteria:** 可對固定繁中測試集與真實音檔計算 CJK CER／Mixed WER／混淆矩陣／RTF，並具備自動化回歸阻擋（exit code 2）與零音檔防呆（exit code 1）。

**Files:**
- Create `rust/crates/lailaisay-core/src/eval.rs`
- Modify `rust/crates/lailaisay-core/src/lib.rs` — re-export `eval` 公開型別與函式
- Modify `rust/crates/lailaisay-core/src/paths.rs` — 新增 `personal_corpus_dir()`、`personal_corpus_manifest_path()`、`personal_corpus_clips_dir()`（支援 `TOK_CORPUS_DIR` 覆寫）
- Modify `rust/crates/lailaisay-core/src/settings.rs` — 新增 `#[serde(default)] pub save_personal_corpus: bool`（預設 `false`）、`#[serde(default = "default_corpus_max_clips")] pub personal_corpus_max_clips: u32`（預設 `500`）
- Modify `rust/crates/lailaisay-cli/src/main.rs` — 新增 `Command::Bench` 子命令
- Create `rust/fixtures/bench_zh_tw.jsonl` — 約 30 筆繁中與中英夾雜測試案例（涵蓋 `homophone`、`heteronym`、`numbers`、`idiom`、`filler`、`self_correction`、`hallucination`、`code_switch`、`pause_punct`）

**Key Interfaces:**
- `EvalNormalizeOptions`、`EvalToken::{Cjk(char), Word(String), Punct(char)}`
- `BenchSegment { text, start, end, mean_prob: Option<f32> (alias = "avgProb"), min_prob: Option<f32> }`
- `BenchCase { id, audio_path?, raw_stt?, segments, app_bundle?, cursor_context?, expected_local, expected_final?, tags }`（支援 JSONL 與 JSON array，雙 camelCase / snake_case alias）
- `SampleEval { cer, punct_cer, mixed_wer, en_wer, exact_match, normalized_exact, char_edits, token_edits, ... }`、`EvalReport { micro_cer, macro_cer, micro_punct_cer, micro_mixed_wer, hallucination_leak_rate, top_confusions, by_tag, latency, samples }`
- `load_bench_manifest`、`parse_bench_manifest`、`tokenize_mixed`、`evaluate_sample`、`aggregate_report`、`check_regression(current, baseline, max_cer_regression)`
- `Command::Bench`: `--manifest`、`--backend`、`--model`、`--enhance`、`--text-only`、`--dictionary`、`--glossary`、`--output`、`--baseline`、`--max-cer-regression`（`allow_hyphen_values = true`，支援負值要求顯著進步）、`--tag`。**防呆規則**：若帶 `--model` 且未加 `--text-only`，但 manifest 含 `audio_path` 的案例數為 0，必須回傳 exit code `1`（避免靜默改跑 text-only 假過關）。

**TDD Steps:**
- [ ] **Step 1.1（先寫失敗測試）**：在 `eval.rs`、`paths.rs`、`settings.rs` 寫入單元測試：CJK+EN 混合斷詞、CER/WER/空字串邊界、混淆矩陣排序、簽號回歸閾值（正值容忍／負值要求改善）、舊版 `{}` 設定反序列化、`TOK_CORPUS_DIR` 覆寫。
- [ ] **Step 1.2（實作核心與 CLI）**：實作 `eval.rs`、`paths.rs`、`settings.rs`、`lailaisay-cli bench` 與 `rust/fixtures/bench_zh_tw.jsonl`。
- [ ] **Step 1.3（Phase 1 測試閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-core --lib eval paths::tests settings::tests
  RUSTFLAGS="-D warnings" cargo run -p lailaisay-cli -- bench --manifest fixtures/bench_zh_tw.jsonl --text-only --output /tmp/lailaisay-p1-base.json
  RUSTFLAGS="-D warnings" cargo run -p lailaisay-cli -- bench --manifest fixtures/bench_zh_tw.jsonl --text-only --baseline /tmp/lailaisay-p1-base.json --max-cer-regression 0.0
  # 負向防呆測試：--model 搭配純文字 manifest 不加 --text-only 必須回傳非 0
  ! cargo run -p lailaisay-cli -- bench --manifest fixtures/bench_zh_tw.jsonl --model /nonexistent.bin
  ```
- [ ] **Step 1.4（共通基準閘門與 Commit）**：跑完 Universal Baseline Gate，確認綠燈後建立 Phase 1 commit。

---

## Phase 2：零損耗錄音、抗混疊降採樣、純 Rust VAD 與統一信心度契約

**Entry Criteria:** Phase 1 通過且已保留 `/tmp/lailaisay-p1-base.json` 基線。
**Exit Criteria:** 消除熱鍵起音 200ms 截斷與放鍵尾音裁切；48kHz→16kHz 具備 >60dB 高頻抗混疊；純 Rust VAD 全平台可用並精準還原停頓時間戳；Whisper 與 Qwen/Windows Worker 皆回傳統一信心度結構。

**Files:**
- Modify `rust/crates/lailaisay-core/src/punctuation.rs` & `lib.rs` — 新增 `UNCERTAIN_PROB_THRESHOLD = 0.68`、`UncertainSpan`、`TranscriptionSegment::{mean_prob, min_prob, uncertain_spans}` 與 `with_confidence()`；`sanitize_transcription_segments` 保留信心度並裁切／過濾越界區段
- Modify `rust/crates/lailaisay-stt/src/audio.rs` — 新增零依賴 32-tap Blackman-Harris Windowed-Sinc `resample_sinc` / `resample_to_16k`（48k/32k→16k 快速路徑 + 44.1k 通用路徑），取代 `resample_linear`
- Create `rust/crates/lailaisay-stt/src/vad.rs` — 純 Rust 自適應能量＋過零率 VAD（20ms frame / 10ms hop / 300ms pad / `<1.0s` 短句旁路 / `remap_timestamp` & `remap_segments`）
- Modify `rust/crates/lailaisay-stt/src/record.rs` — `LiveRecorder::cancel(self)`、預分配 10 秒並設定 5 分鐘上限防雙擊鎖忘關、改呼叫 `audio::resample_to_16k`
- Modify `rust/crates/lailaisay-stt/src/lib.rs` — `Transcript::{min_prob(), uncertain_spans()}`、`TranscribeOptions`、`Transcriber::transcribe_pcm16k_with`（預設轉呼叫 `transcribe_pcm16k`）
- Modify `rust/crates/lailaisay-stt/src/whisper.rs` — 呼叫 `vad::trim_silence_16k` + `remap_segments`；透過 `full_n_tokens` / `full_get_token_prob` / `full_get_token_text_lossy` 合併跨 token 中文 UTF-8 位元組（維持 `set_token_timestamps(false)`），計算每段 `mean_prob`/`min_prob` 與 `UncertainSpan`（`< 0.68`）
- Modify `rust/crates/lailaisay-stt/src/qwen.rs` — 補上 `maybe_save_last_wav`；串接 `RunOptions.vocabulary`（檢查 `Feature::Vocabulary`）；整合 `vad::trim_silence_16k` 與快路徑保留（單子句或停頓 `< 0.50s` 時維持單次 `session.run()` 確保 Qwen 速度優勢；僅在存在 `>= 0.50s` 句間停頓且 `>= 2` 語音群組時分段解碼，超過 8 段先合併最短靜音間距至 `<= 8` 段）以恢復停頓標點；抽取 `result.segments` 與 `result.tokens` 信心度
- Modify `rust/crates/lailaisay-stt/src/worker_protocol.rs`、`process_whisper.rs`、`src/bin/whisper_worker.rs` — 新增 `SegmentConfidence { mean_prob, min_prob, uncertain_spans }` 與 `Reply::Transcript.segment_confidence`（`#[serde(default)]`）；`ProcessTranscriber` 覆寫 `transcribe_pcm16k_with` 並保留舊版無 `segment_confidence` 測試相容
- Modify `rust/crates/lailaisay-app/src/{mic_start.rs,host.rs,desktop.rs}` — `ArmDelayedStart` 立即於 UI 執行緒開麥預收音（`CancelDelayedStart` 呼叫 `cancel()` 丟棄，零常駐橘燈）；新增 `TAIL_HANGOVER_MS = 150`、`Fire::TailStop(u64)`、`tail_gen`/`tail_pending`（`#[cfg(feature = "mic")]` 乾淨隔離防 `-D warnings`）

**TDD Steps:**
- [ ] **Step 2.1（先寫失敗測試）**：
  - `audio.rs`：1kHz 通帶振幅 ±0.5dB；48kHz 下 12kHz/18kHz 訊號降採樣後衰減 >60dB。
  - `vad.rs`：頭尾長靜音裁切、句間 >0.6s 靜音壓縮與 `remap_segments` 精準還原、`0.5s` 短數字句旁路保護。
  - `punctuation.rs`：`sanitize_transcription_segments` 保留 `mean_prob`/`min_prob` 並安全裁切越界 `UncertainSpan`。
  - `process_whisper.rs`：舊版 worker reply（無 `segment_confidence`）與新版 reply 雙向反序列化測試。
  - `mic_start.rs` / `host.rs`：`tail_stop_still_valid` 世代防競態測試與 `CancelDelayedStart` 立即取消測試。
- [ ] **Step 2.2（實作音訊、VAD、信心度與熱鍵預收／延尾）**：依上述檔案清單實作，確認 `LiveRecorder` 維持 `!Send` 且只在 UI 執行緒開啟與釋放。
- [ ] **Step 2.3（Phase 2 測試閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-core --lib punctuation::tests
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-stt --features process-whisper
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-app --lib -- mic_start session shared::tests
  # macOS 本機全 feature 驗證（Metal + Mic + Qwen + Worker + App Store）
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-stt --features mic,whisper,qwen
  RUSTFLAGS="-D warnings" cargo check -p lailaisay-stt --bin lailaisay-whisper-worker --features whisper
  RUSTFLAGS="-D warnings" cargo check -p lailaisay-app --features mic,whisper,appstore,qwen
  ```
- [ ] **Step 2.4（macOS 實機隔離冒煙 + 共通閘門 + Commit）**：使用隔離 `TOK_CONFIG` 驗證快速雙擊取消／重開 CoreAudio 無卡頓，以及 150ms 尾音保留，跑完 Universal Baseline Gate 後 commit。

---

## Phase 3：台灣在地模型 `Breeze-ASR-25` 與跨引擎目錄路由

**Entry Criteria:** Phase 2 通過（`qwen.rs` 已支援 `transcribe-cpp` 區段時間戳與 `WhisperRunOptions`）。
**Exit Criteria:** macOS（含 App Store 與 Developer ID）可直接下載並執行 `Breeze-ASR-25`（Q4/Q8 GGUF，Apache 2.0）；Windows／Linux 與無 `qwen` 建置自動隱藏不顯示；既有 Whisper 與 Qwen3-ASR 路由零回歸。

**Files:**
- Modify `rust/crates/lailaisay-stt/src/lib.rs` — 新增 `transcribe_cpp_supported()`（`qwen_supported()` 轉呼叫維持相容）、`is_breeze_asr_gguf_model()`、`is_transcribe_cpp_model()`、`BackendKind::TranscribeCpp`（`parse` 接受 `breeze`/`breeze-asr`/`transcribe-cpp`；`backend_for_model` 對 `Qwen3-ASR` 維持回傳 `BackendKind::Qwen` 以保既有測試，對 `Breeze-ASR` 回傳 `BackendKind::TranscribeCpp`）
- Modify `rust/crates/lailaisay-stt/src/qwen.rs` — 泛化為 `TranscribeCppTranscriber`（保留 `pub type QwenTranscriber = TranscribeCppTranscriber;`）；對 Breeze/Whisper 家族透過 `RunExtension::Whisper(WhisperRunOptions { initial_prompt, temperature: Some(0.0), temperature_inc: Some(0.0), no_speech_thold: Some(0.4), logprob_thold: Some(-1.5), .. })` 執行，且明確留空 `options.prompt` 與 `options.vocabulary` 以符合 `transcribe-cpp 0.3.1` 互斥限制；對 Qwen 家族維持 `options.prompt` + `options.vocabulary`
- Modify `rust/crates/lailaisay-app/src/{models.rs,shared.rs}` — 在 `CATALOG` 加入 `breeze-asr-25-q4`（`Breeze-ASR-25-Q4_K_M.gguf`, `~1.0 GB`, `min_bytes: 800_000_000`）與 `breeze-asr-25-q8`（`Breeze-ASR-25-Q8_0.gguf`, `~1.7 GB`, `min_bytes: 1_400_000_000`）指向 `https://huggingface.co/handy-computer/Breeze-ASR-25-gguf/resolve/main/{filename}`（支援 `TOK_WHISPER_BREEZE_ASR_25_*_URL` 覆寫）；將 `visible_catalog`、`push_unique`、`whisper_fallback_model`、`shared.rs:184` 改用 `is_transcribe_cpp_model` / `transcribe_cpp_supported`
- Modify `rust/APP_STORE.md` & `rust/fastlane/metadata/review_information/notes.txt` — 補上 `Breeze-ASR-25`（Apache 2.0，選用 Hugging Face 下載）揭露並維持 `notes.txt <= 4000` 字元

**TDD Steps:**
- [ ] **Step 3.1（先寫失敗測試）**：測試 `is_breeze_asr_gguf_model`、`backend_for_model`（Qwen/Breeze/Whisper 三者不互相干擾）、`breeze_catalog_url` 與 env 覆寫、無 `qwen` feature 時 `visible_catalog()` 不含 `Breeze-ASR-25`、以及 `WhisperRunOptions` 互斥參數組合守衛。
- [ ] **Step 3.2（實作路由與目錄）**：完成 `lailaisay-stt` 與 `models.rs`/`shared.rs` 調整；`onboarding.rs:130` 預設推薦維持 `qwen3-asr-1.7b`（尊重 Qwen 實測速度優勢），`Breeze-ASR-25` 定位為選用台灣華語／中英夾雜模型。
- [ ] **Step 3.3（Phase 3 測試閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-stt --lib
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-app --lib -- models onboarding shared::tests
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-app --lib --features mic,whisper,qwen
  RUSTFLAGS="-D warnings" cargo check -p lailaisay-app --features mic,whisper,appstore,qwen
  bash scripts/package-macos-app.sh --layout-only --app-store
  bash scripts/package-macos-app.sh --layout-only
  # 檢查 App Store 審查備註字數 <= 4000
  python3 -c "n=len(open('fastlane/metadata/review_information/notes.txt').read()); assert n<=4000, n; print('notes chars:', n)"
  ```
- [ ] **Step 3.4（Live 冒煙與 Commit）**：macOS 下載 `Breeze-ASR-25-Q4_K_M.gguf` 後以 `lailaisay-cli --features whisper,qwen -- transcribe` 與 `bench` 對照 Whisper / Qwen3-ASR / Breeze-ASR-25 輸出，跑完 Universal Baseline Gate 後 commit。

---

## Phase 4：台灣華語統一音素、三區段信心度匹配與動態 Top-K 情境詞庫

**Entry Criteria:** Phase 2（統一 `UncertainSpan`/`mean_prob`）與 Phase 3 通過。
**Exit Criteria:** 破音字與台灣近音模糊匹配上線且不誤傷高信心原文；使用者 `Replacement` 目標詞正式納入提示詞與音素索引；Whisper Prompt 嚴格控管於 `<= 200` 估算 tokens；Phase 1 測試集 CER 不得退步（`--max-cer-regression 0.0`）。

**Files:**
- Modify `rust/crates/lailaisay-core/src/phonetic.rs` — 新增 `ZH_TW_HETERONYMS`（~50 個台灣常用異讀破音字、`MAX_TERM_KEY_VARIANTS = 16`）、`zh_tw_pinyin_readings`、`coarse_fuzzy_syllable`、`syllable_phonetic_distance`、`PhoneticUnit::{Han, Ascii}`、`PhoneticMatcher::build(&glossary, &dictionary)` 與 `correct_with_context(&text, segments, app_bundle)`（三區段門檻：`>= 0.88` 高保護、`0.68..0.88` 中/未知、`< 0.68` 低信心開放模糊比對）；保留既有 `PhoneticGlossary` 公開 API 不變
- Modify `rust/crates/lailaisay-core/src/mishearing.rs` — 刪除重複拼音邏輯，改委派至 `phonetic.rs`（支援破音字笛卡兒配對與 `0.35` 鼻音韻尾增減，確保既有 `玉米→域名` 測試持續通過）
- Modify `rust/crates/lailaisay-core/src/custom_words.rs` — 在 `CustomWordEntry` 新增 `#[serde(default, skip_serializing_if = ...)]` 欄位：`app_bundles: Vec<String>`、`hit_count: u32`、`last_used_unix: u64`、`pinned: bool`；更新 `merge_by_original` 合併語意；新增 `record_hit`、`VocabSelectionContext`、`estimate_whisper_tokens`、`top_k_terms`、`prompt_text_for`、`polish_vocabulary_block_for`、`select_polish_vocabulary`（同時收納 `Prompt` 與 `Replacement` 目標詞，略過單中文字如 `裏→裡`，並維持 `polish_vocabulary_block` 的 `"orig" → "repl"` 格式與既有測試順序）
- Modify `rust/crates/lailaisay-core/src/pipeline.rs` — 新增 `whisper_initial_prompt_with_budget`（`WHISPER_PROMPT_TOKEN_BUDGET = 200`）與 `post_process_with_context(raw, opts, app_bundle)`（改以 `PhoneticMatcher` 執行三區段信心度修正）
- Modify `rust/crates/lailaisay-app/src/{pipeline.rs,shared.rs}` & `rust/crates/lailaisay-cli/src/main.rs` — 傳遞 `app_bundle` 與 `top_k_terms` 給 `whisper_initial_prompt_with_budget`、`TranscribeOptions.vocabulary` 及 `post_process_with_context`

**TDD Steps:**
- [ ] **Step 4.1（先寫失敗測試）**：
  - `phonetic.rs`：破音字匹配（`協調領導人`/`音樂`/`會計`/`成長`）、`zh/z` `n/l` `f/h` `an/ang` 模糊匹配且阻擋 `n↔r` 與 `馬↔慢`、中英混合（`7個習慣`、`OpenWrt`）、三區段信心度保護（高信心不改 `一些`/`需要`，低信心修正 `登塔學校→燈塔學校`）。
  - `custom_words.rs`：舊版 `DefaultCustomWords.json` 反序列化、`Replacement` 目標詞進入 `prompt_text()`、200 詞字典下 `estimate_whisper_tokens <= 200`、`app_bundle`/`cursor_context`/`pinned` 排序與既有 `prompt_text_zh` / `polish_vocabulary_block_lists_prompt_and_replacement` 測試通過。
- [ ] **Step 4.2（實作音素引擎與動態詞庫）**：完成上述 core/app/cli 修改。
- [ ] **Step 4.3（Phase 4 測試與 CER 閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-core --lib phonetic mishearing custom_words pipeline::tests
  RUSTFLAGS="-D warnings" cargo run -p lailaisay-cli -- bench --manifest fixtures/bench_zh_tw.jsonl --text-only --baseline /tmp/lailaisay-p1-base.json --max-cer-regression 0.0 --output /tmp/lailaisay-p4-base.json
  ```
- [ ] **Step 4.4（共通基準閘門與 Commit）**：跑完 Universal Baseline Gate 與 macOS `-D warnings` 檢查後 commit。

---

## Phase 5：多訊號辨識修正引擎（AI 潤稿參考＋貼後偵測＋HUD／設定快修閉環）

**Entry Criteria:** Phase 4 通過（統一音素與動態 Top-K 詞庫就緒）。
**Exit Criteria:** 徹底修補 `shared.rs:374` 原始 STT 單區段比對缺陷；AI 潤稿正式成為受音素／信心度／未回改三重保護的加權學習參考並獲得 `<uncertain_spans>` 雙向增益；非沙盒版支援貼後 12s 差異偵測與回改封鎖；全版本（含 App Store 沙盒版）具備「修正上一句並學習」卡片；`settings_ui.rs` 辭典模組拆出且完成隔離視窗目視驗證。

**Files:**
- Create `rust/crates/lailaisay-core/src/diff_align.rs` — 純 Rust 多區塊 LCS/Myers 對齊（`AlignedHunk { original, corrected, orig_char_range, corr_char_range }`、`extract_aligned_hunks`，雙向擴展單中文字至雙字詞界）
- Modify `rust/crates/lailaisay-core/src/corrections.rs` — 移除 `CorrectionRecord` 的 `Eq` derive（保留 `PartialEq`）；新增 `CorrectionSignalSource`（`UserExplicit +1.00`, `UserPostPaste +0.80`, `AiPolishReference +0.45/+0.20`, `UserReverted -1.50`）、`PromotionTier`（`None`, `Prompt >=0.50`, `Replacement >=1.00`）、`SuppressedPair`、`EvidenceEvent`、`PromotionStats`、`record_evidence`、`revert_and_suppress`、`promote_ready_tiered`、`learnable_substitutions`；舊版 `correction_history.json` 自動遷移（`added_to_dictionary` → `1.0` / `Replacement`，否則 `occurrence_count * 0.50`）
- Modify `rust/crates/lailaisay-core/src/mishearing.rs` — 加入 `STYLE_REWRITE_PAIRS`（`是不是↔是否`、`因為↔由於`、`但是↔然而`、`所以↔因此`、`可以↔能夠`、`沒有↔無`、`非常↔十分`、`然後↔接著`、`就是↔即`）與星期／日期／數詞互換阻擋
- Modify `rust/crates/lailaisay-core/src/custom_words.rs` — 新增 `AppliedReplacement` 與 `apply_replacements_traced` 追蹤本次觸發的 `Learned` 規則
- Modify `rust/crates/lailaisay-core/src/settings.rs` — 新增 `#[serde(default = "default_true")] pub observe_post_paste_corrections: bool`
- Modify `rust/crates/lailaisay-core/src/pipeline.rs` & `rust/crates/lailaisay-enhance/src/lib.rs` — 新增 `assemble_dictate_user_message_ex` 與 `enhance_with_hints`（注入 `<uncertain_spans>` + Top-K 詞表至 Ollama／Groq／Gemini）
- Modify `rust/crates/lailaisay-paste/src/{strategy.rs,lib.rs,macos.rs}` — 新增 `FocusedFieldSnapshot` 與 `read_focused_field_snapshot()`（`#[cfg(all(target_os = "macos", not(feature = "appstore")))]` 複用 `snapshot_focused_field`，`appstore` 與其他平台回傳 `None`）
- Create `rust/crates/lailaisay-app/src/settings_ui/dictionary_ui.rs` & Modify `settings_ui.rs`、`desktop.rs` — 拆出辭典頁，新增全版本通用的「修正上一句並學習」卡片（編輯 `last_final` → 即時預覽 `AlignedHunk` 與回改警告 → 更新剪貼簿 + `UserExplicit` 寫入 + 選用寫入 `personal_corpus/`）、托盤選單項「修正上一句並學習…」、顯示 `Prompt`/`Replacement`/`Learned` 標籤與一鍵「停用並封鎖」，並在 `appstore` 隱藏貼後觀察開關
- Modify `rust/crates/lailaisay-app/src/{pipeline.rs,shared.rs,host.rs}` —
  - `pipeline.rs`：`TextPipelineOutcome` 加入 `applied_replacements`；`apply_distribution_defaults` 強制 `observe_post_paste_corrections = false`；`enhance_with_hints` 與 `enhance_edit` 以 `#[cfg(not(feature = "appstore"))]` 隔離且維持 `-D warnings` 零警告。
  - `shared.rs`：改以 `extract_aligned_hunks(&out.local, &out.polished)` 產出 `pending_ai_hunks`（附帶 `transcript.uncertain_spans()` 重疊查詢的 `stt_min_prob`），並暫存 1 句上限 5 分鐘的 `last_pcm_16k`（`Cancel` 時清空）。
  - `host.rs`：新增 `#[cfg(not(feature = "appstore"))] post_paste_observer: Option<PostPasteObserver>`，於貼上後 12 秒內（每 2 秒或下次熱鍵前）比對欄位變更，派發 `UserReverted`（`-1.50`＋封鎖）或 `UserPostPaste`（`+0.80`）並只提交未被回改的 `pending_ai_hunks`（`AiPolishReference`）。

**TDD Steps:**
- [ ] **Step 5.1（先寫失敗測試）**：
  - `diff_align.rs`：多處修改句（去語助詞＋補標點＋兩處錯字）正確抽出多個獨立 `AlignedHunk`；單字左／右擴展雙字詞界。
  - `corrections.rs` + `mishearing.rs`：`AiPolishReference` 拒學 `是不是→是否`／`週四→週三`／`他→她`；低信心 `AiPolishReference` 2 次晉升 `Prompt`、3 次晉升 `Replacement`；高信心 `AiPolishReference` 2 次不直接進 `Replacement`；`UserReverted` 立即停用辭典規則並封鎖重學；舊版 `correction_history.json` 無痛遷移。
  - `lailaisay-enhance`：`<uncertain_spans>` 注入格式與翻譯模式不注入。
  - `lailaisay-paste`：`appstore` 下 `read_focused_field_snapshot()` 必回 `None`。
  - `lailaisay-app`：`apply_distribution_defaults` 強制關閉 `observe_post_paste_corrections`；`dictionary_ui` egui 繪製測試與 `ApplyQuickFix` 動作測試。
- [ ] **Step 5.2（依序實作 core → enhance → paste → app）**：逐 crate 實作並即時跑窄測試。
- [ ] **Step 5.3（Phase 5 測試閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-core --lib diff_align corrections mishearing pipeline::tests settings::tests
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-enhance
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-paste
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-paste --features appstore
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-app --lib --features appstore
  # macOS 全功能與 App Store 交叉檢查
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-app --lib --features mic,whisper,qwen
  RUSTFLAGS="-D warnings" cargo check -p lailaisay-app --features mic,whisper,appstore,qwen
  ```
- [ ] **Step 5.4（強制視覺目視驗證 — 隔離單視窗截圖）**：
  - 以隔離環境啟動 `TOK_CONFIG=/tmp/lailaisay-p5/hex_settings.json TOK_CUSTOM_WORDS=/tmp/lailaisay-p5/hex_custom_words.json target/debug/lailaisay-app --settings --no-tap`。
  - **嚴禁全螢幕截圖、嚴禁 AppleScript 點擊桌面**：只針對設定視窗執行 `screencapture -l <windowID>`，直接目視檢驗自訂辭典分頁、「修正上一句並學習」卡片與 `Prompt`/`Replacement`/`Learned` 標籤排版無裁切或重疊，並確認 `--features appstore` 正確隱藏 AI 潤稿與貼後觀察開關。
- [ ] **Step 5.5（共通基準閘門與 Commit）**：跑完 Universal Baseline Gate 與 `bench` 回歸比對後 commit。

---

## Phase 6：低信心雙通道 Beam Rescoring（`Whisper` / Windows Worker）

**Entry Criteria:** Phase 5 通過。
**Exit Criteria:** 僅在短句且第一輪聲學信心低、機器算力（RTF）充裕時自動觸發 Beam Search（`beam_size = 5`），搭配嚴格防回歸擇優規則，避免拉長慢速 CPU 延遲或產生幻覺。

**Files:**
- Modify `rust/crates/lailaisay-core/src/settings.rs` — 新增 `#[serde(default = "default_true")] pub enable_beam_rescore: bool`（`enableBeamRescore`）
- Modify `rust/crates/lailaisay-stt/src/lib.rs` — 新增純函式 `should_beam_rescore(pass1_min_prob, uncertain_char_ratio, audio_secs, pass1_ms) -> bool`（`audio <= 15s`, `pass1_ms <= 2500`, `rtf <= 0.60`, `min_prob < 0.55 || uncertain_ratio >= 0.15`）與 `accept_beam_rescore(pass1, pass2) -> bool`（非空、無幻覺、長度比 `0.6..=1.5`、`mean_prob +0.03` 或 `min_prob +0.08`）
- Modify `rust/crates/lailaisay-stt/src/{whisper.rs,worker_protocol.rs,process_whisper.rs,bin/whisper_worker.rs}` — 在 `Request` 加 `#[serde(default, skip_serializing_if = "Option::is_none")] pub allow_beam_rescore: Option<bool>`；於 `WhisperCppTranscriber` 實作 Pass 2 `SamplingStrategy::BeamSearch { beam_size: 5, patience: -1.0 }` 與 `[timing] beam_rescore` 結構化日誌
- Modify `rust/crates/lailaisay-app/src/shared.rs` — 將 `settings.enable_beam_rescore` 傳入 `TranscribeOptions`

**TDD Steps:**
- [ ] **Step 6.1（先寫失敗測試）**：針對 `should_beam_rescore`（慢速 CPU 跳過、長音檔跳過、高信心跳過、低信心觸發）、`accept_beam_rescore`（防幻覺與長度爆衝回歸）、`worker_protocol::Request` 新舊相容撰寫單元測試。
- [ ] **Step 6.2（實作 Beam Rescoring）**：完成 `settings.rs`、`lailaisay-stt` 與 `shared.rs` 串接。
- [ ] **Step 6.3（Phase 6 測試閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-stt --features process-whisper
  RUSTFLAGS="-D warnings" cargo check -p lailaisay-stt --bin lailaisay-whisper-worker --features whisper
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-stt --features mic,whisper,qwen
  RUSTFLAGS="-D warnings" cargo check -p lailaisay-app --features mic,whisper,appstore,qwen
  ```
- [ ] **Step 6.4（共通基準閘門與 Commit）**：跑完 Universal Baseline Gate 與 macOS 困難音檔 `bench` 對比（驗證 RTF 與 CER）後 commit。

---

## Phase 7：個人語音訓練場（Voice Dojo）與離線本機 LoRA 微調閉環

**Entry Criteria:** Phase 6 通過（個人語料庫、多訊號學習與 `lailaisay-cli bench` 均已穩定）。
**Exit Criteria:** 使用者可選擇性錄製高頻錯詞練習句累積個人語料，並在 Apple Silicon 本機離線執行 LoRA 微調，產出模型必須同時通過「個人驗證集 CER 進步 >= 0.5%」與「真實音檔通用集遺忘 <= 0.3%」雙重 `bench` 閘門才原子寫入 `models_dir()`；Python 腳本完全隔離於 `.app`/`.pkg` 之外。

**Files:**
- Create `rust/crates/lailaisay-core/src/dojo.rs` & Modify `lib.rs` — 純 Rust 練習句產生器 `generate_dojo_prompts(&store, &dict, count) -> Vec<DojoPrompt>`（優先涵蓋高頻錯詞／被封鎖誤判詞、自訂專有名詞、台灣華語近音與中英夾雜對照句）
- Modify `rust/crates/lailaisay-app/src/settings_ui/dictionary_ui.rs` — 可收合的「個人語音練習（本機語料收集）」選用卡片（100% 本機、沙盒安全）；離線 CLI 訓練指令提示以 `#[cfg(not(feature = "appstore"))]` 隱藏
- Create `rust/scripts/train-personal-asr.py` — 獨立離線訓練腳本：
  1. 讀取 `TOK_CORPUS_DIR`（預設 `personal_corpus/manifest.jsonl`），驗證 16kHz 單聲道 WAV 並依音檔 SHA-256 去重，確定性切分 85% 訓練 / 15% 驗證（<30 句警告、建議 >=100 句）。
  2. 透過 `mlx-whisper` LoRA（Apple Silicon 預設，`r=8, alpha=16`, `q_proj/v_proj`, `lr=1e-4`, 2–3 epochs；非 MLX 退回 PyTorch+PEFT）微調 `large-v3-turbo` 或 `Breeze-ASR-25` 基底權重 → 合併權重 → 轉出 ggml `.bin`。
  3. **強制雙 Bench 閘門**（任一失敗即中止，絕不安裝）：
     - 個人驗證集：`lailaisay-cli bench --manifest <val.jsonl> --backend whisper --model <candidate.bin> --baseline <base_val.json> --max-cer-regression -0.005`
     - 通用集防遺忘（必須提供真實含音檔的 `--general-manifest`）：`lailaisay-cli bench --manifest <general_audio.jsonl> --backend whisper --model <candidate.bin> --baseline <base_gen.json> --max-cer-regression 0.003`
  4. 雙閘門通過後以 `tmp -> rename` 原子寫入 `<models_dir()>/ggml-personal-<base>-<YYYYMMDD>.bin` + 中繼資料 `.json`；加 `--activate` 可更新 `selectedWhisperModel` 供 App 重載（`Work::ReloadModel`）。

**TDD Steps:**
- [ ] **Step 7.1（先寫失敗測試）**：`dojo.rs` 單元測試（優先挑選高頻錯詞與字典詞、去重、無資料時回傳預設台灣華語基準句）；`train-personal-asr.py --dry-run` 驗證語料切分與缺少 `--general-manifest` 音檔時拒絕執行。
- [ ] **Step 7.2（實作 Dojo 與離線腳本）**：實作 `dojo.rs`、UI 選用卡片與 `rust/scripts/train-personal-asr.py`。
- [ ] **Step 7.3（Phase 7 測試與打包稽核閘門）**：
  ```sh
  cd rust
  RUSTFLAGS="-D warnings" cargo test -p lailaisay-core --lib dojo
  python3 -m py_compile scripts/train-personal-asr.py
  python3 scripts/train-personal-asr.py --dry-run --corpus /tmp/lailaisay-dojo-fixture --general-manifest /tmp/lailaisay-gen-audio.jsonl
  # 打包與 App Store 紅線最終稽核
  bash scripts/package-macos-app.sh --layout-only --app-store
  test -z "$(find dist/lailaisay.app -name '*.py' -o -name '*.swift')"
  test -z "$(git ls-files '*.swift' '*.p8')"
  ruby fastlane/tests/upload_verified_test.rb
  ```
- [ ] **Step 7.4（共通基準閘門與 Commit）**：macOS 補跑 `--app-store` 實包 `codesign --verify --deep --strict` 與 `nm -u` 私有 API 檢查（`CGS|SLS` 僅允許公開的 `CGShieldingWindowLevel`），確認全線綠燈後 commit。
