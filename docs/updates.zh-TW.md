# 自動更新與發行簽章

做法與 CBXShell-RS 相同：**部署時簽章、更新時檢查**。

## 更新時檢查什麼

服務（`nlm-service`）在「關於 → 檢查更新」或每日檢查時：

1. 下載 `https://github.com/ppundsh/NasLanManager/releases/latest/download/latest.json`（≤ 64 KiB，JSON 深度 ≤ 16）。
   草稿 Release 不會出現在 `latest`，所以未核准的版本使用者收不到。
2. 安裝檔網址必須以 `https://github.com/ppundsh/NasLanManager/releases/download/` 開頭（不得含 `..`、`?`、`#`、`@`、`\`、空白）；
   儲存庫是編譯時固定的（`nlm_core::update::REPO`），設定檔改不了。
3. 版本必須比目前新（不降版）。
4. 下載安裝檔（≤ 256 MiB），必須是 Windows 執行檔（`MZ`）。
5. 以內建的公鑰 `assets/updater.pub` 驗證 minisign（Ed25519）簽章。
6. 若 `assets/release-approvers.pub` 列有金鑰：還要驗證 `latest.json` 的 `approval`——維護者用 YubiKey
   （GnuPG OpenPGP 或 FIDO2 `sk-ssh-ed25519`）對下列文字的簽章：

   ```
   naslanmanager-release
   version=<版本>
   sha256=<安裝檔 SHA-256>
   ```
7. 全部通過才存到 `C:\ProgramData\NasLanManager\updates\`（只有系統管理員與服務可寫入），
   控制中心再透過 UAC 執行。

`assets/updater.pub` 沒有金鑰時，自動更新整個停用（「關於」頁會顯示）。
因此即使 GitHub 帳號、CI 或 minisign 私鑰外洩，沒有維護者的 YubiKey 也推不出更新。

## 第一次設定（一次就好）

1. 產生更新簽章金鑰（與 CBXShell 分開的一組）：

   ```powershell
   npx --yes @tauri-apps/cli@2 signer generate -w "$HOME\.tauri\naslanmanager.key"
   ```

   把產生的 `.pub` 內容貼到 `assets\updater.pub`（註解行下方），提交。
2. 在 GitHub 儲存庫建立 Environment `release`（Settings → Environments，勾選 Required reviewers 為自己），
   在其中加入 secrets：
   - `NLM_UPDATER_KEY`：私鑰檔 `naslanmanager.key` 的完整內容
   - `NLM_UPDATER_KEY_PASSWORD`：私鑰密碼（沒有就留空字串）
3. `assets\release-approvers.pub` 已列入與 CBXShell 相同的 YubiKey OpenPGP 公鑰。
   要換金鑰或在新電腦上設定：`scripts\setup-gpg-signing.ps1`（OpenPGP）或 `scripts\setup-yubikey.ps1`（FIDO2）。

## 每次發行

1. 先提交所有修改（工作目錄要乾淨），然後一個指令完成升版、簽章與推送：

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\bump-version.ps1 -Push            # 0.1.0 → 0.1.1
   powershell -ExecutionPolicy Bypass -File scripts\bump-version.ps1 minor -Push      # 0.1.1 → 0.2.0
   powershell -ExecutionPolicy Bypass -File scripts\bump-version.ps1 -NoBump -Push    # 發行 Cargo.toml 現在的版本
   ```

   腳本改 `Cargo.toml` 的 `[workspace.package] version` 與 `Cargo.lock`，以 YubiKey 簽一個
   `chore(release): vX.Y.Z` commit 與 `vX.Y.Z` 標籤（需要 PIN／觸碰），推送分支與標籤。
   （與 cbxshell-rs 的 `bump-version.ps1` 相同。）
2. 推送標籤即觸發 GitHub Actions；到 GitHub 的 Actions 頁按 **Approve**（Environment `release`）。
3. GitHub Actions（`.github/workflows/release.yml`，需你按 Approve）會：
   確認標籤由核准者簽署 → 版本一致 → 測試 → `scripts\build-installer.ps1` →
   `scripts\release-manifest.ps1`（簽章、產生 `latest.json`）→ 建立**草稿** Release。
4. 在本機核准並發布：

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\approve-release.ps1 -Tag v0.2.0
   ```

   腳本會下載草稿、核對版本與網址、顯示 SHA-256，確認後以 YubiKey 簽核准、上傳 `latest.json`、發布。

本機手動發行（不經 CI）也可以：先 `scripts\build-installer.ps1`，設定 `TAURI_SIGNING_PRIVATE_KEY`
與 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 後執行 `scripts\release-manifest.ps1 -Tag v0.2.0`，
把 `dist\` 裡的安裝檔、`.sig`、`.sha256`、`latest.json` 上傳成草稿，再執行 `approve-release.ps1`。

`release.config.psd1` 放專案特有的值（儲存庫、安裝檔名稱、核准命名空間、版本位置），
必須與程式內的 `nlm_core::update::REPO` 與 `APPROVAL_NAMESPACE` 一致。
