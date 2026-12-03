# 調查記錄

2026-11-17～18 與使用者討論時整理的調查結果與決定。標示「待驗證」的項目必須在使用者實機確認後才能定案。

## 1. ICS（網際網路連線共用）

- 開啟後，內部網卡自動設為 `192.168.137.1/24`，並由 ICS 內建的 DHCP 配發位址（使用者的 QNAP 拿到 192.168.137.92 即是此情況）。
- **無法指定 MAC→IP 保留**：桌面版 Windows 沒有公開設定；網段只能改登錄檔 `HKLM\SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters` 的 `ScopeAddress`、`ScopeAddressBackup`、`StandaloneDhcpAddress`。
- **無法只關轉發、保留 DHCP**：NAT 與 DHCP 綁在一起。
- 程式化開關：COM `HNetCfg.HNetShare` → `INetSharingConfiguration::EnableSharing(0=PUBLIC / 1=PRIVATE)`、`DisableSharing()`。
- `SharedAccess` 服務不可整個停用：WSL、Defender Application Guard 等依賴它。
- 結論：ICS 只保留為「相容模式」，使用者確認效果太差，預設改用「僅管理」。

## 2. WinNAT（`New-NetNat`）

- 專業版可用；官方需求為 Windows 10 Anniversary Update 以上且已啟用 Hyper-V。WMI 類別 `MSFT_NetNat`（`root\StandardCimv2`），Rust 端可經 WMI 呼叫，不必透過 PowerShell。
- 官方文件：一台主機目前只能有一個 NAT 網路；Docker 文件與社群回報也提到 dockerd 在已有其他 NetNat 時建立預設網路會失敗。
- 使用者電腦有 Docker Desktop 與 Claude 桌面版的 workspace VM。後者會建立名為 `cowork-vm-nat` 的 NetNat（172.16.0.0/24，見 anthropics/claude-code issue #26450）。
- **待驗證**：在既有 NetNat 存在時能否再建一個不重疊的 NetNat；建立後 Docker、WSL、workspace VM 是否仍正常。先跑 `scripts/diag-network.ps1` 取得現況。
- 禁止事項：不得刪除或修改既有 NetNat；不得 `net stop winnat`（會中斷 WSL2 與 Docker 的 WSL2 後端）。

## 3. DHCP

- 參考 bluecatengineering/dora（Rust DHCP 伺服器，建構在 `dhcproto` 上）：設定分 networks／ranges／reservations，有 probation（衝突位址暫停配發）概念。
- 本專案直接相依 `dhcproto`（純 Rust 的 DHCPv4/v6 編解碼）。
- **待驗證**（M1 PoC）：綁在網卡 IP:67 的 socket 能否收到 `255.255.255.255` 的 DISCOVER；以 `IP_UNICAST_IF` 指定出口網卡送出廣播回覆是否從正確網卡出去。

## 4. 通知接收（QNAP）

- QTS 5 Notification Center 的傳送方式：Email（SMTP）、SMS（SMSC 服務）、即時通訊（由 QNAP 雲端的 Qbot 轉送）、瀏覽器與手機推播。
- 對本軟體可用的：**SMTP**（主要）。SMS 在舊版 QTS 支援自訂服務商 URL 樣板，可能可以當作 HTTP Webhook 使用，**待驗證**是否仍存在於使用者的 QTS 版本。Syslog（QuLog Center 轉送）、SNMP Trap 也**待驗證**。
- 參考 YoRyan/mailrise：SMTP → Apprise 的閘道，以收件人地址選擇轉發設定，支援 STARTTLS 與 AUTH。

## 5. 轉發通道

- 參考 caronc/apprise 的 URL 格式（`tgram://`、`mailto://`、`discord://`、`ntfy://`、`gotify://`、`pover://`、`json://` 等），讓使用者可沿用既有設定。
- LINE Notify 已停止服務，LINE 需改用 Messaging API。

## 6. NAS 狀態（QNAP）

- `python-qnapstats`：`authLogin.cgi` 登入取得 `authSid`；`management/manaRequest.cgi` 取系統健康與資訊；SMART、磁碟區、頻寬各有端點；帳號須在 admin 群組。
- Linuxfabrik `qts-disk-smart`：SMART 走 `/cgi-bin/disk/qsmart.cgi`，溫度門檻從 `manaRequest.cgi` 取得。
- Rust 的 `qnap` CLI（MIT）宣稱在 QTS 5.1.x／5.2.x 測試過，可作為欄位與相容性參考。

## 7. 加密資料庫

| 候選 | 純 Rust | 加密 | SQL | 備註 |
|---|---|---|---|---|
| Turso（`turso` crate） | 大致是（見更正） | 內建頁面加密（AEGIS-256／AES-GCM），experimental | 是（SQLite 相容） | 預覽版 0.9.0-pre.x；曾採用，已改掉 |
| **SQLite3 Multiple Ciphers**＋rusqlite | 否（SQLite C，MSVC 編譯） | ChaCha20-Poly1305 等，自帶加密、不需 OpenSSL | 是（原版 SQLite） | **2026-11-19 採用**；需修改版 libsqlite3-sys |
| redb 分支（redbx、redb-turbo） | 是 | AES-256-GCM | 否（KV） | 小型分支，維護風險 |
| rusqlite + SQLCipher | 否（SQLite＋OpenSSL） | 是，最成熟 | 是 | Windows 需 OpenSSL：另裝並散布 libcrypto DLL，或 vendored 編譯（需 Perl＋NASM） |

2026-11-18 在 Linux 實測 Turso `0.9.0-pre.5`：建立加密資料庫、寫入 1000 筆、檔案中搜尋不到明文、錯誤金鑰開啟時回報 `Decryption failed for page=1`。決定採用，並以 `nlm-store` 隔離，必要時可換引擎。

**更正（同日，Windows 實機建置後發現）**：先前「沒有 C 相依」的判斷有誤——當時只在 Linux 用 grep 檢查，漏看了。Turso 預設 features 會帶入 C 程式碼：`mimalloc`（libmimalloc-sys）、`simd`（simsimd）、`fts`（tantivy → zstd-sys），以及 `aegis` 的 C 後端。改為 `default-features = false, features = ["pure-rust-crypto"]` 後，以上都不再編譯 C；剩下 `turso_sdk_kit` 無條件的建置相依 `bindgen`（未使用）與在 Windows 呼叫 `rc.exe` 嵌入版本資源。

## 8. 介面與安裝

- cbxshell-rs（使用者的 fork）的控制中心 `cbx-manager` 是**純 Win32/GDI 自繪**，規範在 `doc/ui-design.zh-TW.md`；不是上游 README 寫的 native-windows-gui。
- 安裝程式是自寫的 `cbx-installer`（不是 NSIS），更新器用 minisign／Ed25519 簽章的 `latest.json`。本專案沿用同一套做法；差異是本軟體有 Windows 服務，安裝需要系統管理員權限。

## 9. WinNUT-Client-RS（要移植的功能）

Tauri v2 + React。Rust 端：`nut/client.rs`、`parser.rs`、`models.rs`（已移植到 `crates/nlm-nut`）；`commands.rs` 的輪詢、看門狗重連、自動關機、歷史取樣（已抽成 `shutdown.rs`、`history.rs`、`events.rs`）；`db.rs`（rusqlite，改由 `nlm-store` 取代）；`autostart.rs`；網段掃描、`LIST CMD`／`INSTCMD`、電源能力偵測（待移植）。前端的通知文字與狀態轉換邏輯已移植到 `events.rs`。

## 10. 使用者電腦實測（2026-11-18，scripts/diag-network.ps1）

- Windows 11 專業版 build 26300；Hyper-V 已啟用 → WinNAT 可用。
- **目前沒有任何 NetNat**。WSL 與 Hyper-V Default Switch 走 HNS 的 ICS 型網路（172.29.224.0/20、172.19.208.0/20），Docker Desktop 用 WSL2 後端（目前停止）。建立我們自己的 NetNat 前仍要先查 `Get-NetNat`，網段避開上述範圍與 172.16.0.0/24。
- NAS 直連網卡：**「乙太網路 2」**（Marvell AQtion 10G，ifIndex 25，MAC 1C-69-7A-00-00-CE），目前 ICS PRIVATE、192.168.137.1/24、網路類別「公用」。
- 上游網卡「乙太網路」（Intel I225-LM）是**公司網路**（10.40.2.127/19，DHCP），目前為 ICS PUBLIC。**絕不可在這張網卡跑 DHCP**；切換模式時要對 PUBLIC 與 PRIVATE 兩端都 `DisableSharing`。
- UDP 67：ICS（svchost）分別綁在 192.168.137.1:67 與 172.19.208.1:67；**GlassWire（GWCtlSrv.exe）綁 0.0.0.0:67**。ICS 在這種情況下仍能配發位址給 NAS，表示「綁特定 IP 的 socket 可與萬用綁定共存並收到 DISCOVER」，但仍需 M1 實測確認我們的 socket 也一樣。
- ICS 會把兩張網卡的 IPv4 Forwarding 打開；停用 ICS 後要確認是否恢復。
- VMware VMnet1／VMnet8、OpenVPN TAP 也存在，網卡清單需讓使用者明確選擇，不可自動猜。

## 11. QNAP QTS 4.3.3.2784

- 通知中心（Notification Center）是 QTS 4.3.5 才加入，4.3.3 仍是舊版「控制台 › 系統 › 通知」：Email（SMTP）、SMS、推播。
- 舊版 SMS 可「新增 SMS 服務商」並填 URL 樣板（QTS 4.2 文件），可用來把告警以 HTTP GET 送到本軟體 → 實作一個相容端點（樣板參數如 `@@Text@@`、`@@PhoneNumber@@`）。需在使用者 NAS 上確認欄位。
- SMTP 為主要管道；QTS 4.3.3 的 OpenSSL 版本較舊，STARTTLS 需實測能否與 rustls（僅 TLS 1.2+、AEAD 套件）交握，直連網段可先用明文 SMTP＋來源 IP 限制。
- qnapstats 測試過 4.2～4.5，NAS 狀態 API 應可用；帳號需在 admin 群組。

## 12. 資料庫改用 SQLite3 Multiple Ciphers（2026-11-19）

- 使用者詢問改用加密版 SQLite，比較後同意放寬「純 Rust」規則，唯一例外是 SQLite C 原始碼。
- 不選 SQLCipher：rusqlite（libsqlite3-sys 0.40）的 `bundled-sqlcipher` 在 Windows 一定要 OpenSSL（`OPENSSL_DIR` 或 vendored）。
- 選 SQLite3MC：加密實作內建於 amalgamation，Windows 只需 MSVC；亂數用 `RtlGenRandom`（amalgamation 以 `#pragma comment(lib, "advapi32.lib")` 自動連結）。
- 目前沒有現成的 rusqlite 整合（`sqlite3mc-src` 的反向相依只有 sqlite-wasm-rs 等），所以自行修改 libsqlite3-sys 0.40.0 的 build.rs 增加 `bundled-sqlite3mc` feature。
- Linux 實測：rusqlite 0.43、SQLite3MC 2.6.1（SQLite 3.54.0），`PRAGMA cipher` 回報 `chacha20`，明文不可見，錯誤金鑰回報 `file is not a database`。

## 13. M1 網路 PoC 實測（2026-11-21）

工具：`nlm-cli net`、`net ics-off --if 22`、`net dhcp-poc`、`net ics-restore`；以排程工作 `/ru SYSTEM` 執行 dhcp-poc。

| 項目 | 結果 |
|---|---|
| 偵測 | 未提升權限時 ICS 設定讀不到；舊版把錯誤吞掉而誤判「可以」，已改為讀不到即拒絕，並加「本網卡位址已有人聽 UDP 67」獨立檢查 |
| 停用 ICS | 成功（只關 10G 與乙太網路這一對）。**副作用：10G 被改回 DHCP 用戶端、靜態 192.168.137.1 消失；兩端轉送被關閉** |
| 綁定 192.168.137.1:67 | 一般帳戶（即使提升）→ WSAEACCES 10013（GlassWire 以 SYSTEM 綁 0.0.0.0:67，不同帳戶不可共用埠）；SYSTEM → 可獨佔綁定 |
| 收廣播 | 可以（NAS 連線恢復時送 INIT-REBOOT REQUEST） |
| 單播續約 | 可以（T1 時 ciaddr=192.168.137.92） |
| 回覆出口 | 廣播＋`IP_UNICAST_IF` 從 10G 送出，NAS 接受 |
| GlassWire 防火牆 | 開啟時 NAS 封包在 TCPIP 層被 WFP 丟棄（pktmon `INET: receive inspection`），程式無任何錯誤；關閉後正常 |
| WinNAT | `New-NetNat 192.168.137.0/24` 與 DHCP 共存；發 Router／DNS 後 NAS 可上網；不需另開轉送 |

除錯工具：`pktmon filter add -t UDP -p 67` + `pktmon start -c --comp all` + `pktmon counters --type drop`（看丟棄層級與原因）；稽核子類別 `{0CCE9225-69AE-11D9-BED3-505054503030}`（篩選平台封包捨棄，事件 5152）。
