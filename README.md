# NasLanManager

Windows 11 上管理「網路線直連 NAS」的工具：直連網段 DHCP／WinNAT、NAS 通知接收與通知中心、規則轉發（Mail、Telegram 等）、NAS 狀態檢視、UPS（NUT）監控與自動關機。純 Rust。

授權：GPL-3.0-or-later（見 [LICENSE](LICENSE)）。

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
