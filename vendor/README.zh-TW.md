# vendor/

## libsqlite3-sys（修改版）

來源：crates.io `libsqlite3-sys` 0.40.0（MIT，見 `libsqlite3-sys/LICENSE`），透過根目錄 `Cargo.toml` 的 `[patch.crates-io]` 取代原版，讓 rusqlite 編譯 **SQLite3 Multiple Ciphers**（`sqlite3mc-src` 套件提供的官方 amalgamation）。

改動（全部標註 `NLM PATCH`）：

1. `Cargo.toml`：新增 feature `bundled-sqlite3mc = ["bundled", "dep:sqlite3mc-src"]` 與對應的 build-dependency。
2. `build.rs`：`build_bundled::main` 的來源選擇多一個分支，啟用 `bundled-sqlite3mc` 時改用 `sqlite3mc_src::source_dir()`。
3. 刪除用不到的 `sqlite3/sqlite3.c` 與 `sqlcipher/*.c`（約 9 MB）；Rust 綁定檔保留。

升級 rusqlite 時：取新版 `libsqlite3-sys` 原始碼，重做以上三點，再跑 `cargo test -p nlm-store`。綁定檔是原版 SQLite 的版本，與 SQLite3MC 內含的 SQLite 版本可能差一個修訂號，API 相容。
