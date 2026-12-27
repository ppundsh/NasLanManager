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

## 安裝

1. 從 [Releases](https://github.com/ppundsh/NasLanManager/releases/latest) 下載 `naslanmanager-<版本>-windows-x64-setup.exe`。
2. 執行安裝程式。安裝到 `%ProgramFiles%\NasLanManager`，需要系統管理員權限。
3. 從系統匣圖示開啟控制中心，在「直連網路」選擇連接 NAS 的網卡與模式。

適用於 64 位元（x64）的 Windows 11。

| 安裝程式參數 | 作用 |
|---|---|
| （無） | 確認後安裝或覆蓋安裝 |
| `--quiet` | 靜默安裝 |
| `--dir <資料夾>` | 指定安裝資料夾（必須不存在、是空的，或已安裝 NasLanManager） |
| `--uninstall [--quiet] [--purge-data]` | 解除安裝；`--purge-data` 連同 `%ProgramData%\NasLanManager` 的通知歷史、設定與金鑰一起刪除 |

## 更新

「關於」頁可以檢查並安裝新版本。安裝前會驗證下載檔案的簽章與維護者的核准，任一項不符就不安裝。

## 從原始碼建置

需要 Rust（`x86_64-pc-windows-msvc`）與 Visual Studio 的 C++ 建置工具。

```powershell
cargo test --workspace
scripts\build-installer.ps1    # 產生 dist\NasLanManager-Setup-<版本>-x64.exe
```
