# 語音辨識持續進化與多訊號自我學習（STT Continuous Learning）設計規格

日期：2026-12-06　狀態：待使用者審閱（經 `/swarm` 四角色架構交叉審查定案）

## 1. 目標與核心原則

讓 `lailaisay` 的語音轉文字（以台灣繁體中文與中英夾雜為主）具備可量測、可累積、越用越精準的持續進化能力，並嚴格遵守兩項核心原則：

1. **依序開發、依序測試（Sequential Development & Testing）**：整體演進切分為 Phase 1 → Phase 7 七個嚴格遞進階段，每一階段皆為獨立可編譯單元，必須通過 crate 單元測試、workspace CI、Mac App Store 沙盒檢查與 `lailaisay-cli bench` CER 回歸閘門後，才進入下一階段。
2. **AI 潤稿作為辨識修正的參考之一（AI Polish as a Gated Correction Reference）**：不廢棄既有 AI 潤稿比對機制，而是修補其原始缺口並升級為「多訊號證據融合引擎」——將 AI 潤稿差異與使用者顯式快修、貼上後手動修改、STT 聲學信心度、台灣華語音素近似度及負向回改訊號共同加權評分，並採兩階段晉升避免誤學污染辭典。
3. **Qwen3-ASR 速度優先主引擎定位（實機確認）**：依實機測試 Qwen3-ASR 推理速度明顯快於 Whisper，因此 macOS 預設推薦模型維持 `Qwen3-ASR 1.7B Q4`（`qwen3-asr-1.7b`），`Breeze-ASR-25` 定位為選用的台灣華語／中英夾雜高準確模型；所有 VAD、信心度抽取、動態熱詞（`RunOptions.vocabulary` + `prompt`）與 `<1ms` 音素匹配皆嚴格保護 Qwen 單次推論快路徑。

## 2. 現況根因診斷（已讀程式與上游 crate 確認）

- **學習閉環斷裂與單區段比對失效**（`lailaisay-app/src/shared.rs:372-381`、`lailaisay-core/src/corrections.rs:168-195`）：
  - `shared.rs:374` 以原始 STT `transcript.text`（含簡體字、語助詞、無標點）與 `out.polished` 比對，經由只剝除最長共同前綴／後綴的 `infer_substitution` 抽取單一替換。只要同一句出現兩處以上變更（例如簡轉繁＋去語助詞＋補句號），即塌縮為整句差異而遭長度限制或 `is_likely_mishearing` 拒絕，實際上幾乎學不到詞。
  - 使用者在貼上後手動改對的專有名詞從未回流系統；也未追蹤本次究竟觸發了哪些 `Learned` 規則，導致誤傷無法自動降權。
- **詞庫與音素匹配割裂**（`lailaisay-core/src/custom_words.rs:199-219`、`phonetic.rs:20-128`、`mishearing.rs:139-182`）：
  - UI 新增與自動學到的規則皆為 `EntryType::Replacement`，但 `prompt_text()` 只讀 `EntryType::Prompt`，且全量注入易超過 Whisper 224 tokens 上限。
  - `PhoneticGlossary` 僅載入靜態 `DefaultPhoneticGlossary.json`、限純中文字、僅取 `pinyin 0.10.0` 單一讀音（漏失 `長/調/行/重/樂/率/會` 等台灣常用破音字）且不吃使用者辭典；`mishearing.rs` 的 `final_core` 過度剝離 `-n`/`-ng` 至裸母音，易將 `馬↔慢`、`機↔金` 誤判為近音。
- **錄音前處理與後端缺口**（`lailaisay-app/src/host.rs:824-876`、`lailaisay-stt/src/record.rs:182-200`、`qwen.rs:58-92`）：
  - `ArmDelayedStart` 先亮「錄音中」卻等 200ms 才開麥克風，且放開熱鍵立刻關流，造成吞起音與切尾音。
  - `resample_to_16k` 為無低通濾波的線性插值，48kHz 降 16kHz 時高頻齒音（`ㄓ/ㄗ`、`ㄕ/ㄙ`、`s/sh`）產生混疊失真。
  - `qwen.rs` 將整段音訊壓成單一區段（破壞停頓標點）、未呼叫 `maybe_save_last_wav`、未利用 `transcribe-cpp` 的 `vocabulary` 與 `WhisperRunOptions`。
- **上游依賴實證結果**：
  - `transcribe-cpp = 0.3.1`（MIT）**沒有** `VadSession`；因此 VAD 必須實作為純 Rust 自適應能量＋過零率模組（全平台與沙盒皆可用）。
  - `Breeze-ASR-25`（Apache 2.0，台灣華語／中英夾雜）的 GGUF 版（`handy-computer/Breeze-ASR-25-gguf`）由現有 `transcribe-cpp 0.3.1` 原生支援（`RunExtension::Whisper`），但 `WhisperRunOptions` 不可與 `RunOptions::prompt`/`vocabulary` 並用且不開放 `beam_size`。
  - `whisper-rs = 0.13.2` 提供 `full_n_tokens`、`full_get_token_prob`（非 `full_get_token_p`）、`full_get_token_text_lossy` 及 `SamplingStrategy::BeamSearch`；處理中文 byte-level BPE 時必須合併跨 token 的 UTF-8 位元組並取最小機率，且維持 `set_token_timestamps(false)` 避免數字洩漏。

## 3. 系統架構與資料流

```mermaid
flowchart TD
    Mic["麥克風預收音 + 150ms 尾音保留"] --> FIR["零依賴 Blackman-Harris Sinc 抗混疊降採樣 16kHz"]
    FIR --> VAD["純 Rust 自適應 VAD 切靜音 + 時間戳映射"]
    VAD --> STT["STT 引擎: Whisper / Breeze-ASR-25 / Qwen3-ASR"]
    Ctx["前景 App + 游標鄰近文脈 + Top-K 動態詞庫"] -.->|<=200 tokens Prompt / Vocab| STT
    STT -->|Transcript + mean_prob/min_prob + UncertainSpan| Gate{"低信心且 RTF 允許?"}
    Gate -->|是 Phase 6 Whisper| Beam["Beam Search (beam_size=5) 防回歸擇優"]
    Gate -->|否| Local["本地管線: 標點 -> 繁中 -> 語助詞 -> 詞典追蹤 -> 三區段信心度音素匹配"]
    Beam --> Local
    Local -->|"out.local + UncertainSpan + Top-K 詞表"| Enhance["選用 AI 潤稿 (非 App Store)"]
    Enhance -->|out.polished| PostLLM["apply_post_llm_terms + 規則追蹤"]
    Local -->|App Store / AI Off| Paste["貼上 / 複製剪貼簿"]
    PostLLM --> Paste
    PostLLM -.->|"diff_align(out.local, out.polished) -> AiPolishReference (+0.20/+0.45)"| Fusion["多訊號證據融合引擎 CorrectionStore"]
    Paste -.->|"AX 貼後 12s 觀察 (非 App Store) -> UserPostPaste (+0.80) / UserReverted (-1.50)"| Fusion
    Paste -.->|"HUD/設定頁 修正上一句 (全版本含 App Store) -> UserExplicit (+1.00) / UserReverted (-1.50)"| Fusion
    Fusion -->|>=0.50 Prompt / >=1.00 Replacement / 封鎖清單| Dict["CustomWordDictionary + PhoneticMatcher"]
    Fusion -.->|選擇性開啟 savePersonalCorpus| Corpus["本機個人語料庫 personal_corpus/"]
    Corpus --> Bench["lailaisay-cli bench CER/WER 評測閘門"]
    Corpus --> LoRA["Phase 7 離線本機 LoRA 微調 -> Bench 雙閘門 -> 熱重載"]
```

## 4. 核心技術設計

### 4.1 統一信心度契約（跨 Phase 2 / 4 / 5 / 6）

在 `lailaisay-core/src/punctuation.rs` 定義單一結構並 re-export，消除多套信心型別落差：

- `pub const UNCERTAIN_PROB_THRESHOLD: f32 = 0.68;`
- `pub struct UncertainSpan { pub text: String, pub char_start: usize, pub char_end: usize, pub min_prob: f32 }`
- `TranscriptionSegment` 保留原有 `text`/`start`/`end` 與 `new()` 簽章，新增 `mean_prob: Option<f32>`、`min_prob: Option<f32>`、`uncertain_spans: Vec<UncertainSpan>`（`sanitize_transcription_segments` 保留欄位並裁切越界區段）。
- `Transcript` 維持原結構欄位不變，新增方法 `min_prob(&self) -> Option<f32>` 與 `uncertain_spans(&self) -> Vec<UncertainSpan>`（轉換為全文 `char` 座標）。
- Windows `worker_protocol::Reply::Transcript` 以平行可選欄位 `segment_confidence: Vec<SegmentConfidence>`（含 `mean_prob` / `min_prob` / `uncertain_spans`，`#[serde(default)]`）回傳，確保舊版 worker 與測試夾具完全相容。

### 4.2 台灣華語統一音素與三區段信心度閘門（Phase 4）

- **破音字表與兩階段近音距離**：內建約 50 個台灣常用異讀破音字（`行/重/長/樂/率/參/調/會/傳/彈/數/著/和/垃/圾/液/還/...`），單詞展開上限 `MAX_TERM_KEY_VARIANTS = 16`。音素距離區分精確同音（`0.00`）、平翹舌與前後鼻音（`0.15`：`zh/z`, `ch/c`, `sh/s`, `an/ang`, `en/eng`, `in/ing`）、非遞移 `n↔l`/`r↔l`/`f↔h`（`0.25`，不讓 `n↔r` 誤連），以及僅供 `mishearing.rs` 學習閘門使用的鼻音韻尾增減（`0.35`，保留既有 `玉米→域名` 測試）。
- **混合中英與辭典合一**：`PhoneticMatcher::build(&glossary, &dictionary)` 同時索引內建詞表、使用者 `Prompt` 與 `Replacement` 目標詞，並支援純中文、中英混排（`7個習慣`、`Qwen3模型`）與 4 字元以上英文專有名詞（`OpenWrt`、`Claude`）。
- **三區段信心度保護**：將字元信心值預設自 `seg.mean_prob.or(seg.min_prob)` 初始化，再以 `seg.uncertain_spans` 覆寫低信心區段：
  - 高信心（`>= 0.88`）：禁止一切模糊音素與內建 2 字詞表改寫，僅允許使用者辭典 3 字以上精確同音詞。
  - 中等或未知信心（`0.68..0.88` 或 `None`）：允許精確同音（含破音字）及使用者 3 字以上近音（`<= 0.25`）。
  - 低信心（`< 0.68`）：開放精確同音、台灣近音（`<= 0.25`，2 字近音限使用者辭典）與英文模糊比對（編輯距離比 `<= 0.30`）。
- **動態 Top-K 情境詞庫檢索**：修補 `custom_words.rs:200` 漏讀 `Replacement` 目標詞的問題，改由 `CustomWordDictionary::top_k_terms` 依 `pinned (+100)`、`app_bundle_affinity (+4.0/+1.5)`、`cursor_neighbor_overlap (+5.0)`、`recency_decay (14 天半衰期)`、`hit_count` 排序，嚴格控制在 `WHISPER_PROMPT_TOKEN_BUDGET = 200`（上限 30 詞）與潤稿詞表上限 45 詞。

### 4.3 多訊號證據融合與「AI 潤稿參考」機制（Phase 5）

- **純 Rust 多區塊對齊（`lailaisay-core::diff_align`）**：以單中文字、連續 ASCII 單字、標點空白為原子，執行受限於 `MAX_ATOMS = 512` 的確定性 LCS/Myers 對齊，一次抽取出句子內所有獨立替換區塊（`AlignedHunk`），過濾純標點空白與 >20 字改寫，並將單中文字差異雙向擴展為雙字詞界。AI 訊號一律對齊 `out.local → out.polished`，絕不再對齊原始 `transcript.text`。
- **四類證據權重與防誤學閘門**：
  - `UserExplicit`（`+1.00`）：HUD／設定頁「修正上一句並學習」或手動加入，立即達標。
  - `UserPostPaste`（`+0.80`）：非沙盒版貼上後 12 秒內（或下次熱鍵前）於同欄位偵測到使用者局部修正且通過近音檢查；2 次或搭配低信心即晉升。
  - `AiPolishReference`（`+0.45` 或 `+0.20`）：`out.local → out.polished` 替換區塊必須先通過 `STYLE_REWRITE_PAIRS`（阻擋 `是不是↔是否`、`因為↔由於` 等風格改寫）、日期／星期／數字互換阻擋、`MEANINGFUL_HOMOPHONES`（`他/她`、`的/得/地`、`在/再`）與升級版 `is_likely_mishearing`。若該區塊與 STT 低信心區段（`min_prob < 0.65`）重疊記 `+0.45`，高信心原文僅記 `+0.20`，且於非沙盒版須等貼後觀察期未遭使用者回改才寫入。
  - `UserReverted`（`-1.50`＋封鎖清單）：若管線追蹤到某條 `EntrySource::Learned` 規則將 `A` 改為 `B`，而使用者改回 `A`，立即停用該辭典項目並寫入 `suppressed_pairs` 永久防重學。
- **兩階段晉升（Two-Tier Promotion）**：
  - `evidence_score >= 0.50`：先晉升為 `PromotionTier::Prompt`（加入 `EntryType::Prompt`，作為 Whisper/Qwen/Breeze 提示與音素候選，零強制全域取代風險）。
  - `evidence_score >= 1.00`：再晉升為 `PromotionTier::Replacement`（寫入 `EntryType::Replacement` 並附帶 `app_bundles` 情境標籤）。
- **雙向 AI 潤稿增益**：在非 App Store 版本中，`assemble_dictate_user_message_ex` 於 `<raw_transcript>` 前注入精簡的 `<uncertain_spans>`（`p < 0.65`）與 Top-K 動態詞表，讓 Ollama／Groq／Gemini 聚焦修補真正的聲學不確定區段，同時產出更乾淨的 `AiPolishReference` 訊號。

### 4.4 Mac App Store 沙盒與向下相容邊界

- **App Store 版（`--features appstore`）紅線**：
  - 不變更 `lailaisay-appstore.entitlements`（維持 `app-sandbox`、`audio-input`、`network.client`、`files.user-selected.read-only`）。
  - `enhance_with_hints` 與 `enhance_edit` 於呼叫端加 `#[cfg(not(feature = "appstore"))]`；`apply_distribution_defaults` 同步強制 `ai_enhancement_mode = Off` 與 `observe_post_paste_corrections = false`。
  - `PostPasteObserver` 與 `lailaisay-paste::read_focused_field_snapshot` 在 `appstore` 下完全編譯移除（回傳 `None`）；App Store 使用者透過全版本通用的「修正上一句並學習」卡片享有完整個人學習能力。
  - `Breeze-ASR-25`（Apache 2.0，Hugging Face 下載）複用既有 `libtranscribe.*.dylib`，須於 `APP_STORE.md` 與 `notes.txt`（<=4000 字元）揭露。
  - Phase 7 離線微調腳本僅存於 `rust/scripts/train-personal-asr.py`，不打包進 `.app`/`.pkg`，且全 repo 維持零 `.swift` 檔案。
- **資料檔向下相容**：`hex_settings.json`（camelCase）、`hex_custom_words.json`、`hex_phonetic_glossary.json`、`correction_history.json` 與 `worker_protocol.rs` 所有新增欄位一律使用 `#[serde(default)]`（搭配 `skip_serializing_if`），並保留 `TOK_*` 環境變數與舊版 `correction_history.json` 遷移規則（`added_to_dictionary == true` → `1.0` / `Replacement`；否則 `occurrence_count * 0.50`）。

## 5. 風險與非目標

- **風險與緩解**：
  - 熱鍵快速雙擊（200ms 內開啟→取消→重開 CoreAudio）：實作 Phase 2 時須於 macOS 實機驗證 UI 執行緒無卡頓，並保留 `LiveRecorder: !Send` 約束。
  - Phase 7 防止災難性遺忘：強制要求真實音檔組成的 `--general-manifest` 作為通用集閘門（`lailaisay-cli bench` 若帶 `--model` 且未加 `--text-only`，遇零音檔 manifest 必須以非零碼中止）。
  - `CorrectionRecord` 既有 `#[derive(Eq)]` 與 `f32` 衝突：Phase 5 改為 `#[derive(PartialEq)]`（與 `CorrectionStore` 一致）。
- **非目標**：
  - 不在 App Store 版重新啟用雲端 AI 潤稿或新增 Accessibility 權限。
  - 不在 Phase 1–6 引入 Python 執行期依賴或 `.swift` 原始碼。
  - Phase 5 Windows 端先以共用「修正上一句」閉環為主，UIAutomation 貼後讀取留作 Phase 5b 擴充點。
