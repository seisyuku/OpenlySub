# OpenlySub

> [!TIP]
> **[下載 OpenlySub 最新 Windows x64 版本](https://github.com/seisyuku/OpenlySub/releases/latest)**
>
> **[Windows 使用指南與常見問題](docs/FAQ.md)**
>
> 第一次使用？從[下載與啟動](docs/FAQ.md#下載與啟動)開始。遇到問題可直接查看[沒有字幕](docs/FAQ.md#檢查音訊來源)、[字幕延遲](docs/FAQ.md#改善處理速度)或[斷句調整](docs/FAQ.md#調整語音斷句)。

OpenlySub 源自 OverlaySubs v0.9.0（`0e4a35931e53635e0ed9280f34bec75779d3cb81`），是一個開放原始碼的即時字幕專案。音訊擷取、辨識和翻譯都在本機執行。Windows 支援 WASAPI 系統音訊、麥克風及相容系統上的指定程式擷取。繁中草稿會續接既有字幕，定稿完成後一次替換。

目前提供 Windows x64 的來源建置流程。`app/` 是 Rust／Tauri 應用程式，`build/windows-mvp.ps1` 建立可解壓直接執行的 ZIP。本倉庫保留 OverlaySubs 的 Git 歷史及授權，`app/` 已納入上游 `main` 至 `d1d09dadbcaa1baae65d6a0af94eae42e1a6d6ff` 的更新。[上游提交比較](https://github.com/sp-yduck/overlaysubs/compare/0e4a35931e53635e0ed9280f34bec75779d3cb81...d1d09dadbcaa1baae65d6a0af94eae42e1a6d6ff)

## 從這份原始碼建置

在 Windows x64 的 Visual Studio x64 開發環境中使用 PowerShell 7。準備 Git、CMake、Ninja、rustup、libclang，將 `VULKAN_SDK` 指向 Vulkan SDK 1.4.313.2。建置目錄和 `CARGO_HOME` 建議用短路徑。

在專案根目錄執行下列指令。封存來源取自目前的 Git 提交。GitHub Actions 的「OpenlySub Windows x64」可手動觸發，輸出 ZIP 與校驗檔作為建置產物。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$commit = git rev-parse HEAD
$archive = Join-Path $env:TEMP 'openlysub-source.tgz'
git archive --format=tar.gz --prefix="openlysub-$commit/" --output=$archive "${commit}:app"
$digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
./build/windows-mvp.ps1 -WorkRoot C:\jm -OutputDirectory ./dist -SourceArchive $archive -SourceArchiveSha256 $digest -SourceCommit $commit
```

腳本使用 Rust 1.99.0 與鎖定的 Cargo 依賴，執行核心及 App 測試後輸出 ZIP、`SHA256SUMS.txt` 和封包內的 `BUILD-INFO.txt`。建置需要連線取得鎖定的相依套件、Haas-ja 使用的 `speech.cpp` runtime 及選用的說話者模型。`BUILD-INFO.txt` 記下來源提交和封存檔 SHA-256。省略來源封存參數可重建上游基準。

## 啟動與設定

1. 以 `Get-FileHash -Algorithm SHA256` 核對 ZIP 和 `SHA256SUMS.txt`，再完整解壓縮。確認安裝 Edge WebView2 Runtime 與 Visual C++ x64 Runtime，結束其他正在執行的 OpenlySub 或舊版 Jiyusub，從解壓後的資料夾開啟 `openlysub.exe`。首次啟動會從舊設定目錄匯入設定與條款紀錄，並沿用已下載的模型。新版設定使用 `io.github.openlysub`。
2. 首次使用依畫面接受使用條款。在「準備模型」選擇並下載辨識模型。預設為 Whisper Large V3 Turbo F16，也可依素材手動改用 Turbo Q8_0 或日文 Haas-ja v1.0 F16／Q8_0。日文轉繁中的 5070 驗收搭配 PLaMo 3 Translate 8B Q4_K_M。其餘本機 PLaMo 選項及權重資訊見[模型清單](app/models.json)。
3. 完成模型下載後可離線擷取、辨識與翻譯。啟用 Vulkan GPU 加速時，Whisper 優先使用獨立顯卡。
4. 到「翻譯」選音訊來源、字幕語言和語音斷句。VAD 支援原始預設、自訂及動畫對白、快速對話、戰鬥與強音效三個情境，變更於下次開始翻譯時套用。進階設定的依說話者著色預設關閉。
5. 開始翻譯後可從浮窗調整顯示、行數與滑鼠穿透。停止後可再開始新的場次。從另一個資料夾啟動第二份 App 時會出現單一實例提示。
6. 若要回聽，開始前勾選「下一場次在記憶體保留回聽音訊」。停止後開啟歷史頁的校對畫面。「回聽」播放該列的音訊，「連同前後文播放」另外播放同場原音前後各最多五秒。「清除回聽音訊」會保留字幕。

## 授權

應用程式原始碼採用既有的 MIT 授權。程式庫、模型與使用條款各有適用文件，包含 PLaMo 3 Translate 的獨立模型授權。Windows 發行包建置會一併附上應用程式及隨附元件的授權資訊。[MIT 授權](LICENSE) · [第三方授權](app/THIRD_PARTY_NOTICES.md) · [公開發布前置檢查](docs/release-preflight.md)

[App 開發與平台說明](app/README.md)
