# lailaisay 上架約定

使用者說「上架」或「準備上架」時，依 [RELEASE_CHECKLIST.md](RELEASE_CHECKLIST.md) 一起準備以下三版，使用同一份 Git 提交與行銷版本。

1. Mac App Store 沙盒通用版，含簽署的 PKG、繁中與英文商店文案及審核說明。
2. Windows x64 安裝程式與免安裝 ZIP。
3. GitHub 公開版，含 Apple 公證的 Mac 通用 ZIP、上述兩個 Windows 檔、三份 SHA-256 及發行說明。

用 `rust/scripts/prepare_release.py verify` 核對整套產物。缺任何一版或檢查未通過時，回報缺項和原因。依授權範圍區分準備、推送候選分支、公證、送審與正式發布，保留既有審核和已發布檔案。
