# lailaisay Mac App Store 上架準備

每次上架都依[三版上架清單](../RELEASE_CHECKLIST.md)準備 Mac App Store、Windows 與 GitHub 公開版。以下單獨打包的指令供開發與測試使用。正式上傳前，`fastlane mac release` 會先驗證本次三版候選檔案。

> 建立日期：2026-09-21。憑證與流程改寫自 `PilotApp_Flutter_Standalone/docs/ios_release_guide.md`、`docs/ios_certificate_info.md` 與 `ios/fastlane/Fastfile`。密碼、私鑰內容一律不寫進本 repo。

## 0. App Store 建置變體（cargo feature `appstore`）

Mac App Store 審核強制要求 App Sandbox。Developer ID 版（`macos/lailaisay.entitlements`）刻意不開沙盒；App Store 版改用 `--features appstore`，差異如下：

| 功能 | Developer ID 版 | App Store 版（`appstore`） |
| --- | --- | --- |
| 全域按住說話熱鍵 | `CGEventTap`（需輔助使用／輸入監控） | Carbon `RegisterEventHotKey`（`lailaisay-input/src/carbon.rs`），不需任何權限；熱鍵必須是「修飾鍵 + 一個按鍵」，不支援 fn 單鍵或純修飾鍵；Esc 無法取消 |
| 輸出到前景 App | AX insert / CGEvent ⌘V / System Events | 只寫剪貼簿，狀態顯示「已複製」，使用者自行 ⌘V |
| Speak-to-Edit | AX 讀取選取文字 | 無法讀取選取文字，功能實際停用（狀態「no selection」） |
| 前景 App 辨識 | System Events | `NSWorkspace`（沙盒可用） |
| 設定與模型路徑 | `~/Documents/hex_*.json`、`~/Library/Application Support/com.yikai.lailaisay/models` | 同樣的相對路徑，但落在沙盒容器 `~/Library/Containers/com.yikai.lailaisay/Data/…`；不會匯入舊資料 |
| 權限頁 | 輔助使用／麥克風／輸入監控／自動化 | 只顯示麥克風 |
| entitlements | `macos/lailaisay.entitlements` | `macos/lailaisay-appstore.entitlements`（sandbox + audio-input + network.client + files.user-selected.read-only） |

**Qwen3-ASR 與 Breeze-ASR-25（2026-10-11 / 2026-12-06）**：App Store 版也編入 `qwen`（`package-macos-app.sh --app-store` 預設 `mic,whisper,appstore,qwen`），設定的模型目錄與下拉選單列出 Qwen3-ASR（預設快速推薦）與選用的 Breeze-ASR-25（MediaTek Research，Apache 2.0，台灣華語／中英夾雜）GGUF，內建模型為零，皆由使用者主動選擇下載（來源 Hugging Face，與 Whisper 共用同一個 `network.client`）。transcribe.cpp 以動態函式庫放在 `Contents/Frameworks`，與 App 同憑證簽署。已驗證：以開發憑證重簽的沙盒副本（去掉需 profile 的 `application-identifier` / `team-identifier`，沙盒保留）可從 Frameworks 載入並以 Metal 載入容器內的 `Qwen3-ASR-1.7B-Q4_K_M.gguf`。**尚未驗證**：商店簽署的 `.pkg` 通過 App Store Connect 驗證（巢狀 dylib 簽署）、沙盒內從選單下載 GGUF 並辨識、審核結果。送審前先用 `fastlane mac beta`（TestFlight）實測。

已驗證（2026-09-21，本機 Apple Silicon）：`--app-store` 打包成功、`codesign` 含 sandbox entitlement、`pkgutil --check-signature` 通過；以 `open dist/lailaisay.app` 啟動後程序存活、`hex_settings.json` 寫入容器 `Data/Documents`、stderr 出現「Carbon hotkey registered (⌘⇧SPACE)」。預設字典改為編譯進二進位（原本從 repo 路徑讀取，沙盒下會 EPERM）。

已實機驗證（2026-09-21）：Carbon 熱鍵 ⌘⇧Space 按住說話可用。（2026-09-24）啟動時出現麥克風授權詢問。尚待驗證：模型下載是否落在容器內、`rfd` 開檔面板匯入字典。注意：從終端機直接執行沙盒版二進位不會重設 `HOME`，會因存取 `~/Documents` 失敗而退出；請用 `open dist/lailaisay.app` 測試。`--once` 需讀 repo 內的 fixture，沙盒版不適用。

## 1. 憑證與 Developer Portal 狀態（2026-09-21）

| 項目 | 狀態 |
| --- | --- |
| `3rd Party Mac Developer Application: Henyi Lai (S6EDV86VSB)`（App Store Connect 憑證 `779932RTZS`，效期至 2027/07/21） | ✅ 鑰匙圈已有私鑰，簽署 `.app` |
| `3rd Party Mac Developer Installer: Henyi Lai (S6EDV86VSB)`（憑證 `93BXZ5BTR6`，效期至 2027/09/21） | ✅ 2026-09-21 以 API 申請並匯入鑰匙圈，簽署 `.pkg` |
| `Apple Distribution`（舊憑證；2026-10-17 通知已撤銷，2026-11-08 自鑰匙圈刪除） | ⛔ 已失效，**不可備用**。Mac App Store 不需要它（那是 iOS 用）；現存的新憑證 `D69842W9YH` 效期至 2027/11/08，屬 PilotApp iOS |
| `Apple Development` 舊憑證（`U49YYAZ6GV`，名稱 `Apple Development: Henyi Lai (SESYZEB89N)`） | ⏳ 2026/12/08 到期。本專案未使用（NBLM2PPTX 的 `--sandbox-test` 原本用它，已改用新版）。刻意不撤銷，讓它自然到期 |
| `Apple Development` 新憑證（`U3LN3WSS86`，名稱 `Apple Development: Created via API (7AXGRN3B24)`，2026-11-08 以 ASC API 建立） | ✅ 2027/11/08 到期，已匯入鑰匙圈（`4C4A8DD0…`）。NBLM2PPTX `--sandbox-test` 使用 |
| Bundle ID `com.yikai.lailaisay`（Developer Portal 資源 `2F889GYMND`，platform UNIVERSAL） | ✅ 2026-09-21 註冊 |
| Provisioning Profile「lailaisay Mac App Store」（`KBMFVU6T89`，MAC_APP_STORE，效期至 2027/07/21） | ✅ 已下載為 `macos/lailaisay-appstore.provisionprofile`（可提交，非機密） |
| App Store Connect API Key | ✅ Key ID `7AXGRN3B24`、Issuer `69a6de7f-8267-47e3-e053-5b8c7c11a4d1`，私鑰 `AuthKey_7AXGRN3B24.p8` 放在 repo 根目錄（`.gitignore` 與 CI 都會擋下） |
| App Store Connect 的 App 紀錄 | ✅ 2026-09-21 建立：App ID `6814312066`、名稱 lailaisay、SKU `lailaisay-macos`、主要語言 zh-Hant，https://appstoreconnect.apple.com/apps/6814312066 |

憑證備份：`~/Desktop/iOS_Certificates_Backup/mac_installer_2026.{key,cer,p12}`，p12 密碼與該資料夾既有備份相同（見 `PilotApp_Flutter_Standalone/docs/ios_certificate_info.md`）。請把該資料夾備份到安全位置。

## 2. App Store Connect 需手動完成

1. ✅ App 紀錄已建立（App ID `6814312066`）。建立時「使用者存取權限：完整存取權限」未能儲存，若有其他團隊成員需要存取，到 App 資訊頁再設定。
2. ⚠️ App Store Connect 首頁提示《Apple Developer Program 許可協議》已更新，需由「帳號持有人」在 https://developer.apple.com/account 接受，否則無法提交新 build 送審。

## 3. 建置設定狀態

| 項目 | 狀態 |
| --- | --- |
| cargo feature `appstore`（app / paste crate） | ✅ |
| `macos/lailaisay-appstore.entitlements` | ✅ |
| `macos/lailaisay-appstore.provisionprofile` | ✅ |
| `Info.plist` `ITSAppUsesNonExemptEncryption = false`、`NSHumanReadableCopyright` | ✅ |
| `Info.plist` `CFBundleShortVersionString` / `CFBundleVersion` | 目前 `1.3` / `9`（見 §5.0 歷程）；每次上傳 `CFBundleVersion` 必須遞增，`fastlane mac check_version` 會比對 |
| `scripts/package-macos-app.sh --app-store` | ✅ 建置 → 嵌入 profile → 沙盒簽署 → `productbuild` → `dist/lailaisay.pkg` |
| `fastlane/Fastfile`（`mac` 平台 lanes） | ✅ |
| 1024×1024 圖示 | ✅ `AppIcon.icns` 內含；App Store Connect 另需上傳同一張 1024×1024 PNG（無 alpha） |
| CI | Linux job 驗證 `--layout-only --app-store` 與 paste 沙盒測試；macOS job 跑 `appstore` feature 的測試與 `cargo check` |

## 4. App Store Connect 上架素材清單（待準備）

| 素材 | 規格 | 狀態 |
| --- | --- | --- |
| App 名稱 | ≤30 字，`lailaisay` | ✅ `fastlane/metadata/*/name.txt` |
| 副標題 | ≤30 字 | ✅ zh-Hant「按住說話，語音變文字」、en-US |
| 說明 | ≤4000 字，zh-Hant + en-US；已說明「複製到剪貼簿後 ⌘V」 | ✅ `fastlane/metadata/*/description.txt` |
| 關鍵字 | ≤100 字，逗號分隔 | ✅ |
| 促銷文字 | ≤170 字，選填 | ✅ |
| 此版本新增功能 | 首版「首次發布」 | ✅ |
| 螢幕截圖 | 1440×900，5 張（一般、語音模型、自訂辭典、AI 潤稿、錄音 HUD） | ✅ `fastlane/screenshots/zh-Hant/`（2026-09-21 自 `--app-store` 沙盒版重新擷取，熱鍵顯示 ⌘⇧Space）；第 5 張的備忘錄文字為示意，HUD 為實際擷取 |
| App 預覽影片 | 選填 | 選填 |
| 支援網址 | 必填 | ✅ https://github.com/laihenyi/lailaisay（2026-09-21 已開啟 Issues 作為聯絡管道） |
| 行銷網址 | 選填 | ✅ 同上 |
| 隱私權政策網址 | **必填**；須說明麥克風錄音只在本機處理，選用的 Groq/Gemini 會把文字送到第三方 | ✅ `PRIVACY.md`（中英對照），`fastlane/metadata/*/privacy_url.txt` 指向 https://github.com/laihenyi/lailaisay/blob/main/PRIVACY.md；已 push，公開可存取 |
| App 隱私（Nutrition Label） | 2026-09-21 已填「不收集資料」並發佈；依據：開發者不接收任何資料，Groq/Gemini 為使用者自備金鑰、預設關閉的選用功能 | ✅ |
| 年齡分級 | 問卷全部「無／否」，結果 4+（無適用類別） | ✅ 2026-09-21 |
| 版權 | `© 2026 Henyi Lai`（`metadata/copyright.txt`，隨 `fastlane mac release` 上傳） | ✅ |
| 類別 | 主要：生產力工具；次要：工具程式；副標題「按住說話，語音變文字」；內容版權：不含第三方內容 | ✅ 2026-09-21 App 資訊已儲存 |
| 價格與供應範圍 | 免費（USD 0.00，175 個國家或地區，App 發佈時供應） | ✅ 2026-09-21 |
| 審核備註 | `metadata/review_information/notes.txt`（操作步驟、模型下載、沙盒授權說明、不需登入）；聯絡人 Henyi Lai / james@pilot.game.tw | ✅ 2026-09-21 已儲存於版本 1.0 頁面（含聯絡電話）。repo 為公開，`review_information/phone_number.txt` 刻意不提交；`fastlane mac release` 不會覆蓋網頁上已填的電話 |
| 第三方授權 | whisper.cpp（MIT）、Hex（MIT）、內嵌字型（OFL）已在 `LICENSE`/`NOTICE`/`FONT-LICENSE.txt` | ✅ |

fastlane metadata 目錄結構（`fastlane mac release` 讀取）。截圖重製：開啟設定視窗後用 `screencapture -l <windowID>` 擷取各分頁，再用 PIL 合成 1440×900 背景與標題。

```
rust/fastlane/metadata/zh-Hant/
  name.txt  subtitle.txt  description.txt  keywords.txt
  release_notes.txt  support_url.txt  privacy_url.txt  marketing_url.txt
rust/fastlane/metadata/copyright.txt
rust/fastlane/metadata/primary_category.txt   # PRODUCTIVITY
rust/fastlane/screenshots/zh-Hant/*.png
```

## 5. 上架流程

### 5.0 歷程

| 日期 | 版本 | 動作 |
| --- | --- | --- |
| 2026-09-21 | 1.0 (1) | `fastlane mac release` 上傳 pkg + metadata + 截圖，`fastlane mac submit_review` 送審 |
| 2026-09-22 | 1.0 (1) | **被拒**：二進位引用私有 API `_CGSSetWindowBackgroundBlurRadius`（來自 winit 0.30.13 `set_blur`）。修法：`vendor/winit` 移除該 FFI 與呼叫，`Cargo.toml` `[patch.crates-io]` 覆蓋 |
| 2026-09-22 | 1.0 (2) | 以修正後的 winit 重新打包、`fastlane mac beta` 上傳 build 2，App Store Connect 網頁「更新審查內容 → 重新提交至 App 審查」重送 |
| 2026-09-23 | 1.0 (2) | **被拒** 2.1(a)：審核者在權限頁按「開啟」後，系統麥克風清單裡沒有 lailaisay（App 從未發出 TCC 請求，只有第一次錄音時 cpal 才觸發） |
| 2026-09-24 | 1.0 (3) | Apple 通知 ITMS-90886（build 3 簽章缺 `com.apple.application-identifier`，只影響 TestFlight，不影響審核）。已在 `lailaisay-appstore.entitlements` 加入 application-identifier 與 team-identifier，下次上傳生效 |
| 2026-09-24 | 1.0 (3) | 修法：啟動時與權限頁「開啟」主動呼叫 `AVCaptureDevice requestAccessForMediaType:`（`lailaisay-input::request_microphone_access`），本機 `tccutil reset Microphone com.yikai.lailaisay` 後啟動即出現授權詢問；上傳 build 3，API `PATCH /appStoreVersions/{id}/relationships/build` 綁定 build，網頁「更新審查內容 → 重新提交至 App 審查」重送；狀態 WAITING_FOR_REVIEW |
| 2026-09-25 | 1.0 (3) | **被拒** 2.1(a)：「嘗試聽寫時出現錯誤訊息」（MacBook Air M3、macOS 27.0）。本機全新沙盒重現：預設 AI 潤稿 Smart + Ollama，審核機沒有 Ollama，文字其實已複製，但狀態列被「Ollama unavailable — local filters only」蓋掉並顯示紅色「錯誤」 |
| 2026-09-26 | 1.0 (4) | 修法：成功貼上／複製的狀態優先（`copied; <附註>` 顯示綠色已複製）；App Store 版首次安裝預設關閉 AI 潤稿；無模型時顯示「需要語音模型」與指引；無模型時下載完成自動啟用；沙盒讀不到選取文字，App Store 版隱藏「選取改寫」並不註冊 ⌥⇧Space。build 4 送審，審查備註同步更新 |
| 2026-09-26 | 1.0 (4) | `fastlane mac beta` 上傳；Apple 處理約 70 分鐘後 VALID，上傳紀錄無警告（ITMS-90886 已解）。API 綁定 build 4、API 更新審查備註，網頁「更新審查內容 → 重新提交至 App 審查」重送；狀態 WAITING_FOR_REVIEW |
| 2026-09-27 | 1.0 (4) | **被拒** 5.1.1(i)／5.1.2(i)：App「似乎」會把個人資料送給第三方 AI 服務，但未事先揭露資料內容與接收方、未取得同意、隱私政策未載明 |
| 2026-09-27 | 1.0 (5) | 修法（走 Apple 的「不含第三方 AI 服務」路徑）：App Store 版整個移除 AI 潤稿——設定頁隱藏「AI 潤稿」（`ai_polish_supported()`）、每次啟動強制 `ai_enhancement_mode=Off`（`apply_distribution_defaults`）、RefreshOllama 防禦性擋下；商店描述（zh-Hant/en-US）刪除 AI 潤稿宣傳並明寫唯一網路連線是模型下載；PRIVACY.md 加 Mac App Store 版不傳資料聲明；entitlements 註解同步。build 5 打包上傳，處理約 2 分鐘即 VALID（無警告），API 綁定 build 5 並 PATCH 審查備註 |
| 2026-09-27 | 1.0 (5) | 重送：被拒狀態下 Resolution Center 訊息線（submission details 頁「訊息」區）**沒有開發者回覆輸入框**（被拒與 DEVELOPER_REJECTED 狀態下 DOM 皆確認無 textarea／回覆按鈕；4 則訊息全是 Apple 來信）——Apple 信中要求的「reply to this rejection to confirm」實務上只能靠審查備註（App Review Information）承載，BUILD 5 段已完整聲明不含第三方 AI 服務。途中曾以版本頁「將此版本從審查中移除」實驗找回覆框（版本回 DEVELOPER_REJECTED），確認無果後「重新提交審查 → 提交以供審查（1.0 (5)）」重送，狀態 WAITING_FOR_REVIEW |
| 2026-10-02 | 1.0 (5) | **已上架**：ASC API `appStoreState=READY_FOR_SALE`（手動發佈已完成）。同日處理 Apple「Developer ID Sub-CA 2027-02-01 到期」通知：以 Account Holder 網頁建立 G2 Developer ID Application 憑證（API 建立回 403）、本機鑰匙圈刪除舊憑證（`developerID_2022.p12` 已備份）、`package-macos-app.sh --developer-id` + `notarize-macos.sh` 實跑通過（notarytool Accepted `bc5d6771-efe9-4477-ba42-14d73399101c`、staple OK、`spctl` = Notarized Developer ID）。Developer Portal 上的舊憑證刻意不撤銷，讓它自然到期 |
| 2026-10-11 | 1.1 (6) | 新增 Qwen3-ASR（transcribe.cpp 動態函式庫放 `Contents/Frameworks`，模型不內建、由選單下載）。審查備註超過 4000 字元上限（`fastlane mac release` 的 metadata 步驟報錯）→ 刪掉 build 4 的歷史段落；`sync_screenshots` 需 `FASTLANE_ENABLE_BETA_DELIVER_SYNC_SCREENSHOTS=1`。pkg 上傳後處理 VALID（含巢狀 dylib 的商店簽署通過 ASC 處理）。`asc review submit --build-id fcf6820d-9767-47be-8078-fb7c9aaef240 --confirm` 送審，狀態 WAITING_FOR_REVIEW（提交 2026-10-11 13:32 UTC，submission `84e79ab8-9a81-4697-ad50-798b86e5518a`）。釋出方式仍為手動 |
| 2026-10-13 | 1.1 (6) | **已上架**：ASC 原始 API `appStoreVersions` 的 1.0／1.1 都是 `READY_FOR_SALE`；公開商店（iTunes lookup `id6814312066`）顯示 `version=1.1`、`currentVersionReleaseDate=2026-10-12T22:23Z`（台北 10-13 06:23）、`releaseDate=2026-09-29`、免費。注意 `asc status` 的摘要會把已發佈版本寫成 `READY_FOR_DISTRIBUTION`，那是 CLI 的顯示差異，以原始 API 與公開商店為準 |

| 2026-10-19 | 1.2 (7) | 首次使用引導上架送審。`macos/Info.plist` 1.2／build 7；`./scripts/package-macos-app.sh --app-store` 產 pkg（22.8 MB，App Store 簽章）；`fastlane mac release` 上傳 pkg＋metadata＋截圖（metadata 步驟自動建立 1.2 版本紀錄）；build 7 約 2 分鐘 `VALID`；`asc validate --version 1.2` 只剩「no build attached」一條阻擋；`asc review submit --build-id 45ccdb9a-67a8-4a90-9fca-c19e73368aa8 --confirm` 綁定並送審，submission `e139d4ed-f5bd-45f7-a7d9-168deba90c7b`（2026-10-19 14:59 UTC），狀態 `WAITING_FOR_REVIEW`。審查備註回讀 3,164 字元、含 1.2 段與「no third-party AI service」聲明。釋出方式仍為手動 |
| 2026-10-23 | 1.2 (7) | **已上架**：ASC API `appStoreVersions` 1.2 為 `READY_FOR_SALE`、已綁 build 7（`45ccdb9a-67a8-4a90-9fca-c19e73368aa8`）；公開商店（iTunes lookup `id6814312066`）`version=1.2`、`currentVersionReleaseDate=2026-10-22T22:54Z`（台北 10-23 06:54）。手動發佈已完成 |
| 2026-12-06 | 1.3 (9) | 本機語音辨識升級（零損耗預收音、自適應 VAD 防靜音吐詞庫、台灣華語音素與動態詞庫偏置、選用 Breeze-ASR-25、修正上一句並學習、選單列事件驅動低耗電待機）與上架流程強化（移植 PilotApp 的字數上限檢查、`asc validate` 預檢、強制 `AFTER_APPROVAL` 自動發佈與 `release_status.sh`）。build 8 上傳後送審前補入選單列待機 CPU 修正升為 build 9（`70449b24-385f-4773-aa5c-b205d4f28e3c`），處理 `VALID`；`fastlane mac submit_review` 自動綁定、預檢（0 blocking/error/warning）並送審，submission `e7fe08ce-e58c-44f1-b8b8-560fb63da826`（2026-12-06 15:53 UTC），狀態 `WAITING_FOR_REVIEW`、發佈方式 `AFTER_APPROVAL` |
| 2026-12-11 | 1.4 (10) | 預設語音模型改為 Cohere Transcribe 2.0（Q8_0 GGUF 約 2.4 GB，Glimpse-Dictation 轉檔，從 Hugging Face 下載；transcribe-cpp 0.3.1→0.6.0）、修正同音不同調誤改（時間／實踐）與舊學習記錄遷移灌爆辭典。審查備註新增 Cohere 下載說明（對應 2.5.19）。`fastlane mac release` 的上傳被誤報為失敗（altool 實際成功，ASC 約 1 分鐘後才出現 build），改以 `check_version` 輪詢確認 build 10（`478c1153-614d-4d6c-8eb6-a7674d34d549`）後，`update_metadata` + `submit_review` 送審，狀態 `WAITING_FOR_REVIEW`、發佈方式 `AFTER_APPROVAL`。此 build 僅 arm64；Intel／通用版預計以 1.4.1 送審 |

### 5.3.1 上傳誤報、pkg 版本比對與 Fastfile 回歸測試

`fastlane mac release`／`beta` 會把上傳結果改以 ASC 上是否真的出現該 build 號來判定（成因見 `rust/fastlane/Fastfile` 的註解：Xcode 27 的 altool 在上傳成功後仍會印一行無害的 `ERROR:`，fastlane 據此回報失敗）。

上傳前也會展開 `dist/lailaisay.pkg`，比對裡面 `.app` 的 `CFBundleShortVersionString`／`CFBundleVersion` 是否等於目前設定（`macos/Info.plist`）。這是因為 pkg 是在 fastlane 之外打包的，fastlane 原本只確認檔案存在——若改過版本卻忘記重新打包，會把舊產物安靜地送上傳。

改動 Fastfile 或狀態腳本後，執行完整離線回歸測試（任何目錄皆可，不連線、不上傳）：

```bash
./rust/scripts/check_fastlane_tests.sh
# 依序執行：
# - upload_verified_test.rb（11/11；無 dist/lailaisay.pkg 時 T8/T9/T11 為 SKIP）
# - validate_release_test.rb（10/10；驗證 metadata 長度、review notes、releaseType、assert_submission_ready!）
# - fastfile_drift_test.rb（7/7；與 NBLM2PPTX 5 個共用函式骨架比對）
# - release_status_test.rb（9/9；release_status.rb 狀態解析）
```

測試涵蓋：
- 上傳判定六種路徑——ASC 有 build 時視為成功、ASC 沒有時視為失敗、上傳前就存在的 build 不得誤判、上傳成功時不多查 ASC、查不到 ASC 時要求人工核對、讀不出 build 號時中止
- `local_build_number` 讀到真實 `Info.plist`
- pkg 版本比對——真實 pkg 通過、build 不符時中止、行銷版本不符時中止、無法展開時中止

### 5.3.2 與 NBLM2PPTX 的邏輯一致性

NBLM2PPTX 的 `macos-app/fastlane/Fastfile` 是同一套上傳驗證與 pkg 版本比對的第二份實作。它沒有版控（公開 repo 的 `fastlane/` 在 `.gitignore` 內），所以兩邊會各自演化。

抽成共用模組會讓 NBLM2PPTX 必須依賴 lailaisay 的目錄存在才能執行 fastlane，比重複更脆弱。因此保留兩份實作，改用漂移測試確保邏輯不會走鐘：

```bash
ruby rust/fastlane/tests/fastfile_drift_test.rb
# 預期 7/7 passed（找不到 NBLM2PPTX 時 SKIP、exit 0）
```

測試比對五個共用函式（`asc_build_present?`、`wait_for_asc_build`、`upload_verified`、`pkg_versions`、`verify_pkg_version!`）的正規化後骨架，並確認 `beta`、`release` 兩條 lane 都有呼叫 `verify_pkg_version!`。正規化會抹掉本來就該不同的部分：註解、憑證來源（常數 vs `env!()`）、`local_build_number` 與 `local_build` 的命名、字串內容。

位置可用 `DRIFT_TARGET` 覆寫；改了其中一份就要同步另一份。

### 5.4 之後每次更新的標準流程

1. 改碼、測試（`cargo test --locked --workspace --features lailaisay-stt/process-whisper`，以 `--features appstore` 重跑 app/paste crate 測試）。
2. 同步更新 `macos/Info.plist`、`Cargo.toml` 和 `Cargo.lock` 的三段版號。每次上傳的 `CFBundleVersion` 都要比 App Store Connect 最新的建置號大。
3. App Store Connect 若沒有該行銷版本的紀錄，`fastlane mac release` 會自動建立；更新 `metadata/*/release_notes.txt`、`description.txt` 與 `review_information/notes.txt`（`Fastfile` 會於上傳前自動驗證 `name`/`subtitle`/`keywords`/`promotional_text`/`description`/`release_notes` 與 review notes ≤4000 字元上限）。
4. 更新 `release-notes/<版本>.md`，提交候選版本。依[三版上架清單](../RELEASE_CHECKLIST.md)建置、執行 Fastlane 回歸測試、完成公證並核對同一提交的 Windows 檔案。下列對外操作需取得相應授權。
5. `fastlane mac release`（檢查版本、驗證 metadata 與 review notes 長度、上傳 pkg + metadata + 截圖，設 `automatic_release: true`）。若僅改文案不傳新 pkg，可跑 `fastlane mac update_metadata`。
6. 送審：`fastlane mac submit_review` 會自動輪詢等到新 build 狀態變 `VALID`、綁定至該版本、執行 `asc validate` 預檢（與 `fastlane mac validate_release` 相同）、強制設為審核通過後自動發佈（`AFTER_APPROVAL`）並送審（遇 fastlane 舊 submission 卡關時自動 fallback 至 `asc review submit`）。
7. 送審後跑 `./scripts/release_status.sh` 一次看齊 ASC 線上版、編輯中／送審版、最新 builds 與公開 Mac App Store 狀態。
8. 記錄實際的上傳及送審結果，核對商店建置號與候選版一致。
9. **被拒後重送**：修正後 `CFBundleVersion` 遞增、`fastlane mac beta` 上傳新 build；`fastlane mac submit_review` 或 `asc review submit --app 6814312066 --platform MAC_OS --version <版本> --build-id <buildId> --confirm`（先加 `--dry-run` 預覽；§5.5）一次完成綁定與重送。要回覆 Apple 拒審訊息時注意：submission details 頁的「訊息」區**沒有回覆輸入框**（2026-09-27 於被拒與 DEVELOPER_REJECTED 狀態皆確認），回覆內容寫進審查備註（App Review Information）即可，審核員重審時以此為準。

送審前檢查私有 API：`nm -u dist/lailaisay.app/Contents/MacOS/lailaisay-app | grep -E 'CGS|SLS'` 應為空（`CGShieldingWindowLevel` 是公開 API，可忽略）。升級 eframe/winit 時要重新套用 `vendor/winit` 的修改。

備註：`fastlane precheck` 不支援 macOS，lanes 已設 `run_precheck_before_submit: false`。`review_information/phone_number.txt` 為 git-ignored 本機檔，換機器要重建。


### 5.5 `asc`（App Store Connect CLI）補審核生命週期

2026-10-03 評估 [rorkai/App-Store-Connect-CLI](https://github.com/rorkai/App-Store-Connect-CLI)（Go 單一二進位、MIT、非 Apple 官方；`brew install asc`，本機為 5.9.1）。它和 fastlane 走同一個 App Store Connect API，不是新的上架途徑。**分工：上傳＋metadata＋截圖仍用 `fastlane mac release`**（已跑通五次，且 asc 的 metadata 範本沒有 copyright、類別、價格、年齡分級欄位，格式是每語系一個 JSON，不能直接沿用 `fastlane/metadata`）；**審核生命週期、診斷與發佈改用 `asc`**，取代 §5.4 第 9 點手刻的 API PATCH 與網頁點擊。

一次性設定（金鑰存系統鑰匙圈，需在本機終端機自行執行；遙測預設開啟，建議關閉）：

```sh
asc telemetry disable
asc auth login --name lailaisay --key-id 7AXGRN3B24 \
  --issuer-id 69a6de7f-8267-47e3-e053-5b8c7c11a4d1 \
  --private-key ./AuthKey_7AXGRN3B24.p8 --network
asc auth status --validate
export ASC_APP_ID=6814312066   # 之後可省略 --app
```

常用命令（都支援 `--output table|json|markdown`；會寫入的命令需 `--confirm`，可先 `--dry-run`）：

| 情境 | 命令 |
| --- | --- |
| 看整體狀態／盯 build 處理 | `asc status --app 6814312066 --platform MAC_OS [--watch --poll-interval 30s]` |
| 送審前自檢（長度、截圖、價格、年齡分級、build 是否綁定） | `asc validate --app 6814312066 --version 1.1 --platform MAC_OS` |
| 為何不能送審／被拒後的阻礙 | `asc review doctor --app 6814312066 --platform MAC_OS`、`asc review status --app 6814312066` |
| 列 build 取 buildId | `asc builds list --app 6814312066 --output table` |
| 列版本取 versionId | `asc versions list --app 6814312066 --platform MAC_OS --output table` |
| 被拒後綁定新 build 並重送（attach-build → submissions-create → items-add → submissions-submit） | `asc review submit --app 6814312066 --platform MAC_OS --version 1.1 --build-id <buildId> --dry-run`，確認後改 `--confirm` |
| 更新審查備註（回覆拒審說明寫這裡，Resolution Center 沒有回覆框） | `asc review details-for-version --version-id <versionId>` 取 DETAIL_ID，再 `asc review details-update --id <DETAIL_ID> --notes "…"` |
| 舊 submission 卡 UNRESOLVED_ISSUES | `asc review submissions list --app 6814312066`、`asc review items list --submission <id>`、`asc review items update --id <itemId> --resolved true` 或 `asc review submissions-update --id <id> --canceled=true --confirm` |
| 審核通過後手動發佈 | `asc versions release --version-id <versionId> --confirm` |
| 截圖本機預檢／補傳單一語系（例如 en-US） | `asc screenshots validate --path fastlane/screenshots/zh-Hant --device-type APP_DESKTOP`；`asc screenshots upload --app 6814312066 --version 1.1 --locale en-US --path fastlane/screenshots/en-US --device-type APP_DESKTOP --skip-existing` |
| 任意 API | `asc api GET /v1/apps/6814312066/appStoreVersions --query 'filter[platform]=MAC_OS'`、`asc api PATCH … --confirm --body-file x.json` |

驗證狀態（2026-10-03，已 `asc auth login` 存鑰匙圈，`asc auth status --validate` = works）：對真實帳號實跑過的唯讀命令——`status --platform MAC_OS`（health green、build 5 VALID、版本 1.0 READY_FOR_DISTRIBUTION）、`review status`／`review doctor`（reviewState COMPLETE、0 blocker）、`validate --version 1.0`（1 error 為版本已 READY_FOR_DISTRIBUTION 不可編輯，屬預期；另 2 則 info：手動發佈、App Privacy 狀態 API 查不到）、`review submissions list`（列出 09-25／09-27 三筆 COMPLETE）、`review details-for-version`（讀到 fastlane 寫入的審查備註與聯絡人）、`versions list`。固定 ID：版本 1.0 `57694106-8041-4b31-8848-f2964d111a46`、審查詳情 `478b876f-e0c4-45ff-9ca5-3cb7898ce533`、build 5 `5a879417-a521-44d4-9bb3-64fc8596cd4f`。`screenshots validate --device-type APP_DESKTOP` 以現有 5 張 1440×900 截圖跑過，0 錯誤 0 警告。**尚未實跑（會寫入）**：`builds upload --pkg`（下次有新 build 先只傳 TestFlight 驗證，再決定是否取代 `fastlane mac beta`）、`review submit` 在 UNRESOLVED_ISSUES 狀態的行為。注意 `asc publish appstore --pkg` 需手填 `--version` 與 `--build-number`，沒有 `fastlane mac check_version` 的遞增防呆，因此上傳仍以 fastlane 為主。

### 5.1 打包（建置 + 簽署 + pkg）

```sh
cd rust
./scripts/package-macos-app.sh --app-store
# → dist/lailaisay.app（沙盒簽署、嵌入 profile）與 dist/lailaisay.pkg
```

驗證：

```sh
codesign -d --entitlements :- dist/lailaisay.app | grep app-sandbox
codesign --verify --deep --strict --verbose=2 dist/lailaisay.app
pkgutil --check-signature dist/lailaisay.pkg
```

GUI 實測：`open dist/lailaisay.app`，允許麥克風，選模型，按住 ⌘⇧Space 說話放開，狀態應顯示「已複製」，到任一輸入框 ⌘V。

### 5.2 上傳與送審（fastlane，需先完成 §2）

```sh
cd rust
fastlane mac check_version     # 比對 App Store Connect 最新 build 與 Info.plist CFBundleVersion
fastlane mac beta              # 上傳到 TestFlight 內部測試
fastlane mac release           # 驗證 metadata/review notes、上傳 pkg + metadata + 截圖（automatic_release: true）
fastlane mac update_metadata   # 僅更新商店文案與審查備註（不傳 pkg）
fastlane mac validate_release  # 離線長度檢查 + 遠端 asc validate 預檢
fastlane mac submit_review     # 等待 build VALID → 綁定 → asc validate → 設定 AFTER_APPROVAL → 送審
./scripts/release_status.sh    # 一頁總覽 ASC 與公開商店狀態
```

不用 fastlane 時，可用 `asc builds upload --app 6814312066 --pkg dist/lailaisay.pkg --version <版本> --build-number <build> --wait`（§5.5，上傳 pkg 尚未實測）、Transporter.app 或：

```sh
xcrun altool --validate-app -f dist/lailaisay.pkg -t macos \
  --apiKey 7AXGRN3B24 --apiIssuer 69a6de7f-8267-47e3-e053-5b8c7c11a4d1
xcrun altool --upload-app   -f dist/lailaisay.pkg -t macos \
  --apiKey 7AXGRN3B24 --apiIssuer 69a6de7f-8267-47e3-e053-5b8c7c11a4d1
```

（`altool` 會到 `~/.appstoreconnect/private_keys/AuthKey_7AXGRN3B24.p8` 找私鑰。）

### 5.3 送審前自我檢查

- 沙盒版在乾淨帳號實測：熱鍵、麥克風、模型下載、複製結果。
- `spctl` 對 App Store 版不適用（未公證屬正常），改看 App Store Connect 處理結果信件。
- 版本號：`CFBundleShortVersionString` 對應行銷版本，`CFBundleVersion` 每次上傳遞增。
- 審核備註要說明為何是選單列 App（`LSUIElement`）且沒有主視窗。

### 5.3a App Review Guidelines 修訂（Apple 通知，2026-10 收到）

送審前對照 <https://developer.apple.com/app-store/review/guidelines/> 現行全文。通知原文只列變更摘要；各條新條文的完整文字**未確認**（核實方法：開上述網頁讀 1.2、2.3.14、2.5.19、3.1.1(a)、5 全文）。下表的「對 lailaisay 的影響」是依通知摘要與本專案現況的判斷，不是 Apple 的說明。

| 條款 | 通知摘要 | 對 lailaisay 的影響與送審前動作 |
| --- | --- | --- |
| Before/After You Submit | 新增更多文件連結 | 送審前讀新增連結。 |
| 1.2 | 釐清適用的內容與 App 類型；未實作適當防護或收到通知後未改正，可能違反 Developer Code of Conduct | 本 App 無使用者生成內容、無社群。判斷為不適用；若日後加入分享或雲端功能須重評。 |
| 2.3.14（新） | 創作素材（creative assets）規範 | 影響截圖、App 預覽、圖示、商店描述。送審前確認素材皆為自製、與實際 App 畫面一致。 |
| 2.5.19（新） | 隱藏、休眠或未載明的功能（原屬 2.3.1） | **最需注意。** 所有程式內功能都須在審查備註或商店描述載明。App Store 版已移除 AI 潤稿（見 §5.0 build 5）；新增的首次使用引導、Qwen3-ASR 模型下載、「選取改寫」隱藏等也要寫進審查備註。App Store 版不得含停用但仍可被啟用的程式路徑（例如 `ai_polish_supported()` 擋掉的項目要確認不能被設定檔開啟）。 |
| 3.1.1(a) | 外部購買連結的 entitlement 說明調整 | 本 App 免費、無內購、無外部購買連結。不適用。 |
| 5 | 協助人口販運、剝削兒童的 App 會被下架並禁止替代發行 | 不適用。 |

### 5.3b 審查備註（2.5.19 用）

實際上傳的文字是 `fastlane/metadata/review_information/notes.txt`（`fastlane mac release` 會一起上傳，Apple 上限 4000 字元；1.2 版 3,165 字元）。2.5.19 要求程式內的每個功能都要在審查備註或商店描述裡說清楚，所以每次改到使用者看得到的功能，先對這張清單，再改那個檔案：

- 選單列 App（`LSUIElement`）、無帳號、免費、無內購、無廣告、無追蹤。
- 語音只在本機辨識（whisper.cpp／Qwen3-ASR／Breeze-ASR-25），唯一的網路連線是從 Hugging Face 一次性下載模型檔，音訊與文字不上傳。
- 首次使用引導的三步（選模型／開麥克風／試說一句）、可以「稍後再說」、完成前選單列顯示「需要設定」，以及下載進度條。
- 選單列「修正上一句並學習…」與設定 → 自訂辭典的快速修正卡片、一鍵封鎖與本機語音道場（皆為純本機資料）。
- 這個建置**沒有**的東西要明講：自動貼上（只複製）、AI 潤稿與任何第三方 AI 服務、選取改寫。
- 設定頁看得到的每一頁都要對得上商店描述（一般／語音模型／自訂辭典／權限）。
- 被 `ai_polish_supported()`、`speak_to_edit_supported()` 移除的路徑不能被設定檔重新開啟。

## 7. 1.2 送審準備（已於 2026-10-19 送審，2026-10-23 上架）

> 本節保留為 1.2 的送審紀錄。ASC 現況：1.2 `READY_FOR_SALE`、綁 build 7；下一版請照 §5.4 走。

- 版本號：`macos/Info.plist` 已是 `1.2` / build `7`（ASC 上最新是 1.1 的 build 6）。
- 已改：`fastlane/metadata/{zh-Hant,en-US}/release_notes.txt` 換成 1.2 的引導與下載進度條說明；`review_information/notes.txt` 換成 1.2 版（三步引導、新的測試步驟、仍無 AI 潤稿），3,165 字元。
- 聲明清單：§5.3b。商店描述（`description.txt`）本來就寫了「首次啟動選擇並下載語音模型／允許麥克風」，1.2 上架後才完全對得上。
- 已完成（2026-10-19）：
  1. `./scripts/package-macos-app.sh --app-store` → `dist/lailaisay.pkg`（22.8 MB；sandbox 簽章、profile 已嵌入、私有 API 只剩可忽略的 `_CGShieldingWindowLevel`）。
  2. `fastlane mac release`（`FASTLANE_ENABLE_BETA_DELIVER_SYNC_SCREENSHOTS=1`）上傳 pkg＋metadata＋截圖，deliver 自動建立 1.2 版本紀錄 `6f97c571-9867-423d-a96b-46161edfeb8d`。
  3. build 7（`45ccdb9a-67a8-4a90-9fca-c19e73368aa8`）處理約 2 分鐘後 `VALID`。
  4. `asc validate --version 1.2` → 1 個阻擋（no build attached）＋2 個 info（手動發佈、App Privacy 無法由 API 驗證）。
  5. `asc review submit --build-id … --dry-run` 預覽後 `--confirm` 送審：submission `e139d4ed-f5bd-45f7-a7d9-168deba90c7b`，版本 `WAITING_FOR_REVIEW`，審查備註回讀確認是 1.2 版（3,164 字元）。
- 待做：審核通過後手動發佈 `asc versions release --version-id 6f97c571-9867-423d-a96b-46161edfeb8d --confirm`；若被拒，照 §5.4 第 9 點的流程遞增 build 重送。
- 已知不阻擋：en-US 沒有任何截圖集（ASC 上 1.1 只有 zh-Hant 的 `APP_DESKTOP` 一組，審核仍通過）。要補就放 `fastlane/screenshots/en-US/*.png` 後 `asc screenshots upload --app 6814312066 --version 1.2 --locale en-US --path fastlane/screenshots/en-US --device-type APP_DESKTOP`。
- App Store 版只要求麥克風權限，試用步驟的輸出是剪貼簿（使用者自己按 ⌘V）。

## 6. 憑證到期提醒

| 憑證 | 到期 |
| --- | --- |
| Apple Development 舊（`U49YYAZ6GV`；本專案未使用） | 2026/12/08 |
| Apple Development 新（`U3LN3WSS86`；NBLM2PPTX `--sandbox-test` 使用） | 2027/11/08 |
| 3rd Party Mac Developer Application 與 Provisioning Profile | 2027/07/21 |
| 3rd Party Mac Developer Installer | 2027/09/21 |
| Developer ID Application（舊 Sub-CA，`69NQSK3F34`；`Y55MNG5ZHP` 2027/01/11 私鑰不在本機） | 2027/02/01 起失效，已由 G2 版取代；舊簽署並公證的 App 不受影響 |
| Developer ID Application G2（`FQRSNHSGW9`，SHA-1 `59AB8A1C…0032156`，2026-10-02 建立，鑰匙圈已匯入） | 2031/09/17（Apple 通知稱 G2 憑證每年需更新，以 Developer Portal 顯示為準） |

到期後重新申請憑證，並在 Developer Portal 重新產生 profile 覆蓋 `macos/lailaisay-appstore.provisionprofile`。

備註（2026-10-02 盤點）：帳號上 2026/12/06～12/09 到期的 Distribution Managed、Distribution、Development 不是 lailaisay 使用（App Store 簽署用 Mac App Distribution 與 Mac Installer），屬其他專案（如 PilotApp iOS）；已上架 App 不受影響，但下次出 iOS 版本前需先更新，Xcode 自動管理（Managed）的不要手動撤銷。舊 Developer ID（2027/01/11、2027/02/02）不撤銷，自然到期。
