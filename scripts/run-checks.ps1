# Runs the workspace checks; full output goes to checks.log next to the workspace root.
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
$log = Join-Path $root 'checks.log'
'' | Out-File -FilePath $log -Encoding utf8
$steps = @(
    @{ Name = 'cargo fmt --check'; Cmd = 'cargo fmt --all -- --check' },
    @{ Name = 'cargo clippy';      Cmd = 'cargo clippy --workspace --all-targets -- -D warnings' },
    @{ Name = 'cargo test';        Cmd = 'cargo test --workspace' }
)
# Dependencies: licenses, sources, known vulnerabilities (deny.toml).
# Install once: cargo install cargo-deny --locked
if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
    $steps += @{ Name = 'cargo deny check'; Cmd = 'cargo deny check' }
} else {
    Write-Host '==> cargo deny: not installed (cargo install cargo-deny --locked); skipped' -ForegroundColor Yellow
}
$failed = @()
foreach ($s in $steps) {
    Write-Host "==> $($s.Name)"
    "==> $($s.Name)" | Out-File -FilePath $log -Append -Encoding utf8
    $output = cmd /c "$($s.Cmd) 2>&1"
    $code = $LASTEXITCODE
    # Always UTF-8 (Tee-Object writes UTF-16 on Windows PowerShell 5).
    $output | Out-File -FilePath $log -Append -Encoding utf8
    $output | Select-String -Pattern '^(error|warning)' | Select-Object -First 20 | ForEach-Object { Write-Host "    $_" -ForegroundColor Yellow }
    if ($code -ne 0) { $failed += $s.Name; Write-Host "    FAILED" -ForegroundColor Red } else { Write-Host "    ok" -ForegroundColor Green }
}
if ($failed.Count -gt 0) { Write-Host "Failed: $($failed -join ', ') (see checks.log)" -ForegroundColor Red; exit 1 }
Write-Host 'All checks passed.' -ForegroundColor Green
