# Builds the program files, then the installer that embeds them, and copies it to
# dist\NasLanManager-Setup-<version>-<arch>.exe with a .sha256 file next to it. Releases are
# signed afterwards by the release workflow; the updater checks that signature, not the
# .sha256 file.
#   scripts\build-installer.ps1               (release, x64)
#   scripts\build-installer.ps1 -Debug        (debug build, for quick local tests)
param([switch]$Debug)
$Arch = 'x64'
$ErrorActionPreference = 'Stop'

# Reading x64 PE files: enough to see what the loader does with a program before main.
function Read-Pe([string]$Path) {
    $b = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    $opt = $pe + 24
    if ([BitConverter]::ToUInt32($b, $pe) -ne 0x4550 -or [BitConverter]::ToUInt16($b, $opt) -ne 0x20B) { throw "not an x64 PE file: $Path" }
    $first = $opt + [BitConverter]::ToUInt16($b, $pe + 20)
    $sections = @(for ($i = 0; $i -lt [BitConverter]::ToUInt16($b, $pe + 6); $i++) {
        $s = $first + 40 * $i
        [pscustomobject]@{ Rva = [BitConverter]::ToUInt32($b, $s + 12); Size = [BitConverter]::ToUInt32($b, $s + 16); Raw = [BitConverter]::ToUInt32($b, $s + 20) }
    })
    [pscustomobject]@{ Path = $Path; Bytes = $b; Directories = $opt + 112; Sections = $sections }
}
function Get-PeOffset($Pe, [uint32]$Rva) {
    foreach ($s in $Pe.Sections) { if ($Rva -ge $s.Rva -and $Rva -lt $s.Rva + $s.Size) { return [int]($Rva - $s.Rva + $s.Raw) } }
    throw "address $Rva is outside the sections: $($Pe.Path)"
}
function Get-PeDirectory($Pe, [int]$Index) { [BitConverter]::ToUInt32($Pe.Bytes, $Pe.Directories + 8 * $Index) }
function Get-PeText($Pe, [int]$Offset) { [Text.Encoding]::ASCII.GetString($Pe.Bytes, $Offset, [Array]::IndexOf($Pe.Bytes, [byte]0, $Offset) - $Offset) }

# The imported DLLs (delay-loaded ones too) with their functions ("#7" for ordinal 7).
function Get-PeImports($Pe) {
    $b = $Pe.Bytes
    foreach ($table in @(@(1, 20, 12, 0), @(13, 32, 4, 16))) { # directory, entry size, offsets of the DLL and function names
        $rva = Get-PeDirectory $Pe $table[0]
        if ($rva -eq 0) { continue }
        for ($e = Get-PeOffset $Pe $rva; ($name = [BitConverter]::ToUInt32($b, $e + $table[2])) -ne 0; $e += $table[1]) {
            $functions = @(for ($t = Get-PeOffset $Pe ([BitConverter]::ToUInt32($b, $e + $table[3])); ($f = [BitConverter]::ToUInt64($b, $t)) -ne 0; $t += 8) {
                if ($b[$t + 7] -band 0x80) { "#$([BitConverter]::ToUInt16($b, $t))" } else { Get-PeText $Pe ((Get-PeOffset $Pe ([uint32]$f)) + 2) }
            })
            [pscustomobject]@{ Dll = Get-PeText $Pe (Get-PeOffset $Pe $name); Functions = $functions }
        }
    }
}

# DependentLoadFlags of the load configuration.
function Get-PeLoadFlags($Pe) {
    $rva = Get-PeDirectory $Pe 10
    if ($rva -eq 0) { return 0 }
    $c = Get-PeOffset $Pe $rva
    if ([BitConverter]::ToUInt32($Pe.Bytes, $c) -lt 0x50) { return 0 }
    [BitConverter]::ToUInt16($Pe.Bytes, $c + 0x4E)
}

# Where a DLL forwards one of its functions ("DLL.function"), nothing if it does not. Throws for
# a function the DLL does not export.
function Get-PeForward($Pe, [string]$Function) {
    $b = $Pe.Bytes
    $rva = Get-PeDirectory $Pe 0
    $size = [BitConverter]::ToUInt32($b, $Pe.Directories + 4)
    $x = Get-PeOffset $Pe $rva
    if ($Function.StartsWith('#')) {
        $index = [int]$Function.Substring(1) - [BitConverter]::ToInt32($b, $x + 16)
    } else {
        if (-not $Pe.PSObject.Properties['Names']) {
            $map = New-Object 'Collections.Generic.Dictionary[string,int]' ([StringComparer]::Ordinal)
            $names = Get-PeOffset $Pe ([BitConverter]::ToUInt32($b, $x + 32))
            $ordinals = Get-PeOffset $Pe ([BitConverter]::ToUInt32($b, $x + 36))
            for ($i = 0; $i -lt [BitConverter]::ToInt32($b, $x + 24); $i++) {
                $map[(Get-PeText $Pe (Get-PeOffset $Pe ([BitConverter]::ToUInt32($b, $names + 4 * $i))))] = [BitConverter]::ToUInt16($b, $ordinals + 2 * $i)
            }
            $Pe | Add-Member -NotePropertyName Names -NotePropertyValue $map
        }
        if (-not $Pe.Names.ContainsKey($Function)) { throw "$($Pe.Path) does not export $Function" }
        $index = $Pe.Names[$Function]
    }
    if ($index -lt 0 -or $index -ge [BitConverter]::ToInt32($b, $x + 20)) { throw "$($Pe.Path) does not export $Function" }
    $target = [BitConverter]::ToUInt32($b, (Get-PeOffset $Pe ([BitConverter]::ToUInt32($b, $x + 28))) + 4 * $index)
    # An address inside the export directory is the text of a forwarder.
    if ($target -ge $rva -and $target -lt $rva + $size) { Get-PeText $Pe (Get-PeOffset $Pe $target) }
}

# DependentLoadFlags does not cover a function that a system DLL forwards to another DLL: the
# loader looks for that one next to the program too (advapi32!SystemFunction036 -> CRYPTBASE).
# Returns the imports that end up in a DLL that is not a known one (KnownDLLs are never searched
# for), judged by the export tables of this Windows. API set names (api-ms-*, ext-ms-*) are
# resolved by Windows itself, not searched for as files.
function Get-UnsafeForwards($Pe) {
    $key = Get-Item -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs'
    # ntdll and kernelbase are in every process before the imports are resolved.
    $known = @('ntdll', 'kernelbase') + @($key.GetValueNames() | ForEach-Object { "$($key.GetValue($_))" -replace '\.dll$', '' })
    $apiSet = '^(api|ext)-ms-'
    $loaded = @{}
    foreach ($import in Get-PeImports $Pe) {
        foreach ($function in $import.Functions) {
            $dll = $import.Dll -replace '\.dll$', ''
            $name = $function
            for ($step = 0; $dll -notmatch $apiSet; $step++) {
                if ($step -gt 8) { throw "$($import.Dll)!$function is forwarded in a circle" }
                if (-not $loaded.ContainsKey($dll)) { $loaded[$dll] = Read-Pe (Join-Path ([Environment]::SystemDirectory) "$dll.dll") }
                $forward = Get-PeForward $loaded[$dll] $name
                if (-not $forward) { break }
                $dot = $forward.LastIndexOf('.')
                $dll = $forward.Substring(0, $dot)
                $name = $forward.Substring($dot + 1)
                if ($dll -notmatch $apiSet -and $known -notcontains $dll) { "$($import.Dll)!$function -> $forward"; break }
            }
        }
    }
}

# The installer runs elevated from the downloads folder: a DLL looked up next to a program could
# be a planted one. The C runtime and the flag come from .cargo/config.toml, which RUSTFLAGS
# would replace.
function Assert-SafeDllLoading([string[]]$Names) {
    foreach ($name in $Names) {
        $pe = Read-Pe (Join-Path $outDir $name)
        $dlls = @(Get-PeImports $pe | ForEach-Object { $_.Dll })
        if ($dlls.Count -eq 0) { throw "no imports found: $name" }
        $crt = @($dlls | Where-Object { $_ -match '^(VCRUNTIME|MSVCP|ucrtbase|api-ms-win-crt-)' })
        $value = Get-PeLoadFlags $pe
        $flags = '0x{0:X}' -f $value
        if ($crt.Count -gt 0 -or $value -ne 0x800) {
            Write-Host "==> ${name}: C runtime DLLs: $(if ($crt) { $crt -join ', ' } else { 'none' }); DependentLoadFlags $flags, expected 0x800 (.cargo/config.toml not applied?)" -ForegroundColor Red
            exit 1
        }
        Write-Host "    ${name}: no C runtime DLLs, DependentLoadFlags $flags"
    }
}
function Assert-NoUnsafeForwards([string]$Name) {
    $found = @(Get-UnsafeForwards (Read-Pe (Join-Path $outDir $Name)))
    if ($found.Count -gt 0) {
        Write-Host "==> ${Name}: imports forwarded to a DLL that is searched for next to the program:" -ForegroundColor Red
        $found | ForEach-Object { Write-Host "    $_" -ForegroundColor Red }
        exit 1
    }
    Write-Host "    ${Name}: no imports forwarded to other DLLs than known ones"
}

$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root

# Programs running from the build folder lock their exe and the build fails half-way.
$meta = cargo metadata --format-version 1 --no-deps | ConvertFrom-Json
$targetDir = [IO.Path]::GetFullPath($meta.target_directory)
$version = ($meta.packages | Where-Object { $_.name -eq 'nlm-installer' }).version
$out = Join-Path $root "dist\NasLanManager-Setup-$version-$Arch.exe"
# A run that fails must not leave the output of an earlier one behind.
foreach ($old in $out, "$out.sha256") { if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old } }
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
cargo build --locked @profileArgs -p nlm-service -p nlm-manager -p nlm-cli
if ($LASTEXITCODE -ne 0) { exit 1 }
Assert-SafeDllLoading 'nlm-service.exe', 'nlm-manager.exe', 'nlm-cli.exe'

Write-Host "==> installer"
# Where the program files are (cargo's build-dir may differ from the target dir, so the
# build script is told explicitly); a new stamp makes it pack them again.
$env:NLM_PAYLOAD_DIR = $outDir
$env:NLM_PACK_STAMP = [DateTime]::UtcNow.Ticks
cargo build --locked @profileArgs -p nlm-installer
$code = $LASTEXITCODE
Remove-Item Env:NLM_PACK_STAMP, Env:NLM_PAYLOAD_DIR
if ($code -ne 0) { exit 1 }
Assert-SafeDllLoading 'nlm-installer.exe'
Assert-NoUnsafeForwards 'nlm-installer.exe'

# The target folder may be configured elsewhere (CARGO_TARGET_DIR, .cargo/config).
$exe = Join-Path $outDir 'nlm-installer.exe'
$mb = [math]::Round((Get-Item -LiteralPath $exe).Length / 1MB, 1)
# The embedded files are at least as large as the service alone (compressed); a much smaller
# installer means the payload is missing.
$minBytes = [math]::Floor((Get-Item (Join-Path $outDir 'nlm-service.exe')).Length / 4)
if ((Get-Item -LiteralPath $exe).Length -lt $minBytes) {
    Write-Host "==> $exe ($mb MB) looks empty: the program files were not embedded" -ForegroundColor Red
    exit 1
}
New-Item -ItemType Directory -Force -Path (Join-Path $root 'dist') | Out-Null
Copy-Item -LiteralPath $exe -Destination $out -Force
Write-Host "==> $out ($mb MB)" -ForegroundColor Green
# Checksum for people checking by hand ("<hash>  <file name>", like sha256sum).
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $out).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$out.sha256" -Value "$hash  $(Split-Path -Leaf $out)" -Encoding ascii
Write-Host "==> $out.sha256" -ForegroundColor Green
