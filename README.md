# NasLanManager

Windows 11 上管理「網路線直連 NAS」的工具：直連網段 DHCP／WinNAT、NAS 通知接收與通知中心、規則轉發（Mail、Telegram 等）、NAS 狀態檢視、UPS（NUT）監控與自動關機。純 Rust。

開發中。設計與工作守則見 [CLAUDE.md](CLAUDE.md)；其他文件在 [docs/](docs/)：調查記錄 [research](docs/research.zh-TW.md)、介面規範 [ui-design](docs/ui-design.zh-TW.md)、安全檢視 [security-review](docs/security-review.zh-TW.md)、測試計畫 [test-plan](docs/test-plan.zh-TW.md)、自動更新與簽章 [updates](docs/updates.zh-TW.md)。授權：GPL-3.0。

## 截圖

| 總覽 | 通知中心 |
|---|---|
| ![總覽：服務、直連網路、NAS 儲存區與硬碟、UPS](docs/images/overview.jpg) | ![通知中心：來自 SMTP、Syslog、SNMP 與系統的通知](docs/images/inbox.jpg) |
| **NAS 狀態** | **UPS** |
| ![NAS 狀態：韌體、運作時間、硬碟 SMART 與儲存區](docs/images/nas.jpg) | ![UPS：電量、負載、即時趨勢、事件紀錄與裝置資訊](docs/images/ups.jpg) |
| **轉發** | **網路防護** |
| ![轉發：接收來源、通道與規則](docs/images/forward.jpg) | ![網路防護：DHCP 與 ARP 的防護設定](docs/images/network-protection.jpg) |

## 開發測試（目前階段）

在專案資料夾：

```powershell
scripts\run-checks.ps1                      # fmt、clippy、test
cargo build
target\debug\nlm-service.exe --console      # 視窗 A：開發模式服務（Ctrl+C 結束）
target\debug\nlm-cli.exe --dev status       # 視窗 B
target\debug\nlm-cli.exe --dev watch        # 視窗 C：即時顯示事件
target\debug\nlm-cli.exe --dev test "測試通知" "內容"   # 需要以系統管理員開啟的視窗
target\debug\nlm-cli.exe --dev list
target\debug\nlm-manager.exe --dev          # 系統匣圖示與 Win11 通知
```

## 安裝程式

```powershell
scripts\build-installer.ps1          # 產生 dist\NasLanManager-Setup-<版本>.exe（-Debug 為除錯版）
dist\NasLanManager-Setup-0.1.0.exe   # 安裝到 %ProgramFiles%\NasLanManager（需要系統管理員）
```

| 參數 | 作用 |
|---|---|
| （無） | 確認後安裝或覆蓋安裝 |
| `--quiet` | 靜默安裝 |
| `--dir <資料夾>` | 指定安裝資料夾（必須不存在、是空的，或已安裝 NasLanManager） |
| `--update [--wait-pid <PID>]` | 就地更新（之後由自動更新使用） |
| `--uninstall [--quiet] [--purge-data]` | 解除安裝；`--purge-data` 連同 `%ProgramData%\NasLanManager` 的通知歷史、設定與金鑰一起刪除 |
