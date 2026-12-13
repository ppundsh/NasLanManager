# NasLanManager

Windows 11 上管理「網路線直連 NAS」的工具：直連網段 DHCP／WinNAT、NAS 通知接收與通知中心、規則轉發（Mail、Telegram 等）、NAS 狀態檢視、UPS（NUT）監控與自動關機。純 Rust。

授權：GPL-3.0-or-later（見 [LICENSE](LICENSE)）。

## 截圖

| 總覽 | 通知中心 |
|---|---|
| ![總覽：服務、直連網路、NAS 儲存區與硬碟、UPS](docs/images/overview.jpg) | ![通知中心：來自 SMTP、Syslog、SNMP 與系統的通知](docs/images/inbox.jpg) |
| **NAS 狀態** | **UPS** |
| ![NAS 狀態：韌體、運作時間、硬碟 SMART 與儲存區](docs/images/nas.jpg) | ![UPS：電量、負載、即時趨勢、事件紀錄與裝置資訊](docs/images/ups.jpg) |
| **轉發** | **網路防護** |
| ![轉發：接收來源、通道與規則](docs/images/forward.jpg) | ![網路防護：DHCP 與 ARP 的防護設定](docs/images/network-protection.jpg) |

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
