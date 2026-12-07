# OpenlySub Windows x64

OpenlySub 源自 OverlaySubs v0.9.0（`0e4a35931e53635e0ed9280f34bec75779d3cb81`），是一個開放原始碼的即時字幕專案。音訊擷取、辨識和翻譯都在本機執行。Windows 支援 WASAPI 系統音訊、麥克風及相容系統上的指定程式擷取。翻譯有可讀結果時顯示草稿，定稿逐片串流至浮窗。

目前 `app/` 已納入上游 `main` 至 `d1d09dadbcaa1baae65d6a0af94eae42e1a6d6ff` 的更新。[上游提交比較](https://github.com/sp-yduck/overlaysubs/compare/0e4a35931e53635e0ed9280f34bec75779d3cb81...d1d09dadbcaa1baae65d6a0af94eae42e1a6d6ff)

## 從這份原始碼建置

在 Windows x64 的 Visual Studio x64 開發環境中使用 PowerShell 7。準備 Git、CMake、Ninja、rustup、libclang，將 `VULKAN_SDK` 指向 Vulkan SDK 1.4.313.2。建置目錄和 `CARGO_HOME` 建議用短路徑。

在專案根目錄執行下列指令。Windows x64 workflow 也採用本機來源封裝路徑。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$commit = '0e4a35931e53635e0ed9280f34bec75779d3cb81'
$archive = Join-Path $env:TEMP 'openlysub-source.tgz'
tar.exe -czf $archive -s "|^app|openlysub-$commit|" app
$digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
./build/windows-mvp.ps1 -WorkRoot C:\jm -OutputDirectory ./dist -SourceArchive $archive -SourceArchiveSha256 $digest
```

腳本使用 Rust 1.99.0 與鎖定的 Cargo 依賴，執行核心及 App 測試後輸出 standalone ZIP、SHA-256 及封包內的 `BUILD-INFO.txt`。ZIP 內含 Vulkan 相依元件、Haas-ja runtime、選用的說話者模型及授權資訊。省略來源封存參數可重建上游基準。

## 啟動與設定

1. 完整解壓縮 ZIP，確認安裝 Edge WebView2 Runtime 與 Visual C++ x64 Runtime，結束其他正在執行的 OpenlySub 或舊版 Jiyusub，再開啟 `openlysub.exe`。首次啟動會從舊設定目錄匯入設定與條款紀錄，並沿用已下載的模型。新版設定使用 `io.github.openlysub`。
2. 首次使用依畫面接受使用條款。在「準備模型」選擇並下載辨識模型。預設為 Whisper Large V3 Turbo F16，也可依素材手動改用 Turbo Q8_0 或日文 Haas-ja v1.0 F16／Q8_0。日文轉繁中的 5070 驗收搭配 PLaMo 3 Translate 8B Q4_K_M。其餘本機 PLaMo 選項及權重資訊見[模型清單](app/models.json)。
3. ASR 與翻譯選單各有「自訂網路 API（預留）」。選取時會顯示尚未開放並恢復原本的本機模型選擇。完成模型下載後可離線擷取、辨識與翻譯。
4. 到「翻譯」選音訊來源、字幕語言和語音斷句。VAD 支援原始預設、自訂及動畫對白、快速對話、戰鬥與強音效三個情境，變更於下次開始翻譯時套用。進階設定的依說話者著色預設關閉。
5. 開始翻譯後可從浮窗調整顯示、行數與滑鼠穿透。停止後可再開始新的場次。從另一個資料夾啟動第二份 App 時會出現單一實例提示。
6. 若要回聽，開始前勾選「下一場次在記憶體保留回聽音訊」。停止後開啟歷史頁的校對畫面。「回聽」播放該列的音訊，「連同前後文播放」另外播放同場原音前後各最多五秒。「清除回聽音訊」會保留字幕。

[App 開發與平台說明](app/README.md) · [第三方授權](app/THIRD_PARTY_NOTICES.md)
