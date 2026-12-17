# CLAUDE.md — NasLanManager

給在此專案工作的 Claude（與人類協作者）的工作守則。開始任何修改前先讀完本檔；設計細節與調查結果在 `docs/`。

## 1. 專案是什麼

一台 Windows 11 PC 以網路線直連 NAS（目前為 QNAP，NAS 端 IP 192.168.137.92）。本軟體在 PC 上提供：

1. **直連網段管理**：只對使用者選定的網卡提供 DHCP（MAC 白名單、範圍、固定 IP）；可選擇用 WinNAT 讓 NAS 經由 PC 上網。
2. **通知接收**：SMTP、Syslog、SNMP Trap、Webhook（含 ntfy／Gotify 相容端點）等 NAS 常用協定。
3. **通知中心**：全部存檔；檢視、搜尋、已讀／未讀、釘選、刪除；已讀→封存→刪除的保留機制。
4. **通知轉發**：依規則決定「只存檔／Win11 通知／轉發到哪些通道（Mail、Telegram、Discord、ntfy…）」，不是每則都轉。
5. **NAS 狀態**：登入 NAS 讀取錯誤訊息、硬碟數量／容量、SMART 檢測結果、溫度等（唯讀）。
6. **UPS（NUT）**：完整移植 [WinNUT-Client-RS](https://github.com/ppundsh/WinNUT-Client-RS) 的功能；介面不沿用它（它是 Tauri/React），改用本專案的介面。

## 2. 硬性規則

- **純 Rust**：本專案程式碼全部用 Rust。不得引入需要 C 編譯器、cmake、bindgen、OpenSSL 或外部 DLL 的相依（例如 openssl-sys、aws-lc-rs、mimalloc）。TLS 用 rustls（`ring` provider）。
  - **唯一例外（使用者 2026-11-19 同意）**：資料庫使用 SQLite3 Multiple Ciphers 的 C amalgamation，由 MSVC 經 `cc` 編譯（`vendor/libsqlite3-sys`）。
  - 新增相依前必須以 **Windows 目標**檢查：`cargo tree -i cc --target x86_64-pc-windows-msvc` 只能出現 `libsqlite3-sys`；`cargo tree -i bindgen --target x86_64-pc-windows-msvc` 必須沒有結果。只看 Linux 會漏掉 Windows 專用的建置相依。
- **授權**：GPL-3.0-or-later（為了沿用 cbxshell-rs 的介面程式碼）。從 WinNUT-Client-RS 移植的檔案保留其 MIT 版權聲明（見 `crates/nlm-nut/LICENSE-MIT`）。
- **介面對齊 Tor Control Panel RS**（使用者 2026-12-17 決定，取代先前的 CBXShell-RS 規範）：視覺與互動的數值（色彩 token、字級、圓角、間距、動畫曲線、控制項、版面）一律依照 Tor Control Panel RS 的 `docs/ui-design.zh-TW.md`；實作仍是純 Win32/GDI 自繪（`nlm-fluent`），對應方式與本專案補充寫在 `docs/ui-design.zh-TW.md`。不得改用 Tauri、WebView、egui、Slint、native-windows-gui。
- **安裝與更新對齊 CBXShell-RS**：自寫 Rust 安裝程式（如 `cbx-installer`），minisign／Ed25519 簽章的 `latest.json` 更新流程（見 cbxshell-rs `doc/updates.zh-TW.md`）。差異：本軟體含 Windows 服務，**安裝需要系統管理員權限**，裝在 `%ProgramFiles%\NasLanManager`。不上 Microsoft Store。
- **語言**：介面提供繁體中文與英文（沿用 cbx-manager 的 `tr(zh, en)` 模式）；文件以 `*.zh-TW.md` 為主，必要時附 `*.md` 英文版；程式碼註解用英文。
- **不碰別人的網路設定**：只修改使用者在 GUI 中選定的那一張網卡。絕不刪除或修改不是本軟體建立的 NetNat、vSwitch、ICS 設定、防火牆規則。本軟體建立的物件一律以 `NasLanManager` 為名稱前綴，解除安裝時只清除這些。
- **絕不停用 `SharedAccess`（ICS）服務本身**：WSL、Docker、Windows 熱點、Defender Application Guard 依賴它。要關 ICS 只對個別連線呼叫 `INetSharingConfiguration::DisableSharing`。
- **同一張網卡同一時間只能有一個 DHCP 伺服器**：啟用本軟體 DHCP 前必須確認該網卡沒有被 ICS 共用，且先送探測確認網段上沒有其他 DHCP 回應。
- **改動網路設定前先問人**：任何會改變 NIC IP、路由、NAT、防火牆語意的設計變更，先在對話中跟使用者討論再實作。
- **不做破壞性操作**：不得在使用者的資料夾執行 `rm -rf`、`git reset --hard`、`git push --force`；不得自動 commit，除非使用者要求。

## 3. 執行架構

| 程序 | 執行身分 | 職責 |
|---|---|---|
| `nlm-service.exe`（Windows 服務 `NasLanManager`） | LocalSystem，開機自動啟動 | DHCP、WinNAT、各接收器、規則與轉發、通知中心資料庫、NAS 狀態輪詢、NUT 監控與自動關機 |
| `nlm-manager.exe` | 登入使用者，開機自動啟動到系統匣 | 系統匣圖示、Win11 Toast、主視窗（控制中心）。不直接碰網路設定，全部經 IPC 請服務執行 |
| `nlm-installer.exe` | 系統管理員 | 安裝／就地更新／解除安裝、註冊服務、建立帶 AUMID 的開始功能表捷徑 |
| `nlm-cli.exe` | 任意 | 診斷與腳本用（狀態、測試通知、匯出） |

- **IPC**：named pipe `\\.\pipe\NasLanManager`，訊息為長度前綴的 JSON。ACL：SYSTEM 完整、互動式使用者可讀與送出「非特權」請求；會改變網路／服務設定的請求要求呼叫端屬於 Administrators（服務以 `GetNamedPipeClientProcessId` + token 檢查）。
- **Toast**：服務在 session 0 不能顯示通知，一律交給 `nlm-manager`。manager 未執行時通知只存檔與轉發，下次啟動時顯示未讀數。
- **自動關機（NUT）**：倒數與執行在服務中進行（LocalSystem 有關機權限）；manager 顯示倒數 Toast 與「取消」按鈕，透過 IPC 取消。

### 開發模式

- `nlm-service --console`：前景執行，資料在 `%LOCALAPPDATA%\NasLanManager-dev`，pipe 名稱 `\\.\pipe\NasLanManager-dev`，金鑰以目前使用者的 DPAPI 保護。與正式服務完全分開，可同時存在。
- `nlm-service --install` / `--uninstall`：開發用的服務註冊（需系統管理員）；正式版由安裝程式處理。
- 安裝程式：`scripts\build-installer.ps1 [-Debug]` 先建置三個程式，再建置內嵌它們的 `nlm-installer`，輸出 `dist\NasLanManager-Setup-<版本>.exe`。直接 `cargo build` 時 payload 為空（警告），這種安裝程式拒絕安裝。
  - 安裝：停止服務、關閉本工作階段的系統匣程式 → 建立資料夾並設 DACL（`plan::INSTALL_DIR_SDDL`：SYSTEM／Administrators 完全控制、Users 讀取與執行；服務以 LocalSystem 從這裡執行，資料夾絕不可讓一般使用者寫入）→ 解出檔案（使用中的檔案改名 `*.old`，重開機刪除）→ 複製自身為 `uninstall.exe` → 建立或更新服務（路徑加引號、自動啟動、失敗自動重啟）並啟動 → 全體使用者開始功能表捷徑（含 AUMID `NasLanManager.Manager`）、HKLM Run、HKLM 解除安裝項目 → 透過 explorer.exe 以一般權限開啟系統匣程式。
  - `--dir` 只接受不存在、空的或已有 NasLanManager 的資料夾（因為會改權限）。
  - 解除安裝：從 %TEMP% 的副本繼續（才能刪資料夾）→ 移除服務、捷徑、登錄項目、只刪 `plan::KNOWN_FILES` 列出的檔案。`%ProgramData%\NasLanManager`（歷史、設定、金鑰）預設保留，詢問（預設「否」）或 `--purge-data` 才刪。M2 起需先請服務清除它建立的網路物件。
  - `wincheck.sh` 也檢查安裝程式與 `nlm-netcfg` 的 Win32 程式碼。
- 程式圖示：`assets/app.ico`（由 `scripts/make-icon.py` 以 Pillow 產生並提交；藍色圓角底、白色 NAS 與網路線，16／20 px 省略細節）。`build_res.rs`（工作區根目錄）在建置時以 Rust 產生 `.res`（圖示群組 1）交給 MSVC 連結器，不需要 rc.exe；輸出已與 llvm-rc 逐位元組比對（只差語言欄位：我們用中立）。四個 exe 都嵌入；系統匣與 Fluent 視窗類別用 `nlm_fluent::win::app_icon()` 載入。
- `nlm-cli [--dev] status|list|show|read|pin|archive|delete|read-all|retention|test|config|watch`。
- IPC 權限：連線時檢查對方程序是否為提升權限（`TokenElevation`）；`SetConfig`、`Inject` 需要提升權限，其他（讀取與管理通知）一般使用者即可。`SetRetention` 只改保留機制，一般使用者也可以（他們本來就能封存與刪除通知），服務端一律以 `RetentionPolicy::sanitized()` 限制範圍；網路相關設定永遠只走 `SetConfig`。

## 4. Workspace 結構

```
NasLanManager/
├─ CLAUDE.md
├─ Cargo.toml                 workspace
├─ crates/
│  ├─ nlm-core       平台無關：設定、通知事件模型、錯誤型別          (已建立)
│  ├─ nlm-store      加密資料庫（SQLite3MC＋rusqlite）：通知中心、NUT 歷史、租約 (已建立)
│  ├─ nlm-nut        NUT 客戶端與監控，移植自 WinNUT-Client-RS         (已建立)
│  ├─ nlm-dhcp       DHCP 位址池與訊息處理（dhcproto），不含 socket    (已建立)
│  ├─ nlm-netcfg     [windows] 網卡、靜態 IP、防火牆、WinNAT、ICS（M1 起：唯讀偵測）
│  ├─ nlm-smtp       SMTP 工作階段與郵件→通知轉換（mail-parser），不含 socket (已建立，M3)
│  ├─ nlm-ingest     SNMP Trap / Webhook 接收器（Syslog 在 nlm-service/syslog.rs） (M4)
│  ├─ nlm-router     規則引擎、去重、限流、彙整、靜音時段               (M4)
│  ├─ nlm-notify     轉發通道（Apprise 風格 URL）                      (M5)
│  ├─ (NAS 狀態)     QNAP 介面卡在 nlm-service/src/nas.rs，型別在 nlm-core::nas (M6)
│  ├─ nlm-ipc        IPC 協定與 named pipe 傳輸                        (已建立)
│  ├─ nlm-fluent     Fluent 介面元件庫（見下方「介面架構」）           (已建立：畫布、主題、動畫、導覽列、卡片、按鈕、Win32 宿主)
│  ├─ nlm-service    [bin] Windows 服務（app 核心平台無關、可測試）    (已建立：通知中心＋IPC)
│  ├─ nlm-manager    [bin] 系統匣＋控制中心                            (已建立：系統匣、Toast、控制中心骨架)
│  ├─ nlm-installer  [bin] 安裝程式                                    (M0)
│  └─ nlm-cli        [bin] 診斷與腳本用 CLI                            (已建立)
├─ vendor/libsqlite3-sys      修改版，編譯 SQLite3MC（見 vendor/README.zh-TW.md）
├─ docs/                      設計與調查（zh-TW）
└─ scripts/                   PowerShell 輔助（diag-network.ps1、run-checks.ps1）
```

**分層原則**：協定解析、位址分配、規則判斷、資料庫等邏輯放在平台無關的 crate，可以在任何平台 `cargo test`；Windows API 只出現在 `nlm-netcfg`、`nlm-fluent`、`nlm-service`、`nlm-manager`、`nlm-installer`，以及其他 crate 中 `#[cfg(windows)]` 的薄層。

### 介面架構（nlm-fluent）

- 數值與行為以 Tor Control Panel RS 的 `docs/ui-design.zh-TW.md` 為準（色彩 token、字級、圓角、彈簧與 ease-in-out 動畫、全域按下遮罩、放開才觸發）；本專案的對應表與補充見 `docs/ui-design.zh-TW.md` §0。
- **一個畫面＝一份 display list**（`frame::Frame`：依序的形狀與文字操作）。形狀由平台無關的 `canvas::Canvas`（預乘 alpha、SDF 反鋸齒）畫進 32-bit DIB；文字由 Windows 端用 `DrawThemeTextEx(DTT_COMPOSITED)` 畫在同一張 DIB 上，所以在 Mica 上 alpha 也正確。
- 版面、繪製與滑鼠處理寫成平台無關的程式（例如 `nlm-manager/src/ui.rs`），在 Linux 也能測試；`nlm_fluent::win` 只負責視窗、標題列、Mica、字型、DPI、計時器。
- 視窗狀態在 UI 執行緒的 thread-local 中，以 `try_borrow_mut` 存取：視窗程序被重入時不得 panic（extern "system" 中 panic 會直接結束程式）。會送回訊息的 DWM／視窗呼叫要放在借用之外。
- 其他執行緒只能用 `nlm_fluent::win::wake(hwnd)` 通知視窗，由 `App::poll` 在 UI 執行緒取資料。

## 5. 網路模式（已與使用者確認）

| 模式 | 說明 | 預設 |
|---|---|---|
| **僅管理** | 本軟體 DHCP；不發 Router／DNS option；NAS 不能經 PC 上網 | ✅ 預設 |
| **僅管理＋WinNAT** | 開關開啟時建立 `NetNat`（名稱 `NasLanManager`），並開始發 Router／DNS option；關閉時移除 | 開關 |
| **ICS（相容模式）** | 交給 Windows ICS（NAT＋DHCP）；本軟體只負責開關、改網段（`SharedAccess\Parameters\ScopeAddress`）、顯示狀態；不能做 MAC 保留 | 可切換，不推薦 |

- 使用者目前是 Windows 11 專業版，正在用 ICS。切換到「僅管理」時要先對該連線 `DisableSharing`，再設定靜態 IP。
- **WinNAT 相容性未確認**：官方文件寫「一台主機只能有一個 NAT 網路」，而使用者電腦上有 Docker Desktop 與 Claude 桌面版的 workspace VM（後者會建立 `cowork-vm-nat` NetNat）。M1 必須先在使用者電腦跑 `scripts/diag-network.ps1`，並實測能否在既有 NetNat 存在時建立第二個不重疊的 NetNat。若不行，WinNAT 開關要顯示原因並停用，**不得**去改或刪除既有的 NetNat。
- DHCP socket：綁「選定網卡 IP:67」，`SO_EXCLUSIVEADDRUSE`；回覆用廣播並以 `IP_UNICAST_IF` 指定出口網卡。這兩點（綁特定 IP 能否收到 `255.255.255.255` 的 DISCOVER、出口網卡是否正確）是 M1 PoC 的驗收項目。
- 防火牆規則限定在該網卡的本機位址，名稱前綴 `NasLanManager`。
- 使用者實機（見 docs/research.zh-TW.md §10）：NAS 網卡是「乙太網路 2」；「乙太網路」是公司網路，**任何情況下都不得在有預設閘道或由 DHCP 取得位址的網卡上啟動 DHCP 伺服器**。GlassWire 佔用 0.0.0.0:67，綁定失敗時要在 GUI 顯示佔用的程序名稱。
- 網卡斷線重連：用 `NotifyIpInterfaceChange` / `NotifyUnicastIpAddressChange` 重新綁定。

## 6. 通知中心與轉發

- **資料模型**（`nlm-core::notification`）：`id`、`received_at`、`source`（smtp/syslog/snmp/webhook/nut/nas/system）、`origin`（傳送端 IP 或主機名）、`severity`（debug/info/notice/warning/error/critical）、`title`、`body`、`tags`、`raw`（原始內容，大小上限）、`state`（inbox/archived）、`read`、`pinned`、`dedupe_key`。
- **保留機制**（使用者可設定）：已讀 N 天後封存；封存 M 天後刪除；總筆數上限（超過時刪最舊的已封存）；釘選的永不自動處理；可匯出 JSON／CSV。
- **規則**：條件（來源、嚴重度下限、關鍵字／正規式、時段）→ 動作（存檔一定執行；Toast 是／否；轉發通道清單；彙整成摘要每 N 分鐘一次）。另有全域去重與限流。
- **轉發通道設定**採 Apprise 風格 URL（`tgram://`、`mailto://`、`discord://`、`ntfy://`、`gotify://`、`pover://`、`json://`），方便使用者從既有設定搬過來；密碼與 token 存在加密資料庫，不寫入設定檔。

## 7. 資料庫與機密

- 引擎：**SQLite3 Multiple Ciphers**（SQLite 3.54 加頁面加密，cipher 固定為 `chacha20`，即 ChaCha20-Poly1305），透過 **rusqlite**（與 WinNUT-Client-RS 相同）。rusqlite 的 `libsqlite3-sys` 尚未內建 SQLite3MC，所以用 `[patch.crates-io]` 換成 `vendor/libsqlite3-sys`（約 10 行修改，標註 `NLM PATCH`，升級方式見 `vendor/README.zh-TW.md`）。原始碼來自 `sqlite3mc-src` 套件（官方 amalgamation，核對 Sigstore 簽章）。
- 已實測（Linux）：檔案與 WAL 中都搜尋不到明文；錯誤金鑰回報 `NotADatabase`，對應 `StoreError::Decrypt`。連線設定：WAL、`synchronous=NORMAL`、`secure_delete=ON`、busy timeout 5 秒。
- `nlm-store` 的 API 是同步的；服務以 `std::sync::Mutex<Store>` 保存，**不可在持有 guard 時 `.await`**（std 的 guard 是 `!Send`，放進 spawned task 時編譯器會擋）。
- 2026-11-18～19 曾使用 Turso（純 Rust，但加密為實驗性、套件為預覽版，且預設 features 會帶入 C 程式碼），已改掉；經過見 `docs/research.zh-TW.md` §7。
- 金鑰：首次啟動產生 32 bytes 隨機金鑰，以 DPAPI（`CryptProtectData`，**服務帳戶 LocalSystem 的使用者範圍**，不加 `CRYPTPROTECT_LOCAL_MACHINE`，否則本機任何帳戶都能解開）＋額外 entropy 保護後存在 `%ProgramData%\NasLanManager\db.key`。服務第一次啟動時以 SDDL `D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)` 建立資料夾（只給 SYSTEM 與 Administrators）。資料庫檔 `%ProgramData%\NasLanManager\nlm.db`，設定檔 `config.json`，日誌 `logs\service.log`。
- 資料庫只有服務能開；manager 一律經 IPC 讀取。

## 8. NAS 狀態（QNAP 優先）

- 參考 `python-qnapstats` 與 `qnap`（Rust CLI，MIT）的端點：`/cgi-bin/authLogin.cgi` 登入取得 `authSid`；`/cgi-bin/management/manaRequest.cgi?subfunc=sysinfo` 系統與溫度；`/cgi-bin/disk/qsmart.cgi` SMART；磁碟區資訊。帳號必須在 admin 群組（qnapstats 的限制）。
- 只做唯讀查詢；帳密加密存放；輪詢間隔預設 10 分鐘、可調；狀態變化（例如 SMART 由 Good 變 Warning）轉成通知事件進入通知中心。
- 介面卡以 trait 抽象（`NasAdapter`），日後可加 Synology DSM API 或 SNMP。

## 9. NUT（移植 WinNUT-Client-RS）

需完整保留的功能：連線測試（含 `LOGIN` 驗證帳密）、列出伺服器上的 UPS、`LIST CMD`／`INSTCMD` 遠端指令、背景輪詢與斷線重連（2 秒逾時）、自動關機／休眠／睡眠（電量或剩餘時間門檻＋倒數、可取消、電力恢復自動取消）、電源能力偵測、歷史記錄策略（狀態變化、電壓變化速率 > 0.5 V/s、負載變化 > 5%、電量變化 > 2%、每 10 分鐘心跳；保留 365 天）、歷史統計（最小／最大／平均、停電次數）、網段掃描找 NUT 伺服器、狀態變化通知（市電中斷、恢復、低電量）。

差異：輪詢與關機邏輯搬到服務；歷史改存 `nlm-store`；設定改由本專案設定檔管理；UPS 事件同時進入通知中心與轉發規則。

## 10. 開發與檢查

- 目標平台 `x86_64-pc-windows-msvc`（之後加 `aarch64-pc-windows-msvc`）。
- 每次修改後執行 `scripts\run-checks.ps1`：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
- 平台無關 crate 在 Linux 也必須能 `cargo test`（雲端環境用它驗證）。
- 雲端（Linux）環境沒有 Windows 版標準函式庫，Windows 介面程式碼用 `scripts/wincheck.sh` 做型別與 clippy 檢查：它把 windows-rs 複製一份、打開 `cfg(windows)`，再以 `#[path]` 引入 `nlm-fluent/src/win.rs` 與 `nlm-manager` 的全部模組（`nlm-ipc` 的 pipe 以同簽章的替身代替）。features 直接讀 workspace 的設定，所以漏開 feature 也會被抓到。服務、named pipe、CLI 不在檢查範圍內，仍須在 Windows 建置。**交給使用者前必須先跑過它。**
- 網路相關功能需要在使用者實機驗證；在對話中說清楚哪些已實測、哪些尚未。

## 11. 里程碑

- **M0**：workspace、`nlm-core`／`nlm-store`／`nlm-nut`／`nlm-dhcp`（位址池＋訊息處理）已完成；`nlm-ipc`、`nlm-service`（通知中心、named pipe、DPAPI 金鑰、保留機制排程）、`nlm-cli` 已完成，`cargo test --workspace` 155 項通過（Linux）；Windows 已實機建置並通過測試（Turso 版），SQLite3MC 版待 Windows 驗證。`nlm-manager` 系統匣與 Toast 已完成（待 Windows 驗證；AUMID 以 HKCU\Software\Classes\AppUserModelId 註冊，安裝程式日後再加開始功能表捷徑）。`nlm-fluent` 與控制中心骨架已在 Windows 驗證（2026-11-21）。通知中心頁已在 Windows 驗證（2026-11-21）。設定頁的通知保留已在 Windows 驗證（2026-11-21）。`nlm-installer` 骨架（訊息方塊確認，圖形精靈待做）已在 Windows 驗證（2026-11-21：安裝、通知、解除安裝）。
- **M1**：網路 PoC：DHCP 廣播收發、IP_UNICAST_IF、WinNAT 與 Docker／workspace VM 共存、ICS 偵測與停用單一連線。**2026-11-21 實測通過**；NetNat 存在時 WSL 可上網；ICS 已還原，Docker（WSL2 後端）還原後正常，與 NetNat 同時存在的情況留待 M2 再測；VMware 未測。
  - **A 唯讀偵測**（不改任何設定）：`nlm-core::net`（型別、`dhcp_blockers()` 判斷規則）＋ `nlm-netcfg::probe()`（IP Helper：網卡／IPv4／閘道／DHCP 用戶端／轉送、鄰居表、UDP 67 佔用者；HNetCfg：ICS 角色；WMI `ROOT\StandardCimv2` `MSFT_NetNat`）＋ `nlm-cli net [--json]`。已完成，待 Windows 驗證。
  - 2026-11-21 首次實測：未提升權限時 ICS 設定讀不到，舊版把錯誤吞掉，NAS 網卡被誤判為「可以」。已修正：讀不到 ICS 一律判「未知」而拒絕（`Ineligible::IcsUnknown`），另加獨立檢查：網卡自身位址的 UDP 67 有別的程式就拒絕（`OtherDhcpServer`，萬用位址 0.0.0.0 不算）。**偵測失敗絕不可當成「沒有」。**
  - 使用者實機（2026-11-21）：NAS 網卡改名「10G」（ifIndex 22），NAS MAC `00-08-9B-12-34-56`（QNAP）、192.168.137.92；Hyper-V Default Switch（172.21.224.1）也由同一個 ICS 程序（svchost）配發位址，不可動它。
  - **B 實際切換**（使用者 2026-11-21 同意）：`nlm-cli net ics-off --if <idx>`（先備份到 `%ProgramData%\NasLanManager\ics-backup.json`，只關該網卡的 PRIVATE 與 PUBLIC；還有其他 PRIVATE 連線就拒絕）、`net ics-restore`、`net dhcp-poc --if <idx> --reserve <mac>=<ip> [--router] [--dns] [--lease]`（只服務保留的 MAC、記錄每個封包、斷線自動重新綁定）。防火牆規則與 NetNat 這一步由使用者以 PowerShell 手動建立／移除（名稱前綴 NasLanManager），M2 再自動化。
  - 實測結果（2026-11-21）：① 停用 ICS 後 Windows 把 PRIVATE 網卡改回「自動取得 IP」並移除 192.168.137.1 → M2 切換模式時必須自己設靜態 IP（並關掉該網卡的 DHCP 用戶端）；ICS 也會關掉兩端的 IPv4 轉送。② UDP 67 已被 GlassWire（SYSTEM）綁在 0.0.0.0 時，以一般使用者帳戶（即使提升權限）綁定 192.168.137.1:67 會得到 WSAEACCES 10013，不論是否獨佔：Windows 不允許不同帳戶綁同一個埠。以 SYSTEM 執行（排程工作 `/ru SYSTEM`）則可獨佔綁定成功 → **DHCP 只能在服務（LocalSystem）內執行**，GUI／CLI 不可自己開 DHCP socket；`dhcp_socket()` 保留「獨佔失敗才改一般綁定」的退路。 ③ **GlassWire 防火牆開啟時，NAS 的廣播在 TCPIP 層被 WFP 丟棄**（pktmon：`INET: receive inspection`），程式完全收不到、也沒有錯誤；關閉後立即正常。→ 服務要偵測「網卡上一段時間都沒收到任何 DHCP 封包」並在 GUI 提示：第三方防火牆可能攔截，請把 nlm-service 加入允許清單。④ 以 SYSTEM 執行、GlassWire 防火牆關閉時全部成功：綁特定 IP 能收到 `255.255.255.255:67` 廣播（NAS 連線恢復時送 INIT-REBOOT 的 REQUEST，不是 DISCOVER）、T1 時的單播續約（ciaddr）也收得到、廣播回覆經 `IP_UNICAST_IF` 從正確網卡送出；拔插網路線後原 socket 仍可用。⑤ WinNAT：`New-NetNat -InternalIPInterfaceAddressPrefix 192.168.137.0/24`（實體網卡、無其他 NetNat）與我們的 DHCP 共存，DHCP 發 Router＋DNS 後 NAS 可上網（App Center 正常），不需要另外打開 IPv4 轉送。
- **M2（2026-11-22 Windows 驗證通過）**：完整 DHCP、靜態 IP、防火牆、安全防護、三種網路模式切換。
  - **第 1 步（2026-11-21 Windows 驗證通過：安裝版服務以 SYSTEM 獨佔綁定 192.168.137.1:67、NAS 取得保留位址、WinNAT 模式 NAS 可上網、拔線時自動停止並在位址恢復後重新服務）**：服務內的 DHCP（`nlm-service/src/dhcp.rs`）。獨立執行緒；模式為僅管理／WinNAT 且 `interface_id`（網卡 GUID）那張網卡通過 `dhcp_blockers` 並帶有設定的 host 位址時才服務，否則回報 `DhcpWait` 原因、每 15 秒重查；服務中每 15 秒輕量檢查位址是否仍在；租約存 `dhcp-leases.json`；WinNAT 模式發 Router＝host、DNS＝`nat_dns` 或上行網卡的 DNS；T1 過後 2 分鐘未收到續約 → `DhcpWarning::RenewalOverdue`（可能被第三方防火牆攔截）。IPC：`Request::DhcpStatus`、`Event::Dhcp`；CLI：`nlm-cli dhcp`、`nlm-cli config set <json>`。**本步不改任何網路設定。**
  - 網卡斷線或位址不符時，DHCP 每 2 秒以輕量的網卡清單檢查，恢復即服務；其他等待原因仍 15 秒重查。`network apply` 重新連線網卡後會等連線恢復（最多 60 秒；10 GbE 實測超過 25 秒）才返回。之後可改用 `NotifyIpInterfaceChange` 事件。
  - **第 2a 步（2026-11-21 Windows 驗證通過；注意：`INetFwRule::Interfaces` 要 SAFEARRAY of VARIANT(BSTR)，BSTR 陣列會 E_INVALIDARG；`EnableStatic` 要用相對路徑 `Win32_NetworkAdapterConfiguration.Index=N`，用查詢結果的 `__PATH` 會 WBEM_E_INVALID_METHOD；`EnableDHCP` 後原本的靜態位址暫時還留在網卡上，2b 還原時要確認或刪除）**：`nlm-netcfg::ops`（WMI 與防火牆 COM，不呼叫 PowerShell／netsh）：`set_static_ipv4`（`Win32_NetworkAdapterConfiguration.EnableStatic`，同時關閉 DHCP 用戶端）、`set_dhcp_ipv4`（`EnableDHCP`）、`netnat_create`／`netnat_remove`（`MSFT_NetNat`，PutInstance／DeleteInstance）、`firewall_allow_dhcp`／`firewall_remove`（`INetFwPolicy2`，限定程式、UDP 67、該網卡、全部設定檔、群組 NasLanManager）。名稱不是 `NasLanManager*` 一律拒絕（`nlm_core::net::ours`）。CLI：`net set-static|set-dhcp|nat-add|nat-remove|fw-add|fw-remove`（拒絕有閘道或虛擬的網卡）。
  - **第 2b 步（2026-11-21 Windows 驗證通過：`m2-selftest.ps1` 15 項全過；套用時網卡自動重新連線約 11 秒，不需拔插；切換僅管理／WinNAT 只增減 NetNat）**：`nlm-core::netplan`（`Step`：IcsDisabled／StaticAddress／FirewallRule／NetNat；`plan_apply` 比對記錄與模式需要的步驟，只做差異：多的反向撤銷、少的依固定順序補上；換網卡則全部撤銷再重做；有別人的 NetNat 時拒絕 WinNAT；讀不到 ICS 時拒絕）＋ `nlm-service::netmode`（執行並在每步成功後寫 `network-journal.json`，寫入用暫存檔＋改名；失敗時回滾本次已做的步驟）。還原靜態位址：原本是 DHCP 用戶端（含 ICS 留下的）→ `EnableDHCP` 再刪除殘留位址；原本是靜態 → 設回原位址。IPC：`ApplyNetwork`／`RevertNetwork`（系統管理員）、`NetworkJournal`；**存設定不會改網路，必須明確 apply**。CLI：`nlm-cli network [state|apply|revert]`。解除安裝先執行 `nlm-service --revert-network`。防火牆規則名 `NasLanManager-DHCP`、NetNat 名 `NasLanManager-NAT`（不可剛好等於產品名：`ours()` 會拒絕，2026-11-21 實測踩到，已加測試）。網卡位址相關步驟（ICS／靜態位址）完成後，服務以 WMI `Win32_NetworkAdapter.Disable/Enable` 讓網卡重新連線，NAS 立即重新要位址，使用者不必拔插網路線；只改 NetNat／防火牆時不重新連線。
  - 2026-11-21 實測：一次 `network apply` 在安裝程式重啟服務時被中斷（PowerShell 不等 GUI 程式結束），ICS 已停用但**記錄來不及寫入**（當時是做完才記錄），之後的 revert 因此不會恢復 ICS。→ 改為**先記錄再執行**（write-ahead），撤銷一律可重複執行（ICS 已是同角色開啟就略過；不存在的規則／NetNat 視為成功）；失敗的那一步也先撤銷再回滾其他步驟。CLI 補 `net ics-enable --public <idx> --private <idx>` 供手動恢復。之後：服務停止前等進行中的網路變更（`App::wait_network_idle`，最多 60 秒），並向 SCM 回報 StopPending 70 秒；安裝程式等服務停止 90 秒；ICS COM 呼叫以 `ICS_LOCK` 序列化；網卡位址只計 DAD 完成（Preferred／Deprecated）的；bind 遇 10049 改 2 秒重試；服務的 panic 寫入 service.log。測試時安裝用 `Start-Process -Wait`。
  - 待辦：`wincheck.sh` 尚未涵蓋 `nlm-service` 的 Windows 模組（winservice、pipe_server、winsec）。
  - **測試方式（使用者 2026-11-21 要求減少重複手動測試）**：Windows 實機驗證一律用 `scripts\m2-selftest.ps1`（建置、安裝、切換各模式、搬到另一個網段再回來、SMTP 收信（明文、STARTTLS＋帳密、SSL/TLS、憑證換新）、Syslog（明文、TLS）、白名單拒絕、逐項 PASS/FAIL、收集診斷到 `selftest-<時間>.log`），使用者只需執行一次並回傳報告檔。累積一批修正後再請使用者跑，不要每改一點就請他手動測。**開發期間不需要每次恢復 NAS 連線或 ICS**，腳本預設結束在「僅管理＋WinNAT」，`-Restore` 才還原。
  - **第 2c 步（2026-11-22 Windows 驗證通過：頁面顯示正確，經 UAC 套用僅管理⇄管理＋上網，結果只增減 NetNat）**：控制中心「直連網路」頁（`nlm-manager/src/network.rs`）：DHCP 狀態／租約／警告、四種模式、實體有線網卡清單（標示可否使用；對外網路不可選）、NAS 固定 IP（偵測到的鄰居一鍵設為固定，沿用其目前位址）、套用與本軟體目前的變更清單；頁面可捲動。主機位址沿用所選網卡目前的位址（ICS 網卡為 192.168.137.1/24），本版不需要文字輸入。套用：控制中心以一般權限執行，經 UAC（ShellExecuteEx "runas"）執行同資料夾的 `nlm-cli network apply-config <json> --result <txt>`（存設定＋套用，結果寫檔讀回）。IPC 新增 `NetworkReport`；`Event::Dhcp` 即時更新頁面。`wincheck.sh` 現在也檢查 `nlm-cli`。
  - `nlm-cli dhcp` 的時間改為相對時間（`last 40s ago`、`expires in 9m 20s`）。
  - **DHCP 設定可編輯（2026-11-22，待 Windows 驗證）**：`nlm-fluent::textinput`（單行文字框：游標、選取、Shift＋方向鍵、Ctrl＋A/C/X/V、水平捲動；`App::key`／`focus_lost`／`text_cursor`，WM_CHAR／WM_KEYDOWN 在 `win.rs` 轉成 `Key`）。直連網路頁新增「DHCP 設定」：本機 IP／前綴、租約（分鐘）、派發範圍起迄、DNS、只配發給固定 IP 清單的開關；離開欄位／Enter／Tab 才寫入草稿，Esc 還原。改本機 IP 的網段時，派發範圍與固定 IP 依在網段內的位置一起搬（`NetworkConfig::move_subnet`）。檢查集中在 `NetworkConfig::issues()`（GUI 擋套用、服務在受管理模式拒絕存檔）。`netplan`：換主機位址時新的 StaticAddress 沿用舊步驟的 `was_dhcp`／`previous`，還原仍回到使用者原本的設定（已加測試）。
- **M3（2026-11-22 完成，待 Windows 與 QNAP 驗證）**：SMTP → 通知中心 → Toast。
  - `nlm-smtp`：`Session`（EHLO/HELO、AUTH PLAIN/LOGIN 接受任何帳密、MAIL/RCPT/DATA、RSET/NOOP/QUIT，10 MB、100 收件者、每連線 100 封；不轉寄、不支援 TLS）與 `to_notification`（mail-parser 0.11：主旨→標題、text 或 HTML 轉文字→內文、依主旨／內文關鍵字（error/警告/失敗…）猜嚴重度、Message-ID 當去重鍵、原始郵件存 raw）。mail-parser 1.x 需要 Rust 1.98，暫用 0.11。
  - 服務 `smtp.rs`：設定 `smtp { enabled（預設關）, port（預設 25）}`；**只在直連網路為受管理模式時**監聽 `host_address:port`，每 5 秒或設定變更後重新檢查；只接受直連網段與本機的連線，最多 8 條。IPC：`Request::SmtpStatus`、`Event::Smtp`；CLI：`nlm-cli smtp`。
  - 防火牆：`netplan` 在接收開啟時多一條 `NasLanManager-SMTP`（TCP 該埠、限 nlm-service、限該網卡），`Step::FirewallRule` 新增可省略的 `tcp_port`（舊記錄檔相容）。開關與埠因此要經「套用」（UAC）。
  - 控制中心「設定」頁頂端新增「電子郵件接收（SMTP）」：開關、埠（25／587／2525）、狀態、NAS 端設定提示、套用（UAC）。`UiCommand::ApplyConfig(ConfigChange::Network|Smtp)`：link 先讀服務目前的設定再合併，兩頁不會用過期的副本互相覆蓋。
  - `nlm-cli`：服務回錯誤時改為非零結束碼；`network apply-config` 在設定被拒時不再繼續套用。
  - **2026-11-22 Windows 驗證通過**（自測 37 項全過；QNAP 實際寄來的測試信已進通知中心）。
  - **安全連線與帳密（2026-11-22，待驗證）**：`smtp.security`（none／start_tls／tls）、`require_auth`、`username`；密碼存加密資料庫（secret `smtp.password`，IPC `SetSmtpPassword`，CLI `nlm-cli smtp password <pw>|--clear`；控制中心經 apply-config 檔的頂層 `smtp_password` 傳給提升權限的 CLI，不寫進設定檔）。TLS：rustls 0.23＋ring（不用 aws-lc，免 cmake／nasm）、rcgen 產生自簽 ECDSA P-256 憑證（SAN＝主機 IP，10 年），憑證與私鑰存加密資料庫，主機位址變更時重產；狀態顯示 SHA-256 指紋。STARTTLS 模式在加密前拒絕 AUTH／MAIL，STARTTLS 後緩衝區有資料即斷線（防注入）；密碼錯 3 次斷線。
  - **2026-11-22 Windows 驗證通過**（自測 55 項全過）。
- **接收器防護（2026-11-22，待驗證；使用者要求：白名單預設只允許 NAS，並防中間人、注入、攻擊、破壞、偽裝）**：
  - 允許的傳送者（`senders`，SMTP 與 Syslog 共用，`nlm-service/src/access.rs`）：預設只允許 DHCP 固定 IP 清單的裝置，並以鄰居表核對 MAC（IP 被其他 MAC 使用即拒絕，防冒用；鄰居表沒有紀錄時不算證據）；可加其他 IP（不核對 MAC）、可允許本機（測試用，預設關）。拒絕會計數，並以 System 來源通知（同來源同原因每小時一次，避免洗版）。
  - 暴力破解：同一 IP 10 分鐘內登入失敗 5 次（跨連線）封鎖 15 分鐘；單一連線 3 次即斷線。洪水：SMTP 每分鐘 30 封（超過回 451）、Syslog 每分鐘 30 則、連線數 8、逾時、大小上限。
  - 注入／偽裝內容：所有接收器的輸出經 `NewNotification::clamp` → `sanitize`（去除控制字元、雙向覆寫與零寬字元，標題單行）；Toast XML 已跳脫。SMTP 走私（CVE-2023-51766 類）：DATA 內出現裸 LF／CR 即拒收該封，結束標記只認 `CRLF.CRLF`；STARTTLS 後有殘留資料即斷線。郵件標記 `tls`／`auth`。
  - 中間人：SMTP 可要求 STARTTLS 或 SSL/TLS；Syslog 可改為 TLS（RFC 5425，TCP 6514，關閉明文 UDP／TCP）。
  - 憑證管理：自簽 ECDSA P-256，效期 825 天，資訊（主體、主機、起訖、SHA-256）存加密資料庫 `smtp.tls.info`；到期前 30 天或主機位址變更時自動換新並通知；`nlm-cli cert`／`cert renew`、設定頁「重新產生憑證」（UAC，`run_elevated` 共用）；接收器每 5 秒比對指紋，換新後自動重新綁定。
- **舊版 NAS 的 TLS（2026-11-22 實測發現，修正待驗證）**：QTS 4.3 的 ClientHello 只有 DHE_RSA／RSA 金鑰交換＋AES-CBC-SHA1（`0039 0038 0035 0016 0013 000a 0033 0032 002f 0007 0005 0004`），**沒有 supported_groups（OpenSSL 編譯時無 EC）**，rustls 一律 `NoKxGroupsInCommon`。改為：憑證用 **RSA 2048**（`rsa` 產生金鑰、rcgen＋ring 簽章；舊 ECDSA 憑證自動換掉），`tlsaccept.rs` 先 peek ClientHello：有 ECDHE（X25519／P-256／P-384）或 TLS 1.3 → rustls；否則若 `tls.allow_legacy`（預設開）→ 系統 TLS（native-tls：Windows 為 SChannel，最低 TLS 1.2；RSA 金鑰交換無前向保密）。SChannel 以 CryptoAPI 匯入 PKCS#8，**只支援 RSA**，這也是憑證必須是 RSA 的原因；每次重新綁定會在 SYSTEM 的金鑰容器多一個項目（少量，待日後清理）。狀態 `last_tls` 記錄最近一次是哪一種。握手失敗會記下對方提供的套件與群組。dev profile 對 `rsa`／`num-bigint-dig` 開最佳化（除錯版產生金鑰太慢）。
- **白名單逐封檢查**：.NET SmtpClient（PowerShell `Send-MailMessage`）會重用前一封的連線，白名單只在連線時檢查會漏掉（2026-11-22 自測抓到）→ 每封信、Syslog TCP 每一則都重新檢查；白名單改動不需重新綁定。
- **通知中心篩選與捲軸（2026-11-22，待驗證）**：第二列工具列：搜尋（標題與內容，輸入即查詢，Esc 清除）、來源（全部／郵件／Syslog／系統）、等級（全部／警告以上／錯誤以上），組成 `Query`。`nlm-fluent::widgets::ScrollBar`（點軌道跳轉、拖曳滑塊；Win32 宿主在按下時 SetCapture）用於通知清單、直連網路頁、設定頁；清單列不再延伸到捲軸下方。
- **SMTP 加密不一致的診斷**：未加密的埠收到 TLS ClientHello（0x16 0x03）時記錄並在設定頁顯示「NAS 用 SSL/TLS 連線，但這裡設為未加密」；成功收信後清除。狀態列顯示目前加密方式與最近一次 TLS 種類。2026-11-22 QNAP 寄送失敗時服務其實在 25 埠未加密監聽（兩邊設定不一致）。
- **2026-11-22 QNAP 實測**：SMTP 以 SSL/TLS（465）＋帳密、舊式加密（SChannel）收信成功。
- **文字裁切（2026-11-22）**：`DrawThemeTextEx`（DTT_COMPOSITED）不遵守 DC 的裁切區，捲動後文字畫到卡片外與標題列。`win.rs` 改為像素層級裁切：文字區域與裁切區部分重疊時，先備份該區像素、繪製後把裁切區外的像素還原；完全在外則不畫。
- **密碼框**：遮罩改為固定寬度的圓點（不經字型，游標位置精確），加眼睛按鈕切換顯示；先前因一處替換未生效而實際畫出明碼，已修正並加測試（遮罩時畫面上不得有明文）。
- **彈出式選單（2026-11-22，依 CBXShell ui-design §9／§9.1）**：`nlm-fluent::flyout`：內容固定、ComboBox 式定位（選取項疊在觸發鈕上，超出視窗時平移不縮短）、105 ms quartic 由選取列展開、背景三次 box blur（`Op::Blur`）＋半透明色調與 8 圓角、項目高 28、懸停／選取膠囊與 3×16 輔色指示條（按下時 120 ms 收縮 40%）、放開才生效、選單外按下只關閉、Esc 關閉；觸發鈕為無外框命令列按鈕＋ChevronDown，篩選群組與動作之間有分隔線。通知中心工具列：資料夾分段鈕、搜尋、來源選單（全部／郵件／Syslog／SNMP Trap／系統）、等級選單（全部／注意以上／警告以上／錯誤以上）｜全部標為已讀｜重新整理。
- **SNMP Trap（M4，2026-11-22，自測 79/0 通過）**：`nlm-service/src/snmp.rs`：BER 解析 SNMPv1 Trap、v2c Trap／Inform（Inform 回 Response），community 必須相符（不符以 `Verdict::WrongCommunity` 拒絕並通知），白名單、每分鐘 30 則、最低嚴重度；QNAP（企業號 24681）trap OID 末碼 2＝警告、4＝錯誤，其餘依文字判斷；標題取第一個文字 varbind。設定 `snmp { enabled, port 162, accept_community true, community "public", v3 { user, auth none|md5|sha, privacy none|des|aes }, min_severity }`，防火牆 `NasLanManager-SNMP`（UDP）。CLI：`nlm-cli snmp`、`snmp send-test <host> [port] [community] [text]`（BER 組裝在 `nlm_core::snmp`）。
- **SNMPv3（2026-11-22，待 Windows 驗證）**：`nlm_core::usm`（RFC 3414／3826）：HMAC-MD5-96／HMAC-SHA-96、CBC-DES、CFB-AES-128；RustCrypto md-5／sha1／hmac／des／aes（dev profile opt-level 3）。測試含 RFC 3414 A.3 金鑰向量與 pysnmp 7.1 產生的 4 種組合封包。只收 Trap：發送端是權威引擎，以訊息內的 engine ID 本地化金鑰（Ku 只在密碼／演算法變更時重算 1 MB 雜湊）；v3 Inform 需要本機當權威引擎（discovery），拒絕並說明。檢查順序：白名單 → 使用者 → 安全等級不得低於設定（也不收高於設定、無法驗證者）→ 摘要（常數時間比較）→ 時間窗（每個 engine 記 boots/time，boots 倒退或時間落後 150 s 拒絕；狀態只在記憶體，接收器重綁或服務重啟會清除）→ 300 s 內重複摘要拒絕 → 解密與 BER。拒絕原因 `Verdict::Snmpv3(Refusal)`，重送／時間窗外為錯誤等級通知。密碼在加密庫 `snmp.v3.auth`／`snmp.v3.priv`（至少 8 字元），IPC `SetSnmpPasswords { auth, privacy }`，CLI `snmp password auth|priv <pw>|--clear`、apply-config 檔頂層 `snmp_auth_password`／`snmp_priv_password`；`snmp send-test-v3 <host> <port> <user> <auth> <pw|-> <priv> <pw|-> [text] [--twice]`。狀態 `SyslogStatus.v3 { user, auth_set, priv_set, last_engine }`、`udp_only`。設定頁 SNMP 卡新增 v3 使用者、驗證（無／MD5／SHA）、驗證密碼、加密（無／DES／AES，需先選驗證）、加密密碼（皆有眼睛）、「接受 v1/v2c」開關。注意：若 NAS 重新開機後 engineBoots 未遞增，時間窗檢查會拒絕到它的時間追上為止（2026-12-17 起狀態跨重新啟動保存：以 `nlm-cli snmp v3 reset` 清除）。
- **設定頁（2026-11-22，待驗證）**：可捲動；數字一律文字框（埠、天數、數量；不用＋／−），保留機制在離開欄位／Enter 時送出；「通知接收」區：SMTP（開關、埠、安全連線、需要帳號密碼、帳號、密碼遮罩）、Syslog（開關、埠、最低嚴重度），兩者共用一個「套用（UAC）」，`ConfigChange::Receivers`。
- **Webhook（M4，2026-11-22，待 Windows 驗證）**：`nlm-service/src/webhook.rs`：自寫的極簡 HTTP/1.1（每連線一個請求、`Connection: close`），可選 HTTPS（接收器共用憑證，含 legacy 路徑）。端點：`POST /webhook`（JSON：title／message|body|text／severity|level|priority／tags／host；純文字；Alertmanager／Grafana 的 `alerts` 格式）、ntfy（`POST|PUT /<topic>`，Title／Priority／Tags 標頭或 X- 前綴或查詢參數；`POST /` JSON 含 topic）、Gotify（`POST /message`，JSON 或表單，priority 0–10）、`GET /`、`/health`。回應格式模仿各家（ntfy 的 event/message、Gotify 的 id/appid）。防護：白名單（連線時）、權杖（Bearer、Basic 密碼、X-Gotify-Key、?token=、ntfy ?auth=，常數時間比較；錯誤權杖計入登入失敗，5 次鎖定，與 SMTP 相同）、嚴格解析（拒絕 Transfer-Encoding、多個或非數字 Content-Length、obs-fold、名稱與冒號間空白、超過 Content-Length 的資料；標頭 16 KB／100 個、內容 64 KB、讀取逾時 10 s）、`Expect: 100-continue` 會回 100、每分鐘 60 則、純 HTTP 埠收到 TLS 會記錄提示。設定 `webhook { enabled, port 8088, tls, require_token true, min_severity info }`，防火牆 `NasLanManager-Webhook`（TCP），權杖在加密庫 `webhook.token`（16+ 可列印字元；`nlm_core::token`），IPC `WebhookStatus`／`SetWebhookToken`，CLI `webhook`、`webhook token <t>|--generate|--clear`，apply-config 檔頂層 `webhook_token`。設定頁 Webhook 卡：開關、埠、嚴重度、HTTPS、需要權杖、權杖（眼睛）＋「產生」（顯示一次供複製）與三種網址。通知中心來源選單加「Webhook」。
- **規則與轉發（M4／M5，2026-11-22，待 Windows 驗證）**：`nlm_core::forward`：通道 `Channel { id, name, enabled, kind: Email{host,port,security,username,from,to,verify_tls} | Telegram{chat_id} | Discord{} | Ntfy{server,topic} | Pushover{user_key} | Webhook{url} }`，祕密（密碼、bot token、Discord 網址、權杖）在加密庫 `forward.<id>`；規則 `Rule { when: Match{sources, min_severity, keywords(任一), exclude, origin, hours{from,to,days}}, then: Actions{forward, toast, mark_read, archive, stop} }`，由上而下，`stop` 結束。`App::ingest` 在寫入前套規則（`toast=false` 加 `quiet` 標籤，控制中心不跳 Toast），寫入後標已讀／封存（合併的重複通知也套用），只有新通知才轉發（去重視窗內的重複不轉發）；來自本程式轉發的通知（郵件 `X-Mailer: NasLanManager`、webhook `User-Agent: NasLanManager/`）加 `forwarded` 標籤，永不再轉發（防迴圈）。佇列在資料庫 `deliveries`（schema v2，訊息內容存在列中），`nlm-service/src/forward.rs` 送出：每通道每分鐘 20 則、退避 30 s…8 h 共 8 次，4xx（429 除外）與憑證錯誤立即失敗；`httpc.rs`（自寫 HTTP/1.1＋rustls＋webpki-roots，可關閉憑證驗證、不跟隨轉址，下載另有 `download` 會跟隨 https 轉址）、`smtpc.rs`（STARTTLS／SSL、AUTH PLAIN／LOGIN、RFC 2047 主旨、base64 內文、點填充、地址注入檢查）。Discord 關閉 @mention；錯誤訊息不含帶 token 的網址。IPC `ForwardStatus`、`TestChannel`、`RetryDeliveries`、`SetChannelSecret`；CLI `forward`、`forward test|retry|secret`；apply-config `forward_secrets`。控制中心新增「轉發」頁（通道與規則清單、編輯器、測試、上下移、套用）。
- **M6（2026-11-22，待 Windows 驗證）**：
  - **UPS**：`nlm-service/src/ups.rs` 用 `nlm-nut`（移植 WinNUT-Client-RS）輪詢、斷線重連、歷史（`ups_history`，取樣規則同 WinNUT，保留 365 天，`nlm-store/src/ups.rs` 含降採樣與統計、停電次數由 OL→OB 轉換計算）、狀態通知（市電中斷／恢復、電量低、換電池、FSD、連線中斷／恢復）、低電量倒數（只在電池供電、LB 或 FSD 時；WinNUT 原本在市電充電時電量低也會觸發，已改）、取消（IPC `CancelShutdown`，任何互動使用者；電力恢復前不再倒數）、執行關機／休眠／睡眠（`nlm-netcfg::power`，windows crate，無法休眠／睡眠時改關機）。設定 `ups { enabled, host, port 3493, ups_name, username, poll_secs, shutdown{enabled, battery_percent, runtime_secs, action, delay_secs} }`，密碼 `ups.password`。IPC `UpsStatus/UpsTest/UpsScan/UpsCommands/UpsRun(管理員)/UpsHistory/CancelShutdown/SetUpsPassword`；CLI `ups …`。控制中心「UPS」頁：倒數＋取消、即時數值、歷史圖（電量、負載、電池供電區段）與統計、遠端指令（UAC）、連線測試、搜尋 NUT 伺服器、自動關機設定。
  - **NAS 狀態（QNAP）**：`nlm-service/src/nas.rs`：QTS CGI（authLogin.cgi 以 base64 密碼登入、manaRequest.cgi sysinfo、qsmart.cgi all_hd_data、chartReq.cgi disk_usage、authLogout），自寫 XML 擷取（CDATA、實體），每 N 分鐘讀取；硬碟健康不是 Good、溫度超過門檻（3 °C 遲滯）、儲存區使用率超過門檻、無法讀取／恢復 → 通知。設定 `nas { enabled, url, verify_tls, poll_minutes, disk_temp_warn, volume_warn_percent }`，帳號 `nas.username`、密碼 `nas.password`。2026-11-22 QTS 4.3.3 實測讀取成功。控制中心「NAS 狀態」頁。
  - **更新（2026-11-22 改為 CBXShell 做法，待驗證）**：部署時簽章、更新時檢查。`nlm_core::update_core`（自 CBXShell `update_core.rs` 移植：JSON 解析、minisign 正規化、版本比較、SHA-2、YubiKey 核准 SSHSIG／OpenPGP 驗證準備；測試向量的命名空間仍是 `cbxshell-release`，僅 `cfg(test)`）＋`nlm_core::update`（`REPO = ppundsh/NasLanManager` 編譯時固定，設定檔只剩 `updates.daily`；`latest.json` 在 `releases/latest/download/`；`verify_installer`：MZ、minisign 簽章（`assets/updater.pub`，空白＝停用自動更新）、若 `assets/release-approvers.pub` 有金鑰則須有維護者 YubiKey 對 `naslanmanager-release\nversion=…\nsha256=…\n` 的核准）。網址必須是本儲存庫的 release asset、不降版、manifest ≤ 64 KiB、安裝檔 ≤ 256 MiB。驗證後存 `updates\`，「關於」頁經 UAC 執行 `nlm-cli update install <路徑> --wait-pid <pid> --result <檔>`，由提升後的 CLI 再核對路徑（只限下載資料夾內、不可為連結）後以 `--update --wait-pid` 啟動安裝程式。不可直接對安裝檔 `ShellExecuteEx("runas")`：下載資料夾只有 SYSTEM／Administrators 能讀，一般權限的殼層在提升前就會回「無法存取」（0.1.5 實測）。發行：`scripts/release-manifest.ps1`（Tauri signer 簽章、寫 latest.json）、`scripts/approve-release.ps1`（YubiKey 核准後發布草稿）、`release.config.psd1`、`.github/workflows/release.yml`（`release` environment，secrets `NLM_UPDATER_KEY`／`NLM_UPDATER_KEY_PASSWORD`），說明見 `docs/updates.zh-TW.md`。`release-approvers.pub` 沿用 CBXShell 的 OpenPGP YubiKey 公鑰；`updater.pub` 待使用者產生新金鑰。
  - **NAS 帳號（2026-11-22，使用者：帳號與密碼同等重要）**：帳號只存加密庫 `nas.username`，不寫設定檔、不回傳介面（`NasStatus.username_set`）；舊設定檔的 `nas.username` 在服務啟動時搬進加密庫並改寫設定檔（`legacy_username`，不序列化）。IPC `SetNasUsername`、`NasTest.username: Option`（None＝已存的）；CLI `nas user <name>|--clear`、apply-config `nas_username`；NAS 頁帳號框遮罩＋眼睛。
  - **NAS 詳細資料（2026-11-22）**：`all_hd_data` 每顆硬碟其餘欄位存 `NasDisk.details`（`leaves()` 取簡單子元素），NAS 頁可展開；`SmartAttr` 表格待找到 QTS 4.3 的屬性端點；`NasStatus.sections`（目前 `sysRequest.cgi?subfunc=firm_update`）。`nlm-cli nas probe`（管理員）以已存帳號依序讀取一組唯讀端點，原始回應（sid 遮蔽）存 `logs\nas-probe-<時間>.txt`，用來補 SMART 屬性與排程。刻意不呼叫 `power_mgmt`（參數不對可能重新開機）。
  - **UPS 頁（2026-11-22，依 WinNUT-Client-RS 版面）**：電量環＋市電／電池／電量低／過載指示、6 格數值（WinNUT `buildMetrics` 規則：主要值缺少時改顯示溫度、電池年齡、轉換範圍、額定功率、自我測試、輸出電流）、即時趨勢（介面端最近 300 筆）、事件記錄（服務端 `UpsStatus.events` 最多 30 筆）、裝置資訊、歷史 1 h／6 h／24 h／7 d／30 d／1 y：統計卡（平均輸入電壓含最低／最高、最大負載含平均、最低電量含平均、停電次數與電池供電時間）、電壓圖（輸入／輸出）與負載電量圖、全部 NUT 變數（`UpsValues.vars`）。「使用直連 NAS」填入保留位址與 `qnapups`；未填伺服器時不送測試；測試與搜尋結果分開顯示，搜尋無結果時提示 QNAP 的網路 UPS 允許清單。
  - **總覽頁（2026-11-22）**：`overview.rs`（`FormPage`）：服務與通知數、直連網路、NAS（系統、CPU／記憶體條、溫度、每個儲存區的使用率環、硬碟健康）、UPS（電量環、狀態、24 小時圖）、接收器與轉發；各卡「詳細 ›」切換到對應頁；`UiCommand::LoadOverview` 一次讀取，之後由推送的狀態更新。共用繪圖：`form::{donut, arc, time_chart, bounds}`、`El::{Center, Right, Dot}`。
  - **ARM64**：不需要（使用者，2026-11-22）。安裝程式名稱為 `dist\NasLanManager-Setup-<版本>-x64.exe`，旁邊有 `.sha256`（供人工核對；更新器只認 minisign 簽章）。
  - **DHCP（2026-11-22 自測 135/2 後修正）**：每次存設定都會讓 DHCP 重綁 socket（日誌一分鐘數十次「serving on」），重綁空檔可能丟失 DISCOVER：網路設定未變時不再重綁（`reconfigure`），套用網路後才強制重新評估（`recheck`）。子網路變更後 NAS 有時沒察覺網卡重新連線、沿用舊租約（一次自測 148 秒內完全沒有 DHCP 封包）：套用後 45 秒內沒有固定裝置取得新網段位址，就再重啟網卡一次（`app::nudge_nas`）。
  - **設定卡片規範（2026-11-22，使用者要求，依 CBXShell ui-design §6、§8.5 與 Win11 網路設定）**：一張卡片一個功能；標題列＝標題＋狀態行（右側放開關），下方 2 px 接縫（`form::seam`）；平常顯示「標籤　值」列（`value_rows`）＋右側「編輯」，按編輯才展開輸入框（`field_row`：左標籤、右輸入框）與「儲存（需要系統管理員）／取消」；有子設定的功能用標題列開關，開啟後才展開內容（例：UPS「低電量自動關機」）；標題列開關立即儲存（缺必要資料時改為展開編輯）。輸入框在輸入中且有內容時右側有 ✕（U+E894），還原 `TextInput::default`（`Form::set_default`），沒有預設值則清空。已套用：UPS、NAS、關於；**設定頁（SMTP／Syslog／SNMP／Webhook／保留）、直連網路頁、轉發頁尚待改寫**。
  - **UPS（2026-11-22 回饋）**：QNAP 網路 UPS 帳密預設 admin／123456（未存密碼時預填）；UPS 名稱旁「搜尋」列出伺服器上的 UPS（只有一台自動填入）；遠端指令以中文功能按鈕顯示（`nutnames::command`），影響輸出的指令（load.off、shutdown.*、深度測試等）要按兩次確認；NUT 變數名稱與常見值翻譯（`nutnames::var/value`），未翻譯顯示原名。
  - **NAS 探測結果（QTS 4.3.3、TS-421）**：`qsmart.cgi?func=all_hd_data` 每顆硬碟有 Disk_Status、io_health、LastTestSts／Type／Time（上次 SMART 測試，0＝無錯誤，1＝快速）、FirmVersion、ATAVersion；試過的 SMART 屬性端點都只回空殼。`firm_update` 有 newVersion（none＝最新）、updateCheckTime、updateFinishTime、enableLiveUpdate、rebootSuggest（`parse_firmware`）；sysinfo 另有網路埠、DNS、時區（`parse_network`）。排程端點尚未找到，探測清單已加 10 個候選。
  - **介面改版第二輪（2026-11-22）**：規則寫在 `docs/ui-design.zh-TW.md`（本專案的 UI 手冊，補充 CBXShell 規範）。`form.rs` 新增：對話框編輯（`FormPage::modal`）、`El::Row`（可點整列＋懸停變色）、`El::Glyph`（箭頭）、`El::Probe`（圖表游標讀值，`page_pointer` 觸發重繪）、`El::Trigger`／`El::Menu`（彈出式選單，用 `nlm_fluent::flyout`）、`El::Danger`（紅色危險按鈕，按兩次）。設定分頁改為兩層（`settings_home.rs`：通知接收與保留〔舊頁，待改寫〕、NAS 連線、UPS 與自動關機），NAS／UPS 設定從狀態頁移入（`NasPage::settings`／`UpsPage::settings` 另一個實例），標題列有返回鈕與「設定 › …」。總覽的接收狀態移到轉發頁上方。`ui.rs` 的表單頁派送改用 `on_fp!`／`on_fp_ref!` 巨集。
  - **設定分頁全面改寫（2026-11-22）**：舊的 `settings.rs`（3000 行、自繪）已移除，改為 `receivers.rs`（`ReceiversPage`，`FormPage`，`area` 決定顯示哪一區）：允許的傳送者、SMTP（含 TLS 憑證卡）、Syslog、SNMP Trap＋SNMPv3、Webhook（含網址卡）、通知保留；每區是「設定結果」卡片＋編輯對話框，標題列開關立即套用（UAC），保留規則開關與數值直接送出（不需 UAC）。設定第一層（`settings_home.rs`）分組：通知接收／通知中心／裝置，每列顯示即時狀態（`ControlCenter::refresh_summaries`）。
  - **UPS 自我測試（2026-11-22 使用者回報）**：NUT 的 `ups.test.result` 只在測試後一段時間顯示「Done and passed」，之後變回「No test initiated」。服務記錄結果與時間（加密庫 `state.ups.selftest`，`UpsStatus.self_test`），產生「UPS 自我測試通過／失敗」通知與事件；從本程式送出 `test.battery.start*`／`calibrate.start` 後 180 秒內（或回報 In progress）的 OL↔OB 變化視為測試，只記事件、不發「市電中斷／恢復」通知。CLI `ups` 多 `self-test`／`last test` 列。
  - **UPS 遠端指令只問一次 UAC（2026-11-22）**：`Request::GrantUpsCommands { pid }`（admin）讓指定行程在閒置 15 分鐘內（每次使用延長，`GRANT_IDLE`）不經提升即可送 `Request::grantable()` 的請求（目前只有 `UpsRun`）。授權綁定 PID＋行程建立時間（`pipe::process_started`），避免 PID 重用。控制中心先直接送 `UpsRun`，被拒（Forbidden）才走 UAC：`nlm-cli ups run <cmd> --grant <pid> --result <file>`。
  - **語言與登入啟動（2026-11-22）**：`Lang::Ja`；`tr()` 的日文來自 `ja.rs`（以中文為鍵，缺漏退回英文；測試 `every_tr_string_has_japanese` 掃描原始碼中的「中文, 英文」字串對）。帶參數的句子用 `match l` 三個分支。使用者偏好在 `%LOCALAPPDATA%\NasLanManager\manager.json`（`prefs.rs`：language auto/zh-TW/en/ja、autostart），設定首頁最上方「一般」群組直接變更（語言下拉、開關）。換語言會重新啟動控制中心（`tray::relaunch` → `--relaunch --open-settings`，新行程等待單一實例 mutex）。安裝程式的 HKLM Run 改為 `nlm-manager.exe --autostart`，使用者關閉時該行程立即結束。服務產生的文字（通知、UPS 事件）仍是中文。
  - **安全檢測（2026-11-22，docs/security-review.zh-TW.md）**：威脅模型 T1–T6、F1–F13 的發現與修正、CVE 對照、對抗性測試。重點：非管理員的 `NasTest`／`UpsTest`／`TestChannelDraft` 不能把已儲存的密碼送到別處；NAS／UPS 帳密綁定位址（`bind.nas`／`bind.ups`）；命名管道擁有者 SYSTEM（`O:SY`）且用戶端驗證；資料夾每次啟動 `TreeResetNamedSecurityInfoW`；接收工作結束會重新綁定；斷電類 UPS 指令不在 UAC 授權內（`ups::affects_output`）；每個接收埠另建 `…-OtherAdapters` 封鎖規則。`fuzz/`（cargo-fuzz，12 個目標，`fuzz/run.sh`）；`cargo audit`（例外在 `.cargo/audit.toml`）。第二輪獨立審查（報告 §3.1，H1–H2、M1–M4、L1–L7，待 Windows 驗證）：管道 SDDL `O:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;IU)`（互動使用者不能建立管道執行個體），用戶端 `open_client`（CreateFileW＋`SECURITY_IDENTIFICATION`）並要求伺服器在工作階段 0；管理員判斷改為 `client_token_elevated`（模擬後讀執行緒權杖）；`read_request` 2 MB／30 s、同時 64 連線；`App::single`（更新下載、UPS 搜尋同時一個）；`config_write` 互斥；非管理員對外請求每種每分鐘 20 次（`Request::outbound_kind`）；資料夾含重新分析點就移到 `NasLanManager.untrusted-<時間>` 重建；apply-config 帶 `--sha256`、結果檔 create_new；解除安裝暫存在 `%SystemRoot%\Temp` 以 CreateDirectoryW 帶權限建立；提升的程式以 known-folder 取 ProgramData（`nlm_netcfg::program_data`）；關閉 NAS 憑證驗證也會清除已存帳密。
  - **網路防護（2026-11-22）**：`nlm_core::guard`（GuardConfig、RateLimiter、ARP 分析）、服務 `guard.rs`（ARP 監看、ARP 綁定 `guard-pins.json`、通知節流、DHCP 與連線的計數）、DHCP 速率限制／耗竭防護／偽造伺服器偵測、嚴格 MAC（`resolve_neighbor`）、每位址連線速率、`ups.shutdown.trust_fsd`。設定 → 網路防護（`guard_page.rs`）依「一律啟用／建議開啟／有副作用／需要設定」列出所有協定的防護。ARP 綁定是使用者明確開啟的網路物件例外（無名稱，以清單檔追蹤並只移除自己建立的）。
  - **SBOM（2026-11-22）**：`scripts/sbom.py` 以 `cargo tree --target x86_64-pc-windows-msvc` 產生 `assets/sbom.json`（相依變動後必須重跑，`sbom::tests::matches_cargo_lock` 會提醒）；關於頁可展開清單與匯出 CycloneDX；`nlm-cli sbom [--text]`。
  - **轉發測試（2026-11-22）**：`Request::TestChannelDraft` 以草稿設定送測試訊息（新增、編輯中、未套用皆可）。
  - **SNMP 版本二選一（2026-11-22）**：SNMP Trap 合成一張卡片與一個對話框，「版本：v1／v2c｜v3」分段切換，下方欄位隨之改變（community 或 v3 使用者、驗證、加密）。儲存時只啟用所選版本：v1/v2c 會清空 `v3.user`，v3 會設 `accept_community = false`（設定格式不變）。舊設定兩者皆開時顯示為 v1/v2c，下次儲存即改為單一版本。
  - **通知中心批次動作（2026-11-22）**：工具列「批次動作」選單：全部標為已讀、封存篩選結果（`ArchiveMatching(Query)`）、刪除篩選結果（`DeleteMatching(Query)`，釘選的保留，先開確認選單，「取消」在按鈕位置上）。依目前資料夾、來源、等級、搜尋，忽略顯示筆數上限。
  - **圖例與總覽讀數（2026-11-22）**：圖例改用 `form::legend`（色塊＋名稱，不再寫「藍＝」，因為輔色跟著主題）。總覽 UPS 圖加上游標讀數。
  - **UPS 事件與圖表（2026-11-22）**：服務每次 `ups.status` 變化都記一筆事件（`status_change_text`：「市電・充電中 → 市電（OL CHRG → OL）」，等級由 `status_change_level` 決定；電池測試期間的 OB 降為資訊），上限 200 筆，存於 secrets 表 `state.ups.events`，重啟後保留。UPS 頁的事件卡一筆兩行（等級＋時間／內容），可「顯示全部」。歷史的電壓圖與負載電量圖合併成一張卡片，讀值連動（`Probe::group`）；讀值會平滑移動（`Form::glides`）。設定區域標題的「設定」可點擊回首頁（`Hit::Crumb`）。
  - **直連網路頁改寫（2026-11-22）**：`network.rs` 改為 `FormPage`：狀態卡（DHCP 狀態、租約、警告、重新整理），設定卡：模式、網卡、DHCP（管理模式時）、固定位址；各自「編輯」開對話框（模式與網卡為單選列，固定位址可移除與從網卡上看到的裝置加入），「儲存並套用」走 UAC。檢查同舊版（未選網卡、對外網卡、`NetworkConfig::issues`）。
  - 共用表單版面：`nlm-manager/src/form.rs`（`El` 元素清單、`Form` 文字框／捲動、`FormPage` trait）。
- **M4**：Syslog、SNMP Trap、Webhook／ntfy／Gotify 相容端點；規則引擎。
  - **Syslog（2026-11-22，待驗證）**：`nlm-service/src/syslog.rs`；設定 `syslog { enabled（預設關）, port 514, min_severity（預設 warning） }`，受管理模式才在主機位址的 UDP＋TCP 監聽，防火牆規則 `NasLanManager-Syslog-UDP`／`-TCP`（`Step::FirewallRule` 新增可省略的 `udp_port`；接收器的規則由 `netplan::listeners()` 決定）。解析 RFC 3164／5424，TCP 支援換行與 octet-counting；低於門檻只計數、每分鐘最多 30 則通知；去重鍵＝主機＋內容。CLI：`nlm-cli syslog`。
- **M5**：轉發通道與重試佇列。
- **M6**：NAS 狀態頁（QNAP）、NUT 整合完成、自動更新（ARM64 不做）。

## 12. 參考專案（設計參考，不直接相依，除非另註）

| 領域 | 專案 | 參考重點 |
|---|---|---|
| DHCP | bluecatengineering/dora、dhcproto | 設定結構（networks/ranges/reservations）、probation、chaddr 處理；`dhcproto` 直接相依 |
| SMTP→通知 | YoRyan/mailrise | 以收件人地址選擇轉發設定、樣板、STARTTLS／AUTH 選項 |
| 轉發通道 | caronc/apprise | URL 格式與各服務參數 |
| 通知伺服器 | ntfy、Gotify | 優先級、快取時間、相容 API 端點 |
| QNAP 狀態 | colinodell/python-qnapstats、`qnap` crate、linuxfabrik qts-disk-smart | 端點與欄位 |
| UI | Tor Control Panel RS（`docs/ui-design.zh-TW.md`） | 介面數值、動畫、控制項、版面（2026-12-17 起） |
| 安裝／更新 | [cbxshell-rs](https://github.com/ppundsh/cbxshell-rs) | 安裝程式、簽章更新 |
| NUT | [WinNUT-Client-RS](https://github.com/ppundsh/WinNUT-Client-RS) | 功能與協定實作（已移植到 `nlm-nut`） |

詳細調查記錄：`docs/research.zh-TW.md`。
- **UPS 定時自我測試（2026-11-22，待 Windows 驗證）**：`UpsConfig.self_test: SelfTestSchedule { enabled, every_days 1–90, at_minute, deep }`（`due()` 依本機時區；錯過時 6 小時內補做；第一次等下一個時間點）。服務在市電、無關機倒數、沒有測試進行中時送 `test.battery.start.quick|deep`，開始時間記在 `state.ups.selftest.run`。結果不是「通過」（警告、失敗、中止）或啟動失敗、逾時沒結果（快速 15 分、完整 4 小時）都發警告／錯誤通知。UPS 設定頁「定時自我測試」卡：開關即存，編輯對話框設間隔、時間、類型。
- **UPS 歷史放大與壓縮（2026-11-23，待 Windows 驗證）**：`time_chart` 斷線門檻至少 25 分鐘（歷史心跳 10 分鐘，1 小時圖原本只剩點）。即時趨勢固定 1 小時，`LoadUps` 另取 1 小時歷史發 `UiEvent::UpsRecent` 墊在即時值前（`UpsPage::seed_live`）。七天內在圖上拖曳選取時段放大（`El::Zone`＋`UpsHit::Zoom` 的 `page_drag` 記 `select`、`page_release` → `zoom_to_selection`，最短 `ZOOM_MIN_SECS` 120 秒，`Request::UpsHistoryRange`），右鍵還原（`App::right_click`、win.rs `WM_RBUTTONUP`、`ControlCenter::right_click`）。服務每天 `Store::compact_ups_history(七天前, 1800)`：同狀態的 30 分鐘併成一筆（電壓平均、負載最大、電量最小），含狀態變化的時段不動；保留 365 天。
- **cargo-deny（2026-12-13）**：`deny.toml`（目標 x86_64-pc-windows-msvc；授權白名單須與 GPL-3.0-or-later 相容；只允許 crates.io；禁用 openssl-sys／aws-lc-sys；重複版本只警告；RUSTSEC-2023-0071 例外同 `.cargo/audit.toml`）。工作區 `publish = false`（路徑相依不算萬用字元）。`release.yml` 在測試前跑 `cargo deny check`，`.github/workflows/deny.yml` 每週一與相依變更時跑；`scripts/run-checks.ps1` 有安裝就跑。導入時更新 serde_json／url／serde、移除 chrono（`forward::utc_offset` 用 GetTimeZoneInformation，`local_time` 算星期與分鐘）。相依變動後要 `python3 scripts/sbom.py`。
- **SNMPv3 探索與 Inform（2026-11-22，待 Windows 驗證）**：QNAP 會先送引擎探索封包（使用者空白、未驗證、reportable）再送通知。接收器有自己的引擎（`snmp::LocalEngine`：ID 存 `snmp.engine.id`，boots 存 `snmp.engine.boots` 每次綁定 +1，time＝綁定後秒數），對探索回 Report（usmStatsUnknownEngineIDs），不發警告；`snmp.v3.ignore_discovery` 可改為不回應。用本機引擎 ID 的訊息依本機 boots/time 檢查，時間不符回驗證過的 Report（usmStatsNotInTimeWindows）；v3 Inform 驗證後回 Response（`usm::inform_response`）。SNMP 卡顯示「探索 N 次」。

- **檢查與修正（2026-12-17，分支 `fix/review-hardening`，待 Windows 驗證）**：
  - 安全修正 S1–S10 見 `docs/security-review.zh-TW.md` §3.2；移除未使用的程式碼（`client_is_elevated`、`checkbox_hover`、`is_collapsed`、`sub_card`）。`NLM_DATA_DIR` 只在 `--console` 採用；`INSTALL_DIR_SDDL` 加擁有者 `O:BA`；SNMPv3 重送狀態存 `state.snmp.replay`。
  - **UPS 剩餘時間校正**：12/14 停電實際約 30 分鐘、NUT 估 40 分鐘。`nlm_core::ups::RuntimeCalibration`：從歷史找放電段（電量降幅 ≥ 30%、中間沒有超過 15 分鐘的空檔、已結束；在電量 ≤ 10% 時中斷才視為 UPS 已斷電、終點電量算 0，只有 LB 旗標不算，因為 NUT 在 LB 就關機），`k = Σ(負載·秒)／Δ電量`，多次以 EMA（0.5）更新；估計 `k × 電量 ／ max(負載, 5)`。存 `state.ups.calibration`，沒有時從 365 天歷史回推；回到市電時重學。顯示與自動關機都用 NUT 與校正值中較短者（`UpsValues::runtime()`）。清除：`nlm-cli ups calibration reset`（IPC `ResetUpsCalibration`，管理員）存成「此時間以前的放電都不學」（`RuntimeCalibration::reset_at`），換電池後不會從舊歷史再學回來。`outages()` 的電池供電時間不再跨越超過 15 分鐘的空檔。
  - **NTP 伺服器**：`nlm_core::ntp`＋`nlm-service/src/ntp.rs`，設定 `ntp { enabled（預設關）, port 123 }`，受管理模式才綁主機位址（不獨佔，不動 W32Time）、白名單、每來源每分鐘 60 則、防火牆 `NasLanManager-NTP`。IPC `NtpStatus`／`Event::Ntp`；CLI `nlm-cli ntp`、`ntp query <host> [port]`；設定 → 時間服務（NTP）。自測腳本含 NTP 項目。同步狀態依 W32Time：每分鐘讀 `w32tm /query /status`（`ntp::clock_from_w32tm`）；W32Time 是需要時才啟動、校時完就停止，停止時改讀系統記錄最新的 Time-Service 事件（`wevtutil`，`ntp::clock_from_event`：35／37 且 2 天內＝已同步，事件 35 的 CurrentStratumNumber 為本機層級）。已同步回 stratum 來源＋1，否則 LI 3＋stratum 16（NAS 不採用）；`SyslogStatus.clock`，NTP 卡片顯示「這台電腦的時鐘」。
  - **審查後修正**：批次封存／刪除分頁時忽略 `unread_first`（否則漏掉或重複）；`ntp::unix` 對 1970 年以前的時間回傳 None；非管理員的對外測試也拒絕非標準的數字主機（`127.1`、`2130706433`、`0x7f000001`、`127.00.0.1`）與 IPv4 對映的 loopback；安裝到既有資料夾時，只要有不屬於本軟體的檔案就拒絕（`plan::is_our_file`）；存設定時拒絕接收器之間（或與 DHCP UDP 67）埠號重複（`AppConfig::port_conflict`）。
  - **SNMPv3 狀態**：重送與時間窗狀態跨重新啟動保存，所以 NAS 重設後 engineBoots 倒退會一直被拒絕。v3 使用者或密碼變更時自動重來（`Replay::follow`，以使用者與金鑰的指紋判斷）；或由管理員 `nlm-cli snmp v3 reset`（IPC `ResetSnmpState`）。**先前「重新啟動服務可清除」不再適用。**
  - **圖表**：負載類數列無資料（> 20 分鐘）歸 0（`Series::gap_zero`）；UPS 圖表事件標記（背景垂直線＋頂端等級圖示，`form::event_markers`）。
  - **通知中心**：收件匣與未讀以「未讀在前」排序（`Query.unread_first`）；點開的未讀通知在本次瀏覽中保留在清單（`InboxPage::kept`），重新整理或切換資料夾才移除。
  - **動畫時脈與圖表效能（2026-12-17）**：原本 16 ms `SetTimer` 實際每 31 ms 觸發（系統 tick 15.6 ms），動畫約 32 fps 且不均勻 → `win.rs` 的 `Pacer` 執行緒以 `DwmFlush` 對齊螢幕更新後 `InvalidateRect`，無動畫時 park。`time_chart` 每個像素欄只留首、最低、最高、末四點（`thin`）；七天前的歷史是 30 分鐘一筆，`gap_zero` 在那段用 45 分鐘門檻（`COMPACTED_GAP_SECS`）。事件改存 `ProbePoint.events`，只在滑鼠所在的圖表列出（連動圖表只顯示數值），最多 8 筆＋「… +N」，距標記 10 px 內自動吸附（`EVENT_SNAP`）。`value_rows`／設定提示文字過長時換行（`El::Para`）。`Canvas::stroke` 原本對整條線的外框內每個像素計算到每一段的距離（30 天圖約 1 億次／條／格，除錯版一條線 12 秒），改為每段只算自己的外框、每像素取最大覆蓋後混色一次（輸出逐像素相同，測試 `stroke_matches_the_reference`）。服務每個範圍最多送 600 筆（30 天約 72 分一筆），`gap_zero` 門檻另取區間內中位間距 × 2.5。切換時間範圍時線條依 Tor §5.5 重排（`form::morph_line`，0.45 s）；設定子頁滑動時麵包屑不動（`paint_crumbs`）。
  - **換頁與清單動畫（2026-12-17）**：頁面內連結（網路防護「前往設定」、總覽「詳細 ›」，含跨側欄頁）與「上一層」改為水平滑動（`ControlCenter::follow`／`navigate`），麵包屑不淡出；通知清單內容改變時列會移動、滑入、滑出（`inbox.rs` `ListMotion`）。網路防護的 DHCP 速率與耗竭防護合為一列，防護數值對話框只顯示該列的欄位（`guard_page::Limits`）；列尾狀態文字依實際控制項位置排版。
  - **尋找設定（2026-12-17）**：設定頁標題列搜尋，`nlm-manager/src/settings_search.rs`＋`form.rs` 的標籤記錄與跳轉高亮；細節見 `docs/ui-design.zh-TW.md` §8。
  - **縮到系統匣的資源（2026-12-17）**：視窗關閉時不再為它保留事件（`link::queue_event`、`center::is_open`，開啟中的請求由 `ALIVE` 涵蓋）；收件匣未開時的 Reload 不連線（`Plan::needs_service`）；狀態未變不更新系統匣提示（`tray::tip_changed`、`set_status` 比對）；服務斷線重試 5→10→20→40→60 秒（`next_backoff`）。最小化時停止動畫時脈並釋放視窗大小的 DIB（`WM_SIZE` `SIZE_MINIMIZED`、`pacing_wanted`）；`Pacer` 在視窗結束時結束執行緒（原本會永遠 park）。
  - **介面改以 Tor Control Panel RS 規範為準**（`docs/ui-design.zh-TW.md` §0 對應表、§8 尚未對齊項目）：色彩 token、字級、圓角與尺寸、彈簧與 ease-in-out、彈出選單無模糊、麵包屑取代返回箭頭、設定導覽卡 64 高、關於頁四張卡（授權卡「檢視授權」對話框含 WinNUT MIT 聲明）。動畫：切頁淡入＋20 px 上浮（`Frame::fade`）、對話框淡入＋18 px 臨界彈簧升起、導覽指示條臨界彈簧、開關圓點標準彈簧（`Form` 以 `H` 的 Debug 字串為鍵）；全域按下遮罩（`widgets::press_overlay`）；分段控制 `El::Segments`；搜尋欄放大鏡（`TextInput.search`）。控制項類別依 §6.5「使用場合」逐頁對齊（批次動作改選單按鈕＋彈出選單、轉發頁開關彈簧與藥丸切換、列尾扁平按鈕、頁面動作列「＋ 新增〇〇」，清單見 `docs/ui-design.zh-TW.md` §8）。
