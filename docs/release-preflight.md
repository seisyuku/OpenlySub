# Windows x64 發行前置作業

## 發行包與驗收

1. 從乾淨的 Git checkout 依 [Windows 建置說明](../README.md#從這份原始碼建置) 建立 ZIP。將 `BUILD-INFO.txt` 的來源提交與預定發布的版本比對，再核對 `SHA256SUMS.txt`。
2. 在 Windows 用同一份 ZIP 驗收解壓及首次啟動。檢查模型下載與載入、即時字幕、繁中定稿，以及預設關閉的多人分行。把最低需求和下載方式寫入發行說明。
3. 公開前確認版本、倉庫可見性和發行資產。確認公開後才對外驗證無須登入即可下載。

本倉庫的 [Windows x64 workflow](../.github/workflows/windows-mvp.yml) 只建立驗收用的 Actions 產物。發行包包含 ZIP、校驗檔，以及 ZIP 內的建置資訊和授權檔。

## 授權與資產

| 元件 | 準備對外分發時的核對項目 |
|---|---|
| OpenlySub 原始碼 | 遵循沿用的 MIT 授權，保留 OverlaySubs 作者的著作權及授權聲明。 [MIT 授權](../LICENSE) |
| 原生程式庫及 Rust 依賴 | 保留總授權清單和元件原有聲明。Windows ZIP 含 whisper.cpp、llama.cpp／ggml、Vulkan Loader、sherpa-onnx、ONNX Runtime 與 speech.cpp。核對實際 DLL 版本、適用聲明與 `speech-runtime/` 的授權檔。 [第三方授權](../app/THIRD_PARTY_NOTICES.md) |
| 隨附說話者模型 | 保留 3D-Speaker CAM++ 的 Apache-2.0 聲明及 pyannote segmentation-3.0 的 MIT 聲明，使用已鎖定的 ONNX 轉換版本及校驗值。 [說話者模型授權](../app/src-tauri/speaker-models/README.md) |
| 執行時下載的模型 | Whisper 與 Silero VAD 採 MIT，Haas-ja 採 Apache-2.0，PLaMo 遵循獨立的社群授權。ZIP 不附這些權重。 [鎖定模型清單](../app/models.json) · [Haas-ja 模型卡](https://huggingface.co/sakasegawa/Haas-ja-v1.0-GGUF) |
| PLaMo 的商業使用與再散布 | PFN 模型卡說明，適用營收或銷售門檻內的商業使用需先登記，超過門檻需另簽授權。若日後改為發送或鏡像權重，或散布字幕資料集，按 PFN 現行條款另行核對。 [PFN 模型卡](https://huggingface.co/pfnet/plamo-3-translate-8b-GGUF) · [PLaMo 社群授權](https://plamo.preferredai.jp/info/plamo-community-license-en) |
| 測試素材 | Git 歷史與發行包只應包含有適當發布權限的內容。正式附範例影音、字幕或截圖前，確認來源授權和個人資料。 |
