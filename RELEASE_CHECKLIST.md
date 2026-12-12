# lailaisay 三版上架流程

說「上架」或「準備上架」就一起準備下列三版，全部來自同一份 Git 提交。準備完成後，依授權分別執行正式發布與送審。

| 管道 | 候選檔案 | 必要檢查 |
| --- | --- | --- |
| Mac App Store | `app-store/lailaisay.pkg` 與 SHA-256 | 通用版、沙盒、安裝程式簽章、描述檔、商店中英文與審核說明 |
| Windows x64 | `windows/` 內的 Setup EXE、免安裝 ZIP 及兩份 SHA-256 | 同一工作流程、版本與提交，安裝、升級、資料保留、準確與極速模式實際辨識、Whisper 備援及解除安裝 |
| GitHub 公開版 | `github/` 內的 Mac 公證 ZIP、上述兩個 Windows 檔及三份 SHA-256 | 通用版、一般解壓簽章、Apple 公證票證、Gatekeeper、六檔白名單 |

## 準備候選版

在簽署用 Mac 安裝 Python 3.11 以上版本、Rust、Xcode、Fastlane 和 GitHub CLI。從專案根目錄進入 `rust/`。所有步驟都會保留舊的 `dist/lailaisay.pkg` 與 `dist/lailaisay.app`。

1. 唯讀查詢 App Store Connect 的審核狀態與最新建置號。更新 `macos/Info.plist`、`Cargo.toml`、`Cargo.lock`，遞增 Mac 建置號。Windows 第四段沿用 GitHub Actions 建置序號。
2. 更新 `fastlane/metadata/{zh-Hant,en-US}/`、`fastlane/metadata/review_information/notes.txt` 及 `release-notes/<版本>.md`。公開說明的 Windows 檔名用 `lailaisay-Setup-<版本>.<run>-x64.exe`，組裝時會自動代入序號。
3. 執行下列本機預檢，確認變更與測試。只提交應公開的源碼、設定與文件，保護金鑰、錄音、日誌和使用者設定。

```sh
cd rust
python3 -B scripts/prepare_release.py check
python3 -B -m unittest discover -s scripts/tests -p 'test_*.py'
cargo test --locked --workspace --features lailaisay-stt/process-whisper
```

4. 取得推送授權後，把候選提交推到 `release/<版本>-<Mac 建置號>`。現有 [rust 工作流程](.github/workflows/rust.yml) 會建置及測試。須等同一提交的 `test`、`macos`、`windows` 全部成功。Windows 單獨重跑或 PR 合併測試的結果無法代替整套驗證。
   Windows 要用相同的華語與英語錄音核對兩個 Cohere 模型的引擎紀錄，再用損壞的模型驗證 Whisper 備援。華語結果必須輸出繁體字並保留兩個時間。兩種套件均須含 6 個辨識程序（兩種引擎各有 Vulkan、AVX2、相容 CPU）、內建多語言 Small Q5_1、授權與 Visual C++ 執行庫。完整與 Nano Q8 權重只在使用時下載。
5. 在乾淨的候選提交上執行 `mac`。它會在 `dist/release-builds/<完整提交碼>/` 下分別建置兩個 universal2 App，執行 `sh scripts/check_fastlane_tests.sh` 及 `fastlane mac verify_package`。可與 CI 同時執行。
6. 取得 Apple 公證授權後，設定 `NOTARYTOOL_PROFILE` 或[公證腳本](rust/scripts/notarize-macos.sh)列出的三個 API 金鑰環境變數，再執行 `notarize`。只會送出 Developer ID 版。已送出時先查狀態，避免重送。
7. 取得完整 CI 的 run ID，執行 `assemble` 及 `verify`。檢查通過才會建立整套目錄。已完成的同版產物不會被覆蓋，重驗時直接用 `verify`。

```sh
python3 -B scripts/prepare_release.py mac
python3 -B scripts/prepare_release.py notarize
gh run list -w rust.yml --commit "$(git rev-parse HEAD)" --json databaseId,number,conclusion,url
python3 -B scripts/prepare_release.py assemble --run "$RUN_ID"  # RUN_ID 取自上列 databaseId
python3 -B scripts/prepare_release.py verify
```

## 正式發布前

- [ ] 核對 `dist/releases/<版本>-<Mac 建置號>/manifest.json`、`release-notes.md`、三個子目錄及來源提交。CI 檔案只保留 14 天。
- [ ] 在目標硬體實測。Mac 核對麥克風、熱鍵、切換模型、剪貼簿與直接貼上。Rosetta 測試無法涵蓋 Intel Mac 的顯示卡與效能。Windows 核對繁中、數字、貼上、GPU 回退及舊設定。現有 Windows 流程未簽 Authenticode，須在下載說明揭露。
- [ ] 核對隱私權、第三方授權及發布說明。CI 的 ad-hoc Mac 測試版使用獨立識別碼，不可當成公開下載檔。
- [ ] 商店上傳獲授權後，先確認其他版本的審核狀態。不要改名、覆蓋或撤回審核中的其他版本。從同一提交執行 `fastlane mac release`，它會先重驗三版。獲准送審後才執行 `fastlane mac submit_review`，再以 `./scripts/release_status.sh` 核對。審核通過會自動發布。
- [ ] 合併、建立標籤與公開 GitHub Release 分別依授權執行。確認標籤指向已驗證提交，僅上傳 `github/` 的六個檔案，使用同層上方的 `release-notes.md` 作為說明。發布後重新下載比對 SHA-256。

延伸說明見 [Windows](rust/WINDOWS.md)、[Mac 測試與公證](rust/MAC_SMOKE.md)、[Mac App Store](rust/APP_STORE.md)。
