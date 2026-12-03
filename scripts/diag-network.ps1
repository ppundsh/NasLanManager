# NasLanManager - read-only network diagnostics (M1 compatibility check).
# Changes NOTHING. Run from an elevated PowerShell:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\diag-network.ps1
# The report is written next to this script as diag-network.txt; paste it back to Claude.

$ErrorActionPreference = 'Continue'
$out = Join-Path $PSScriptRoot 'diag-network.txt'
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

function Section([string]$title, [scriptblock]$body) {
    "`r`n===== $title =====" | Out-File -FilePath $out -Append -Encoding utf8
    try { & $body 2>&1 | Out-String -Width 250 | Out-File -FilePath $out -Append -Encoding utf8 }
    catch { "ERROR: $($_.Exception.Message)" | Out-File -FilePath $out -Append -Encoding utf8 }
}

"NasLanManager network diagnostics  $(Get-Date -Format s)  admin=$isAdmin" | Out-File -FilePath $out -Encoding utf8

Section 'OS' { Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version, BuildNumber, OSArchitecture }
Section 'Hyper-V features' {
    if ($isAdmin) { Get-WindowsOptionalFeature -Online | Where-Object FeatureName -match 'Hyper-V|VirtualMachinePlatform|Containers' | Select-Object FeatureName, State }
    else { 'skipped (needs admin)' }
}
Section 'Services' { Get-Service SharedAccess, winnat, hns, vmcompute, com.docker.service, CoworkVMService -ErrorAction SilentlyContinue | Select-Object Name, Status, StartType }
Section 'NetNat (WinNAT instances)' { Get-NetNat | Format-List * }
Section 'NetNat static mappings' { Get-NetNatStaticMapping }
Section 'VM switches' { if (Get-Command Get-VMSwitch -ErrorAction SilentlyContinue) { Get-VMSwitch | Select-Object Name, SwitchType, NetAdapterInterfaceDescription } else { 'Hyper-V PowerShell module not installed' } }
Section 'HNS networks' { if (Get-Command Get-HnsNetwork -ErrorAction SilentlyContinue) { Get-HnsNetwork | Select-Object Name, Type, @{n='Subnets';e={$_.Subnets.AddressPrefix -join ','}} } else { 'HNS module not available' } }
Section 'Adapters' { Get-NetAdapter -IncludeHidden | Sort-Object ifIndex | Select-Object ifIndex, Name, InterfaceDescription, Status, MacAddress, LinkSpeed }
Section 'IPv4 addresses' { Get-NetIPAddress -AddressFamily IPv4 | Sort-Object ifIndex | Select-Object ifIndex, InterfaceAlias, IPAddress, PrefixLength, PrefixOrigin }
Section 'IPv4 interfaces (forwarding / dhcp)' { Get-NetIPInterface -AddressFamily IPv4 | Sort-Object ifIndex | Select-Object ifIndex, InterfaceAlias, Forwarding, Dhcp, ConnectionState, InterfaceMetric }
Section 'Default routes' { Get-NetRoute -AddressFamily IPv4 -DestinationPrefix 0.0.0.0/0 | Select-Object ifIndex, InterfaceAlias, NextHop, RouteMetric }
Section 'Connection profiles' { Get-NetConnectionProfile | Select-Object InterfaceIndex, InterfaceAlias, Name, NetworkCategory, IPv4Connectivity }
Section 'ICS sharing per connection' {
    $m = New-Object -ComObject HNetCfg.HNetShare
    foreach ($c in $m.EnumEveryConnection) {
        $p = $m.NetConnectionProps($c); $cfg = $m.INetSharingConfigurationForINetConnection($c)
        [pscustomobject]@{ Name = $p.Name; Device = $p.DeviceName; SharingEnabled = $cfg.SharingEnabled; Type = $(if ($cfg.SharingEnabled) { @('PUBLIC','PRIVATE')[$cfg.SharingConnectionType] } else { '' }) }
    }
}
Section 'ICS registry (scope)' { Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters' -ErrorAction SilentlyContinue | Select-Object ScopeAddress, ScopeAddressBackup, StandaloneDhcpAddress }
Section 'UDP 67/68 listeners' { Get-NetUDPEndpoint -LocalPort 67, 68 -ErrorAction SilentlyContinue | Select-Object LocalAddress, LocalPort, OwningProcess, @{n='Process';e={(Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue).ProcessName}} }
Section 'Listeners on 25/514/162/80/443/3493' { Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object LocalPort -in 25,465,587,514,80,443,3493 | Select-Object LocalAddress, LocalPort, OwningProcess; Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object LocalPort -in 514,162 | Select-Object LocalAddress, LocalPort, OwningProcess }
Section 'Excluded port ranges (TCP)' { netsh interface ipv4 show excludedportrange protocol=tcp }
Section 'WSL' { wsl.exe --status; wsl.exe -l -v }
Section 'WSL config' { $f = Join-Path $env:USERPROFILE '.wslconfig'; if (Test-Path $f) { Get-Content $f } else { 'no .wslconfig' } }
Section 'Docker' { if (Get-Command docker -ErrorAction SilentlyContinue) { docker version --format '{{.Server.Os}} {{.Server.Version}}'; docker network ls } else { 'docker CLI not found' } }

Write-Host "Report written to $out"
