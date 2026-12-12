# lailaisay

**按住說話，鬆手即輸入。** 本機離線語音辨識、台灣繁體中文最佳化、越用越懂你的個人化學習語音輸入工具。

Press-and-hold a hotkey to transcribe your voice locally and paste the result wherever you're typing — built in **Rust** (egui + whisper.cpp + transcribe.cpp) for macOS and Windows.

> **lailaisay** (`com.yikai.lailaisay`) is a separate product from [Hex](https://github.com/kitlangton/Hex). Hex is MIT-licensed (Copyright (c) 2025 Kit Langton); this repository keeps that license and adds copyright for lailaisay modifications. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

## 核心特色

- **完全本機語音辨識**：錄音與文字辨識在你的電腦上完成，不需要帳號，無追蹤或分析。
- **多引擎與模型自由切換**：
  - **準確模式**是 macOS 與 Windows 首次設定的推薦選項，使用 Cohere Transcribe 2.0 完整版 Q8，約 2.4 GB。
  - **極速模式**在兩個平台都可選用，使用 [Nano Q8](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf)，約 528 MB。實際速度依硬體而異，錯字可能較多。兩個模式都透過 `transcribe.cpp` 在本機執行。
  - **Qwen3-ASR（1.7B Q4 / 0.6B Q8，macOS 選用）**：速度快、台灣中文與中英夾雜表現優秀，記憶體較省；可在設定中切換。
  - **Breeze-ASR-25（MediaTek Research，Apache 2.0，macOS 選用）**：針對台灣華語與中英混講微調的 GGUF 模型。
  - **Whisper（tiny / base / small / medium / large-v3 / large-v3-turbo）**：跨平台通用；macOS 使用 Metal，Windows 自動偵測 Vulkan GPU 並在需要時無縫回退至 AVX2 / CPU。
- **靜音防護與高精準音訊管線**：前置緩衝防吃字、尾音保留、純 Rust 語音活動偵測（VAD）避免按鍵停頓時誤把提示字庫傾倒出來，並支援低信心片段的 Beam Search 二次確認。
- **越用越準的個人化學習迴路**：
  - **一句快速修正**：辨識完畢後，可從選單列「修正上一句並學習…」或「設定 → 自訂辭典」直接修改錯字；系統自動對齊差異並記憶你的習慣用語，無需手寫複雜規則。
  - **貼上後自動觀察（macOS 直接下載版，預設開啟）**：貼上後 12 秒內若你在原輸入框手動修改剛貼上的文字，lailaisay 會於本機比對並自動累積修正權重（不啟用於 Mac App Store 沙盒版）。
  - **一鍵「封鎖」**：不想要的自動替換可一鍵加入封鎖名單，不再誤改。
  - **台灣腔音近比對與動態詞庫提示**：整合注音／聲韻混淆比對，動態挑選最相關的詞彙提示語音模型。
  - **個人語音道場（Voice Dojo）與離線微調**：於「自訂辭典」展開練習你常被聽錯的詞彙，亦可選擇僅在本機保存個人練習語料，供進階離線 LoRA 腳本（`rust/scripts/train-personal-asr.py`）使用。
- **可選 AI 潤稿（僅直接下載版／Windows 版）**：預設關閉；開啟後可搭配本機 Ollama、Groq 或 Google Gemini 進行順稿，並於低信心詞彙提供輔助線索，同時安全地累積高信任度的字詞修正建議。**Mac App Store 版本不含任何 AI 潤稿或第三方 AI 傳輸功能。**

## 快速開始

### macOS

- **Mac App Store 版**：在 Mac App Store 安裝 `lailaisay`。僅需麥克風權限；預設按住 `⌘⇧Space` 說話，放開後自動複製到剪貼簿，按 `⌘V` 貼上。
- **直接下載版（Developer ID）**：啟動後依「首次使用引導」下載推薦語音模型（預設 `Cohere Transcribe 2.0 Q8`，約 2.4 GB）並授權**麥克風**與**輔助使用**（必要時加上輸入監控），按住熱鍵說話放開即可自動貼入前景視窗。

**切換極速模式**　初次設定時可選「Cohere Transcribe 2.0 Nano Q8 · 極速模式」並按「下載並使用」。已有模型時，開啟「設定 → 語音模型」，按「下載極速模式」或「極速模式」，再按「儲存設定」。要切回完整版，選「準確模式」並儲存。兩個模型可以同時保留在電腦上。

### Windows

- 執行安裝檔 `lailaisay-Setup-<版本>.<建置序號>-x64.exe`（不需系統管理員權限，安裝於 `%LOCALAPPDATA%\Programs\lailaisay`），或完整解壓縮免安裝版 ZIP 後執行 `lailaisay-app.exe`。
- 在「設定 → 語音模型」下載「準確模式」或「極速模式」，選取後按「儲存設定」。升級會保留原本的模型選擇。想離線開始可直接選「Whisper 備援」。
- 若 Cohere 的 GPU 和 CPU 辨識都失敗，程式會用同一段錄音嘗試本機 Whisper，最後可用內建的多語言 Whisper Small（約 190 MB）。「語音模型」會顯示實際使用的引擎。
- 系統匣提供**開啟設定**、**修正上一句並學習…**與**結束 lailaisay**。預設按住 `Win+Shift+Space` 說話、放開後自動貼上（可在設定改為 `Ctrl+Shift+Space`）。
- 完整說明見 [`rust/WINDOWS.md`](rust/WINDOWS.md)。

## 從原始碼建置與驗證

`rust/rust-toolchain.toml` 鎖定 Rust stable（1.85+）。

### macOS（Apple Silicon／Intel）

```bash
cd rust
./scripts/mac-smoke.sh
# expected: 去台南。

# 執行桌面版（含麥克風、Whisper、Cohere、Qwen3-ASR 與 Breeze-ASR-25）
cargo run -p lailaisay-app --release --features mic,whisper,qwen

# 打包「lailaisay 測試版」，與正式版分開授權
./scripts/package-macos-app.sh
```

### 離線測試與辨識品質評測（CLI）

```bash
# 全 workspace 單元測試
cargo test --manifest-path rust/Cargo.toml --workspace --features lailaisay-stt/process-whisper

# 文字後處理測試
cargo run --manifest-path rust/Cargo.toml -p lailaisay-cli -- process --text '去台南。'

# 離線 CER / WER 基準測試
cargo run --manifest-path rust/Cargo.toml -p lailaisay-cli -- bench --dataset rust/crates/lailaisay-core/testdata/bench_zh_tw.jsonl
```

## 相關文件

- 隱私權政策（中英對照）：[`PRIVACY.md`](PRIVACY.md)
- Rust Workspace 與資料目錄說明：[`rust/README.md`](rust/README.md)
- macOS 建置、Developer ID 公證與實機檢查：[`rust/MAC_SMOKE.md`](rust/MAC_SMOKE.md)
- Mac App Store 沙盒版與上架流程：[`rust/APP_STORE.md`](rust/APP_STORE.md)
- Windows 建置、安裝程式與 GPU 回退診斷：[`rust/WINDOWS.md`](rust/WINDOWS.md)
- [三版上架流程](RELEASE_CHECKLIST.md)會一起準備 Mac App Store、Windows 與 GitHub 公開版，核對版本、簽章和校驗碼。

## License

MIT. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
