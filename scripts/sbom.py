#!/usr/bin/env python3
"""Writes assets/sbom.json: the software bill of materials of the Windows product.

For each program shipped by the installer, `cargo tree` for x86_64-pc-windows-msvc lists the
crates compiled into it ("runtime") and the ones only used to build it ("build"). Every other
package in Cargo.lock (tests, other platforms) is listed as "excluded", so the test
`sbom::tests::matches_cargo_lock` notices when Cargo.lock changed without a new SBOM.
Resources that are not crates (the SQLite3 Multiple Ciphers C library, fonts, keys, ported
code) are listed by hand in RESOURCES.

Run after changing dependencies:  python3 scripts/sbom.py
"""
import json
import pathlib
import re
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"
PRODUCTS = ["nlm-service", "nlm-manager", "nlm-cli", "nlm-installer"]

# Not crates: (name, version, license, kind, where it comes from / what it is for).
RESOURCES = [
    {
        "name": "SQLite3 Multiple Ciphers",
        "version": "from sqlite3mc-src (see vendor/README.zh-TW.md)",
        "license": "MIT",
        "kind": "library",
        "source": "C amalgamation compiled into nlm-service (encrypted notification database)",
    },
    {
        "name": "Segoe Fluent Icons / Segoe UI",
        "version": "Windows 11",
        "license": "Microsoft (part of Windows, not shipped)",
        "kind": "font",
        "source": "used from the system for icons and text",
    },
    {
        "name": "Release signing public key (minisign, Ed25519)",
        "version": "assets/*.pub",
        "license": "project",
        "kind": "key",
        "source": "embedded in nlm-core; verifies update installers",
    },
]


def tree(product: str, edges: str) -> dict:
    out = subprocess.run(
        ["cargo", "tree", "--target", TARGET, "-e", edges, "-p", product, "--prefix", "none",
         "--format", "{p}\t{l}\t{r}"],
        cwd=ROOT, check=True, capture_output=True, text=True).stdout
    found = {}
    for line in out.splitlines():
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        m = re.match(r"(\S+) v(\S+)(?: \((.*)\))?", parts[0])
        if not m:
            continue
        name, version, where = m.group(1), m.group(2), (m.group(3) or "")
        rest = parts[2].replace(" (*)", "").strip()
        found[(name, version)] = {
            "name": name,
            "version": version,
            "license": parts[1].replace(" (*)", "").strip() or "unknown",
            "repository": rest,
            "source": "workspace" if "/crates/" in where else ("vendored" if "/vendor/" in where else "crates.io"),
        }
    return found


def lock_packages() -> set:
    text = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    return set(re.findall(r'\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"', text))


def main() -> None:
    runtime, everything = {}, {}
    used_by = {}
    for p in PRODUCTS:
        r = tree(p, "normal")
        for k, v in r.items():
            runtime[k] = v
            used_by.setdefault(k, set()).add(p)
        everything.update(tree(p, "normal,build"))
    components = []
    for k, v in sorted(everything.items()):
        c = dict(v)
        c["scope"] = "runtime" if k in runtime else "build"
        c["used_by"] = sorted(used_by.get(k, []))
        components.append(c)
    lock = lock_packages()
    excluded = sorted(f"{n} {v}" for (n, v) in lock if (n, v) not in everything)
    doc = {
        "format": "NasLanManager SBOM 1 (CycloneDX export: nlm-cli sbom)",
        "target": TARGET,
        "products": PRODUCTS,
        "components": components,
        "resources": RESOURCES,
        "excluded": excluded,
    }
    path = ROOT / "assets" / "sbom.json"
    path.write_text(json.dumps(doc, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    print(f"{path}: {len(components)} crates "
          f"({sum(c['scope'] == 'runtime' for c in components)} runtime), {len(excluded)} excluded")


if __name__ == "__main__":
    main()
