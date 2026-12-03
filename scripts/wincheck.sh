#!/usr/bin/env bash
# Type-checks the Windows-only code of nlm-fluent::win, nlm-manager, nlm-installer and nlm-netcfg on Linux, where the Windows target std is not available.
#
# How: copies the windows-rs crates from the local cargo registry, turns their cfg(windows)
# gates on, stubs the few std::os::windows uses, and builds two harness crates that include
# the real source files with #[path]. Only `cargo clippy` runs; nothing is linked.
# Not a substitute for building on Windows (service, pipe and CLI code are not covered).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${WINCHECK_DIR:-/tmp/nlm-wincheck}"
REG="$(ls -d ~/.cargo/registry/src/*/ | head -1)"
# Same feature list as the workspace, so a missing feature fails here too.
FEATURES="$(python3 - "$ROOT/Cargo.toml" <<'PY'
import re, sys
s = open(sys.argv[1]).read()
m = re.search(r'^windows = \{[^}]*features = \[(.*?)\]', s, re.S | re.M)
print(",".join(re.findall(r'"[^"]+"', m.group(1))))
PY
)"
CRATES="windows-0.62.2 windows-collections-0.3.2 windows-core-0.62.2 windows-future-0.3.2 windows-link-0.2.1 windows-numerics-0.3.1 windows-result-0.4.1 windows-strings-0.5.1 windows-threading-0.2.1"

(cd "$ROOT" && cargo fetch -q)
mkdir -p "$WORK/patched"
PATCH=""
for c in $CRATES; do
  if [ ! -d "$WORK/patched/$c" ]; then
    cp -r "$REG$c" "$WORK/patched/$c"
    chmod -R u+w "$WORK/patched/$c"
    find "$WORK/patched/$c/src" -name '*.rs' -exec sed -i -E \
      's/cfg\(not\(windows\)\)/cfg(any())/g; s/cfg\(windows\)/cfg(all())/g; s/target_os = "windows"/all()/g' {} +
  fi
  PATCH+="${c%-*} = { path = \"$WORK/patched/$c\" }"$'\n'
done
if [ ! -f "$WORK/patched/.done" ]; then
L="$WORK/patched/windows-link-0.2.1/src/lib.rs"
python3 - "$L" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
s = s.replace('#[cfg(all(windows, target_arch = "x86"))]', '#[cfg(any())]')
s = s.replace('#[cfg(all(windows, not(target_arch = "x86")))]', '#[cfg(any())]')
i = s.rindex('#[cfg(any())]'); s = s[:i] + '#[cfg(all())]' + s[i + len('#[cfg(any())]'):]
open(p, 'w').write(s)
PY
H="$WORK/patched/windows-strings-0.5.1/src/hstring.rs"
sed -i 's/std::os::windows::ffi::OsStringExt::from_wide(self)/std::ffi::OsString::from(String::from_utf16_lossy(self))/; s/std::os::windows::ffi::OsStrExt::encode_wide(value),/value.to_string_lossy().encode_utf16(),/; s/\.eq(std::os::windows::ffi::OsStrExt::encode_wide(other))/.eq(other.to_string_lossy().encode_utf16())/' "$H"
touch "$WORK/patched/.done"
fi

mkdir -p "$WORK/fluent/src" "$WORK/manager/src"
cat > "$WORK/fluent/Cargo.toml" <<TOML
[package]
name = "wincheck-fluent"
version = "0.1.0"
edition = "2021"
[dependencies]
nlm-fluent = { path = "$ROOT/crates/nlm-fluent" }
windows = { version = "0.62", features = [$FEATURES] }
[patch.crates-io]
$PATCH
TOML
cat > "$WORK/fluent/src/lib.rs" <<RS
#![allow(dead_code)]
pub use nlm_fluent::{anim, canvas, color, flyout, frame, metrics, textinput, theme, widgets, Rect};
#[path = "$ROOT/crates/nlm-fluent/src/win.rs"]
pub mod win;
RS
# nlm-ipc's Windows pipe module needs tokio's named pipes; this shim re-exports the real crate
# and adds a pipe module with the same signatures.
mkdir -p "$WORK/ipc/src"
cat > "$WORK/ipc/Cargo.toml" <<TOML
[package]
name = "wincheck-ipc"
version = "0.1.0"
edition = "2021"
[lib]
name = "nlm_ipc"
[dependencies]
real = { path = "$ROOT/crates/nlm-ipc", package = "nlm-ipc" }
tokio = { version = "1", features = ["full"] }
TOML
cat > "$WORK/ipc/src/lib.rs" <<'RS'
pub use real::*;
pub mod pipe {
    pub fn pipe_name(_dev: bool) -> String { String::new() }
    pub async fn connect(_name: &str) -> std::io::Result<tokio::io::DuplexStream> { Ok(tokio::io::duplex(64).0) }
}
RS
M="$ROOT/crates/nlm-manager/src"
cat > "$WORK/manager/Cargo.toml" <<TOML
[package]
name = "wincheck-manager"
version = "0.1.0"
edition = "2021"
[dependencies]
nlm-core = { path = "$ROOT/crates/nlm-core" }
nlm-fluent = { path = "$WORK/fluent", package = "wincheck-fluent" }
nlm-ipc = { path = "$WORK/ipc", package = "wincheck-ipc" }
serde_json = "1"
tokio = { version = "1", features = ["full"] }
windows = { version = "0.62", features = [$FEATURES] }
[patch.crates-io]
$PATCH
TOML
# Harness main.rs = the real main.rs with module paths pointing at the sources and
# cfg(windows) switched on, so dead code is reported exactly as on Windows.
harness_main() {
  awk -v M="$1" '
    /windows_subsystem/ || /^#\[cfg(_attr)?\(windows/ || /^#\[cfg_attr\(not\(windows\)/ { next }
    /^#\[cfg\(not\(windows\)\)\]/ { skip = 1; next }
    skip { if ($0 ~ /^}/) skip = 0; next }
    /^mod [a-z_]+;/ { name = $2; sub(/;/, "", name); print "#[path = \"" M "/" name ".rs\"] mod " name ";"; next }
    { print }' "$1/${3:-main.rs}" > "$2"
}
harness_main "$M" "$WORK/manager/src/main.rs"

# Installer: same approach; its build script (payload packing) is the real one.
I="$ROOT/crates/nlm-installer"
mkdir -p "$WORK/installer/src"
cat > "$WORK/installer/Cargo.toml" <<TOML
[package]
name = "wincheck-installer"
version = "0.1.0"
edition = "2021"
build = "$I/build.rs"
[dependencies]
miniz_oxide = "0.8"
windows = { version = "0.62", features = [$FEATURES] }
[build-dependencies]
miniz_oxide = "0.8"
[patch.crates-io]
$PATCH
TOML
harness_main "$I/src" "$WORK/installer/src/main.rs"

# nlm-cli: real main.rs (its Windows-only run() talks to the service), pipe shim as above.
C="$ROOT/crates/nlm-cli/src"
mkdir -p "$WORK/cli/src"
cat > "$WORK/cli/Cargo.toml" <<TOML
[package]
name = "wincheck-cli"
version = "0.1.0"
edition = "2021"
[dependencies]
nlm-core = { path = "$ROOT/crates/nlm-core" }
nlm-ipc = { path = "$WORK/ipc", package = "wincheck-ipc" }
nlm-netcfg = { path = "$WORK/netcfg", package = "wincheck-netcfg" }
nlm-dhcp = { path = "$ROOT/crates/nlm-dhcp" }
dhcproto = "0.15"
serde_json = "1"
tokio = { version = "1", features = ["full"] }
[patch.crates-io]
$PATCH
TOML
harness_main "$C" "$WORK/cli/src/main.rs"

# nlm-netcfg (library): lib.rs transformed the same way.
N="$ROOT/crates/nlm-netcfg/src"
mkdir -p "$WORK/netcfg/src"
cat > "$WORK/netcfg/Cargo.toml" <<TOML
[package]
name = "wincheck-netcfg"
version = "0.1.0"
edition = "2021"
[lib]
name = "nlm_netcfg"
[dependencies]
nlm-core = { path = "$ROOT/crates/nlm-core" }
windows = { version = "0.62", features = [$FEATURES] }
[patch.crates-io]
$PATCH
TOML
harness_main "$N" "$WORK/netcfg/src/lib.rs" lib.rs
FILTER='ambiguous import|windows-result-|hints.mostly|generated [0-9]+ warning|payload is empty'
status=0
for d in fluent manager installer netcfg cli; do
  echo "==> $d"
  out=$(cd "$WORK/$d" && cargo clippy -q -- -D warnings 2>&1) || status=1
  echo "$out" | grep -Ev "$FILTER" | grep -E '^(error|warning)|-->' || true
done
[ $status -eq 0 ] && echo "wincheck: ok" || { echo "wincheck: FAILED"; exit 1; }
