# Windows x64 發行前置作業

## 0.9.6 來源與建置

1. 核對 `app/Cargo.toml`、`app/Cargo.lock` 中的兩個工作區套件，以及 `app/src-tauri/tauri.conf.json` 的主視窗標題。應用程式識別碼應為 `io.github.openlysub`。核對[首頁](../README.md)與[使用指南](FAQ.md)的操作說明。首頁不標示版本號，也不放更新說明連結。各版本的異動細節放在 GitHub Releases。
2. 從儲存庫根目錄執行 `node app/scripts/tests/session-ui.cjs`。在 `app/` 執行 `cargo test --locked --release -p openlysub-core`。確認預定提交包含所有頁面與原生模組，排除本機紀錄、模型權重、測試影音和建置產物。
3. 確定來源提交後，依[建置程序](../app/RELEASING.md)從該提交的 `app/` 建立 Windows x64 可攜版。核對 ZIP 內 `BUILD-INFO.txt` 的 `commit` 與 `source_sha256`。[手動建置工作流程](../.github/workflows/windows-mvp.yml)只產生驗收檔案。

## 發行包與驗收

1. 以全新資料夾解壓縮，確認主視窗版本、模型下載及載入、系統音訊、雙語浮窗和定稿。另以既有設定確認升級後可重新選取情境。
2. 測試四種使用情境的語言與模型條件、換人分行、短答及前句保留。勾選保留音訊後，驗證回聽、重新辨識、取消、取代與另存雙語 SRT。核對未保留音訊時仍能編輯譯文。
3. 建置腳本產生的檔名含來源雜湊。準備發行時，將通過驗收的 ZIP 命名為 `OpenlySub-0.9.6-windows-x64.zip`，依最終檔名重新產生 `SHA256SUMS.txt`，確認雜湊與驗收檔相同。
4. 公開前核對版本、授權、儲存庫可見性及發行資產。發布後再確認可匿名下載。

## 授權與資產

| 元件 | 準備對外分發時的核對項目 |
|---|---|
| OpenlySub 原始碼 | 遵循沿用的 MIT 授權，保留 OverlaySubs 作者的著作權及授權聲明。 [MIT 授權](../LICENSE) |
| 原生程式庫及 Rust 依賴 | 保留總授權清單和元件原有聲明。Windows ZIP 含 whisper.cpp、llama.cpp／ggml、Vulkan Loader、sherpa-onnx、ONNX Runtime、LiteRT 與 speech.cpp。核對實際 DLL 版本、適用聲明與 `speech-runtime/` 的授權檔。 [第三方授權](../app/THIRD_PARTY_NOTICES.md) |
| 隨附說話者模型 | 保留 3D-Speaker CAM++ 的 Apache-2.0 聲明及 pyannote segmentation-3.0 的 MIT 聲明，使用已鎖定的 ONNX 轉換版本及校驗值。 [說話者模型授權](../app/src-tauri/speaker-models/README.md) |
| 執行時下載的模型 | Whisper 與 Silero VAD 採 MIT，Haas-ja 採 Apache-2.0，PLaMo 遵循獨立的社群授權。另核對 FireRed 與 YAMNet 的來源與授權。ZIP 不附這些權重。 [鎖定模型清單](../app/models.json) · [Haas-ja 模型卡](https://huggingface.co/sakasegawa/Haas-ja-v1.0-GGUF) |
| PLaMo 的商業使用與再散布 | PFN 模型卡說明，適用營收或銷售門檻內的商業使用需先登記，超過門檻需另簽授權。若日後改為發送或鏡像權重，或散布字幕資料集，按 PFN 現行條款另行核對。 [PFN 模型卡](https://huggingface.co/pfnet/plamo-3-translate-8b-GGUF) · [PLaMo 社群授權](https://plamo.preferredai.jp/info/plamo-community-license-en) |
| 測試素材 | Git 歷史與發行包只應包含有適當發布權限的內容。正式附範例影音、字幕或截圖前，確認來源授權和個人資料。 |
