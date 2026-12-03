# Builds the program files, then the installer that embeds them, and copies it to
# dist\NasLanManager-Setup-<version>-<arch>.exe with a .sha256 file next to it. Releases are
# signed afterwards by release-manifest.ps1 (minisign .sig + latest.json, see
# docs/updates.zh-TW.md); the updater checks that signature, not the .sha256 file.
#   scripts\build-installer.ps1               (release, x64)
#   scripts\build-installer.ps1 -Debug        (debug build, for quick local tests)
param([switch]$Debug)
$Arch = 'x64'
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root

# Programs running from the build folder lock their exe and the build fails half-way.
$meta = cargo metadata --format-version 1 --no-deps | ConvertFrom-Json
$targetDir = [IO.Path]::GetFullPath($meta.target_directory)
$running = Get-Process nlm-service, nlm-manager, nlm-cli -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith($targetDir, [StringComparison]::OrdinalIgnoreCase) }
$svc = Get-CimInstance Win32_Service -Filter "Name='NasLanManager'" -ErrorAction SilentlyContinue
$svcFromTarget = $svc -and $svc.PathName -and $svc.PathName.Trim('"').StartsWith($targetDir, [StringComparison]::OrdinalIgnoreCase)
if ($running -or $svcFromTarget) {
    Write-Host 'These run from the build folder and lock their files:' -ForegroundColor Red
    $running | ForEach-Object { Write-Host "  PID $($_.Id)  $($_.Path)" }
    if ($svcFromTarget) {
        Write-Host "  service NasLanManager -> $($svc.PathName)"
        Write-Host '  remove it (elevated): nlm-service.exe --uninstall   (the exe in the build folder)'
    }
    Write-Host 'Stop them (Ctrl+C the console service, exit the tray icon) and run again.'
    exit 1
}

$profileArgs = @()
$profileName = 'debug'
if (-not $Debug) { $profileArgs = @('--release'); $profileName = 'release' }
$outDir = Join-Path $targetDir $profileName

Write-Host "==> program files ($profileName)"
cargo build @profileArgs -p nlm-service -p nlm-manager -p nlm-cli
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "==> installer"
# Where the program files are (cargo's build-dir may differ from the target dir, so the
# build script is told explicitly); a new stamp makes it pack them again.
$env:NLM_PAYLOAD_DIR = $outDir
$env:NLM_PACK_STAMP = [DateTime]::UtcNow.Ticks
cargo build @profileArgs -p nlm-installer
$code = $LASTEXITCODE
Remove-Item Env:NLM_PACK_STAMP, Env:NLM_PAYLOAD_DIR
if ($code -ne 0) { exit 1 }

# The target folder may be configured elsewhere (CARGO_TARGET_DIR, .cargo/config).
$exe = Join-Path $outDir 'nlm-installer.exe'
$version = ($meta.packages | Where-Object { $_.name -eq 'nlm-installer' }).version
New-Item -ItemType Directory -Force -Path (Join-Path $root 'dist') | Out-Null
$out = Join-Path $root "dist\NasLanManager-Setup-$version-$Arch.exe"
Copy-Item -LiteralPath $exe -Destination $out -Force
$mb = [math]::Round((Get-Item $out).Length / 1MB, 1)
# The embedded files are at least as large as the service alone (compressed); a much smaller
# installer means the payload is missing.
$minBytes = [math]::Floor((Get-Item (Join-Path $outDir 'nlm-service.exe')).Length / 4)
if ((Get-Item $out).Length -lt $minBytes) {
    Write-Host "==> $out ($mb MB) looks empty: the program files were not embedded" -ForegroundColor Red
    exit 1
}
Write-Host "==> $out ($mb MB)" -ForegroundColor Green
# Checksum for people checking by hand ("<hash>  <file name>", like sha256sum).
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $out).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$out.sha256" -Value "$hash  $(Split-Path -Leaf $out)" -Encoding ascii
Write-Host "==> $out.sha256" -ForegroundColor Green
