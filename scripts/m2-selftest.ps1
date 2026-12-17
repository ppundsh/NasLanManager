# M2-M4 self-test: switches the direct NAS link through the managed modes with the installed
# service, moves it to another subnet and back, checks the e-mail receiver (plain, STARTTLS
# with login, implicit TLS, certificate renewal), the syslog receiver (plain and TLS) and the
# sender allow list, and writes everything to selftest-<time>.log (send that file).
# Run in an elevated PowerShell in the project folder.
#
#   scripts\m2-selftest.ps1 -NasMac 00:08:9b:xx:xx:xx -IfIndex <n>
#                                           build + install, test, end in "managed + WinNAT"
#   scripts\m2-selftest.ps1 -SkipInstall    test the installed version as it is
#   scripts\m2-selftest.ps1 -Restore        end with `network revert` (ICS back as before)
#   scripts\m2-selftest.ps1 -SkipSubnet     skip the subnet move (192.168.138.x and back)
#   -NasPassword <pw> [-NasUser admin]       also log in to the QNAP and read its status
#   -NutHost <host> [-NutUps qnapups]        also watch a NUT server (no shutdown is set up)
#
# The NAS does not need to stay reachable during development (user, 2026-11-21), so by
# default the network is left in the managed + WinNAT mode at the end.
param(
    # The direct-link adapter (Get-NetAdapter) and the NAS's MAC address: this machine's.
    [Parameter(Mandatory)][int]$IfIndex,
    [string]$HostCidr = '192.168.137.1/24',
    [Parameter(Mandatory)][string]$NasMac,
    [string]$NasIp = '192.168.137.92',
    [switch]$SkipInstall,
    [switch]$Restore,
    [switch]$SkipSubnet,
    [string]$OtherCidr = '192.168.138.1/24',
    [string]$NasUser = 'admin',
    [string]$NasPassword = '',
    [string]$NutHost = '',
    [string]$NutUps = 'qnapups'
)
$ErrorActionPreference = 'Continue'
# nlm-cli prints UTF-8.
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'Run this in an elevated PowerShell (Run as administrator).' -ForegroundColor Red
    exit 1
}

$report = Join-Path $root ("selftest-{0}.log" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
$results = New-Object System.Collections.Generic.List[object]
$failed = $false

function Log([string]$t) {
    $t | Out-File -FilePath $report -Append -Encoding utf8
    Write-Host $t
}

function Check([string]$name, [bool]$ok, [string]$detail = '') {
    $results.Add([pscustomobject]@{ Name = $name; Ok = $ok })
    if ($ok) { Log "[PASS] $name $detail" } else { Log "[FAIL] $name $detail"; $script:failed = $true }
}

# Not "Cli": that is a built-in alias of Clear-Item, and aliases win over functions.
function RunCli([string[]]$a) {
    # The NAS account never goes into the report.
    $shown = $a | ForEach-Object { if (($NasPassword -and $_ -eq $NasPassword) -or ($NasPassword -and $NasUser -and $_ -eq $NasUser)) { '********' } else { $_ } }
    Log ('> nlm-cli ' + ($shown -join ' '))
    $out = & $script:cli @a 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    foreach ($line in $out) { Log "    $line" }
    return [pscustomobject]@{ Code = $code; Text = ($out -join "`n") }
}

# SMTP settings for SetMode.
function Smtp([bool]$on = $true, [int]$port = 25, [string]$security = 'none', [bool]$auth = $false) {
    return [pscustomobject]@{ enabled = $on; port = $port; security = $security; require_auth = $auth; username = 'selftest' }
}

# Writes the configuration for a mode / host address / receivers and saves it.
# $local: allow this PC as a sender (the tests send from here; off by default in the product).
# $v3Auth: '' = no SNMPv3 user, else none / md5 / sha (user 'selftest'); $community: accept v1/v2c.
function SetMode([string]$mode, [string]$cidr = $HostCidr, $smtp = (Smtp), [bool]$syslog = $true, [string]$rangeEnd = '', [bool]$local = $true, [bool]$syslogTls = $false, [string]$v3Auth = '', [string]$v3Priv = 'none', [bool]$community = $true, [bool]$webhook = $false, [bool]$webhookTls = $false) {
    $c = (& $script:cli config | Out-String | ConvertFrom-Json)
    $parts = $cidr.Split('/')
    $octets = $parts[0].Split('.')
    $net3 = '{0}.{1}.{2}' -f $octets[0], $octets[1], $octets[2]
    $c.network.mode = $mode
    $c.network.interface_id = (Get-NetAdapter -InterfaceIndex $IfIndex).InterfaceGuid
    $c.network.host_address = $parts[0]
    $c.network.prefix_len = [int]$parts[1]
    $c.network.dhcp.range_start = "$net3.100"
    $c.network.dhcp.range_end = $(if ($rangeEnd) { $rangeEnd } else { "$net3.199" })
    $c.network.dhcp.lease_secs = 600
    $c.network.dhcp.reservations = @(@{ mac = $NasMac; ip = (NasIpIn $cidr); label = 'NAS' })
    $sys = [pscustomobject]@{ enabled = $syslog; port = $(if ($syslogTls) { 6514 } else { 514 }); min_severity = 'warning'; tls = $syslogTls }
    $senders = [pscustomobject]@{ fixed_devices = $true; extra = @(); allow_local = $local; verify_mac = $true }
    $v3 = [pscustomobject]@{ user = $(if ($v3Auth) { 'selftest' } else { '' }); auth = $(if ($v3Auth) { $v3Auth } else { 'none' }); privacy = $v3Priv }
    $snmp = [pscustomobject]@{ enabled = $syslog; port = 162; accept_community = $community; community = 'public'; v3 = $v3; min_severity = 'warning' }
    $hook = [pscustomobject]@{ enabled = $webhook; port = 8088; tls = $webhookTls; require_token = $true; min_severity = 'info' }
    $ntp = [pscustomobject]@{ enabled = $syslog; port = 123 }
    foreach ($kv in @(@('smtp', $smtp), @('syslog', $sys), @('senders', $senders), @('snmp', $snmp), @('webhook', $hook), @('ntp', $ntp))) {
        if ($c.PSObject.Properties.Name -contains $kv[0]) { $c.($kv[0]) = $kv[1] }
        else { $c | Add-Member -NotePropertyName $kv[0] -NotePropertyValue $kv[1] }
    }
    $file = Join-Path $env:TEMP 'nlm-selftest-config.json'
    # No BOM (PowerShell 5 Set-Content would add one).
    [IO.File]::WriteAllText($file, ($c | ConvertTo-Json -Depth 10))
    return (RunCli @('config', 'set', $file))
}

# The NAS address with the same last octet in the subnet of $cidr.
function NasIpIn([string]$cidr) {
    $o = $cidr.Split('/')[0].Split('.')
    return '{0}.{1}.{2}.{3}' -f $o[0], $o[1], $o[2], $NasIp.Split('.')[3]
}

function WaitLease([int]$seconds, [string]$ip = $NasIp) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        $t = (& $script:cli dhcp 2>&1 | Out-String)
        if ($t -match "lease\s+$([regex]::Escape($ip))\s") { return $true }
        Start-Sleep 3
    }
    return $false
}

# One HTTP request; returns the status code (0 when there was no answer).
function Http([string]$method, [string]$url, [string]$body = '', [hashtable]$headers = @{}, [string]$ctype = 'application/json') {
    Log "> HTTP $method $url"
    [Net.ServicePointManager]::ServerCertificateValidationCallback = { $true }
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    try {
        $p = @{ UseBasicParsing = $true; Method = $method; Uri = $url; Headers = $headers; TimeoutSec = 15 }
        if ($method -ne 'GET') { $p.Body = [Text.Encoding]::UTF8.GetBytes($body); $p.ContentType = $ctype }
        $r = Invoke-WebRequest @p
        Log "    $($r.StatusCode) $($r.Content)"
        return [int]$r.StatusCode
    } catch {
        $code = 0
        if ($_.Exception.Response) { $code = [int]$_.Exception.Response.StatusCode }
        Log "    $code $($_.Exception.Message)"
        return $code
    } finally {
        [Net.ServicePointManager]::ServerCertificateValidationCallback = $null
    }
}

# Replaces one top-level part of the configuration (forward, ups, nas) and saves it.
function SetPart([string]$name, $value) {
    $c = (& $script:cli config | Out-String | ConvertFrom-Json)
    if ($c.PSObject.Properties.Name -contains $name) { $c.$name = $value }
    else { $c | Add-Member -NotePropertyName $name -NotePropertyValue $value }
    $file = Join-Path $env:TEMP 'nlm-selftest-config.json'
    [IO.File]::WriteAllText($file, ($c | ConvertTo-Json -Depth 12))
    return (RunCli @('config', 'set', $file))
}

function CountFound([string]$text) {
    $t = (& $script:cli list --text $text 2>&1 | Out-String)
    return ([regex]::Matches($t, [regex]::Escape($text))).Count
}

function ForwardCount([string]$channel, [string]$what) {
    $t = (& $script:cli forward 2>&1 | Out-String)
    if ($t -match ("(?m)^" + [regex]::Escape($channel) + "\s+pending (\d+)\s+sent (\d+)\s+failed (\d+)")) {
        switch ($what) { 'pending' { return [int]$Matches[1] } 'sent' { return [int]$Matches[2] } default { return [int]$Matches[3] } }
    }
    return -1
}

function SnmpRefused() {
    $t = (& $script:cli snmp 2>&1 | Out-String)
    if ($t -match 'refused\s+(\d+)') { return [int]$Matches[1] }
    return 0
}

function SmtpState() {
    return (& $script:cli smtp 2>&1 | Out-String)
}

# Sends a test mail to the receiver the way a NAS would. -tls: STARTTLS (the self-signed
# certificate is accepted for this call only).
function SendMail([string]$server, [string]$subject, [int]$port = 25, [switch]$tls, [string]$user = '', [string]$pass = '') {
    $old = [Net.ServicePointManager]::ServerCertificateValidationCallback
    try {
        $args2 = @{
            SmtpServer = $server; Port = $port; From = 'selftest@naslanmanager'; To = 'me@pc'
            Subject = $subject; Body = "NasLanManager self-test`r`n$(Get-Date -Format s)"; Encoding = [Text.Encoding]::UTF8
            ErrorAction = 'Stop'
        }
        if ($tls) {
            [Net.ServicePointManager]::ServerCertificateValidationCallback = { $true }
            $args2.UseSsl = $true
        }
        if ($user) {
            $sec = ConvertTo-SecureString $pass -AsPlainText -Force
            $args2.Credential = New-Object Management.Automation.PSCredential($user, $sec)
        }
        Send-MailMessage @args2
        return $true
    } catch {
        Log "    send failed: $($_.Exception.Message)"
        return $false
    } finally {
        [Net.ServicePointManager]::ServerCertificateValidationCallback = $old
    }
}

# Implicit TLS: handshake, then the 220 banner (Send-MailMessage cannot do port 465).
function TlsBanner([string]$server, [int]$port) {
    try {
        $tcp = New-Object Net.Sockets.TcpClient($server, $port)
        $ssl = New-Object Net.Security.SslStream($tcp.GetStream(), $false, { $true })
        $ssl.AuthenticateAsClient($server)
        $r = New-Object IO.StreamReader($ssl)
        $line = $r.ReadLine()
        Log "    $line ($($ssl.SslProtocol))"
        $tcp.Close()
        return $line -like '220 *'
    } catch {
        Log "    TLS failed: $($_.Exception.Message)"
        return $false
    }
}

function SendSyslogTls([string]$server, [int]$port, [string]$line) {
    try {
        $tcp = New-Object Net.Sockets.TcpClient($server, $port)
        $ssl = New-Object Net.Security.SslStream($tcp.GetStream(), $false, { $true })
        $ssl.AuthenticateAsClient($server)
        $bytes = [Text.Encoding]::UTF8.GetBytes($line)
        $frame = [Text.Encoding]::ASCII.GetBytes("$($bytes.Length) ") + $bytes
        $ssl.Write($frame, 0, $frame.Length)
        $ssl.Flush()
        Start-Sleep -Milliseconds 300
        $tcp.Close()
        return $true
    } catch {
        Log "    TLS syslog failed: $($_.Exception.Message)"
        return $false
    }
}

function CertFingerprint() {
    $t = (& $script:cli cert 2>&1 | Out-String)
    if ($t -match 'sha-256\s+(\S+)') { return $Matches[1] }
    return ''
}

# Any notification whose title or body contains $text (the list prints titles only).
function WaitFound([string]$text) {
    for ($i = 0; $i -lt 10; $i++) {
        if ((& $script:cli list --text $text --limit 5 2>&1 | Out-String).Trim() -ne '') { return $true }
        Start-Sleep 1
    }
    return $false
}

function WaitNotification([string]$text) {
    for ($i = 0; $i -lt 10; $i++) {
        if ((& $script:cli list --text $text --limit 5 2>&1 | Out-String) -match [regex]::Escape($text)) { return $true }
        Start-Sleep 1
    }
    return $false
}

function WaitListening([string]$what) {
    for ($i = 0; $i -lt 10; $i++) {
        if ((& $script:cli $what 2>&1 | Out-String) -match 'state\s+listening') { return $true }
        Start-Sleep 2
    }
    return $false
}

function SendSyslog([string]$server, [string]$line, [switch]$tcp) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($line)
    if ($tcp) {
        $c = New-Object Net.Sockets.TcpClient($server, 514)
        $s = $c.GetStream()
        $frame = [Text.Encoding]::ASCII.GetBytes("$($bytes.Length) ") + $bytes
        $s.Write($frame, 0, $frame.Length)
        $c.Close()
    } else {
        $u = New-Object Net.Sockets.UdpClient
        [void]$u.Send($bytes, $bytes.Length, $server, 514)
        $u.Close()
    }
}

Log "NasLanManager M2-M4 self-test  $(Get-Date -Format s)"
Log "adapter $IfIndex  host $HostCidr  NAS $NasMac -> $NasIp  restore=$Restore"

# --- build / install ---------------------------------------------------------------------
$meta = cargo metadata --format-version 1 --no-deps | ConvertFrom-Json
$targetDir = [IO.Path]::GetFullPath($meta.target_directory)
$version = ($meta.packages | Where-Object { $_.name -eq 'nlm-installer' }).version
$script:cli = Join-Path $targetDir 'debug\nlm-cli.exe'
if (-not $SkipInstall) {
    Log '== build and install'
    # A separate PowerShell: build-installer.ps1 stops on errors, and PowerShell 5 turns
    # cargo's progress lines on stderr into errors once they are captured here.
    $builder = Join-Path $root 'scripts\build-installer.ps1'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $builder -Debug 2>&1 | ForEach-Object { Log "    $_" }
    Check 'installer built' ($LASTEXITCODE -eq 0)
    if ($LASTEXITCODE -ne 0) { Log 'build failed; see above'; exit 1 }
    $setup = Join-Path $root "dist\NasLanManager-Setup-$version-x64.exe"
    $p = Start-Process -FilePath $setup -ArgumentList '--quiet' -Wait -PassThru
    Check 'installed' ($p.ExitCode -eq 0) "(exit $($p.ExitCode))"
} else {
    cargo build -q -p nlm-cli
}
$svc = Get-Service NasLanManager -ErrorAction SilentlyContinue
Check 'service running' ($svc -and $svc.Status -eq 'Running')

if (-not $failed) {
    Log '== state before'
    RunCli @('network') | Out-Null
    RunCli @('dhcp') | Out-Null

    # --- managed + WinNAT ----------------------------------------------------------------
    Log '== managed + WinNAT'
    Check 'config saved' ((SetMode 'managed_with_nat').Code -eq 0)
    $r = RunCli @('network', 'apply')
    Check 'network apply (WinNAT)' ($r.Code -eq 0)
    # Reconnects only when the address changes (not when it was already in place).
    Check 'adapter reconnected if needed' (($r.Text -match [char]0x21BB) -or ($r.Text -notmatch [regex]::Escape($HostCidr)))
    Check 'NAS got its lease' (WaitLease 90)
    Check 'NAS answers ping' (Test-Connection $NasIp -Count 2 -Quiet)
    Check 'NetNat exists' ($null -ne (Get-NetNat -Name 'NasLanManager-NAT' -ErrorAction SilentlyContinue))
    Check 'firewall rule exists' ($null -ne (Get-NetFirewallRule -DisplayName 'NasLanManager-DHCP' -ErrorAction SilentlyContinue))

    # --- receivers (on since the first SetMode) ---------------------------------------------
    Log '== e-mail receiver, plain'
    $hostIp = $HostCidr.Split('/')[0]
    $stamp = Get-Date -Format 'HHmmss'
    foreach ($rule in @('NasLanManager-SMTP', 'NasLanManager-Syslog-UDP', 'NasLanManager-Syslog-TCP')) {
        Check "firewall rule $rule exists" ($null -ne (Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue))
    }
    Check 'SMTP listening' (WaitListening 'smtp')
    $subject = "[Warning] NasLanManager self-test $stamp"
    Check 'test mail sent' (SendMail $hostIp $subject)
    Check 'mail stored as a notification' (WaitNotification $subject)

    Log '== allow list: this PC is not an allowed sender by default'
    Check 'config saved (this PC not allowed)' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $false).Code -eq 0)
    Start-Sleep 2
    Check 'mail from a sender not on the list refused' (-not (SendMail $hostIp "refused $stamp" 25))
    Check 'refusal counted' ((& $cli smtp | Out-String) -match 'refused\s+[1-9]')
    Check 'refusal reported in the notification center' (WaitFound "$hostIp ")
    SendSyslog $hostIp "<11>evil: syslog-refused-$stamp"
    Start-Sleep 1
    Check 'syslog from a sender not on the list dropped' (-not ((& $cli list --text "syslog-refused-$stamp" 2>&1 | Out-String) -match "syslog-refused-$stamp"))
    Check 'config saved (this PC allowed again)' ((SetMode 'managed_with_nat').Code -eq 0)
    Start-Sleep 2

    Log '== e-mail receiver, STARTTLS on 587 with a login'
    Check 'password stored' ((RunCli @('smtp', 'password', 'selftest-pw')).Code -eq 0)
    Check 'config saved' ((SetMode 'managed_with_nat' $HostCidr (Smtp $true 587 'start_tls' $true)).Code -eq 0)
    $r = RunCli @('network', 'apply')
    Check 'SMTP rule moved to 587' (($r.Code -eq 0) -and ($r.Text -match 'TCP 587'))
    Check 'SMTP listening (STARTTLS)' (WaitListening 'smtp')
    RunCli @('smtp') | Out-Null
    Check 'wrong password refused' (-not (SendMail $hostIp "wrong $stamp" 587 -tls 'selftest' 'nope'))
    Check 'no login refused' (-not (SendMail $hostIp "anonymous $stamp" 587 -tls))
    $subject = "[Error] NasLanManager STARTTLS self-test $stamp"
    Check 'mail over STARTTLS with login sent' (SendMail $hostIp $subject 587 -tls 'selftest' 'selftest-pw')
    Check 'STARTTLS mail stored' (WaitNotification $subject)

    Log '== e-mail receiver, implicit TLS on 465'
    Check 'config saved' ((SetMode 'managed_with_nat' $HostCidr (Smtp $true 465 'tls' $true)).Code -eq 0)
    Check 'network apply' ((RunCli @('network', 'apply')).Code -eq 0)
    Check 'SMTP listening (TLS)' (WaitListening 'smtp')
    Check 'TLS handshake and banner on 465' (TlsBanner $hostIp 465)
    RunCli @('cert') | Out-Null
    $fp1 = CertFingerprint
    Check 'certificate info' ($fp1 -ne '')
    Check 'certificate renewed on request' ((RunCli @('cert', 'renew')).Code -eq 0)
    $fp2 = CertFingerprint
    Check 'new fingerprint' (($fp2 -ne '') -and ($fp2 -ne $fp1))
    Start-Sleep 3
    Check 'TLS still works with the new certificate' (TlsBanner $hostIp 465)
    Check 'renewal reported in the notification center' (WaitFound $fp2.Substring(0, [Math]::Min(23, $fp2.Length)))

    Log '== syslog receiver'
    Check 'syslog listening' (WaitListening 'syslog')
    SendSyslog $hostIp "<12>Nov 22 00:00:00 selftest raid: syslog-udp-$stamp degraded"
    SendSyslog $hostIp "<11>selftest-app: syslog-tcp-$stamp failed" -tcp
    SendSyslog $hostIp "<14>selftest-app: syslog-info-$stamp routine"
    Check 'UDP syslog stored' (WaitNotification "syslog-udp-$stamp")
    Check 'TCP syslog stored' (WaitNotification "syslog-tcp-$stamp")
    Check 'info line below the minimum skipped' (-not ((& $cli list --text "syslog-info-$stamp" 2>&1 | Out-String) -match "syslog-info-$stamp"))
    RunCli @('syslog') | Out-Null

    Log '== SNMP trap receiver'
    Check 'SNMP firewall rule exists' ($null -ne (Get-NetFirewallRule -DisplayName 'NasLanManager-SNMP' -ErrorAction SilentlyContinue))
    Check 'SNMP listening' (WaitListening 'snmp')
    RunCli @('snmp', 'send-test', $hostIp, '162', 'wrong', "snmp-wrong-$stamp warning") | Out-Null
    RunCli @('snmp', 'send-test', $hostIp, '162', 'public', "[Warning] snmp-trap-$stamp") | Out-Null
    Check 'trap stored' (WaitNotification "snmp-trap-$stamp")
    Check 'wrong community refused' (-not ((& $cli list --text "snmp-wrong-$stamp" 2>&1 | Out-String) -match "snmp-wrong-$stamp"))
    RunCli @('snmp') | Out-Null
RunCli @('webhook') | Out-Null
RunCli @('forward') | Out-Null
RunCli @('ups') | Out-Null
RunCli @('nas') | Out-Null

    Log '== SNMPv3 traps'
    Check 'short v3 password refused' ((RunCli @('snmp', 'password', 'auth', 'short')).Code -ne 0)
    Check 'v3 auth password stored' ((RunCli @('snmp', 'password', 'auth', 'selftest-auth')).Code -eq 0)
    Check 'v3 privacy password stored' ((RunCli @('snmp', 'password', 'priv', 'selftest-priv')).Code -eq 0)
    Check 'config saved (v3 SHA + AES, v1/v2c off)' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $true $false 'sha' 'aes' $false).Code -eq 0)
    Start-Sleep 2
    $before = SnmpRefused
    RunCli @('snmp', 'send-test-v3', $hostIp, '162', 'selftest', 'sha', 'selftest-auth', 'aes', 'selftest-priv', "[Warning] snmpv3-aes-$stamp", '--twice') | Out-Null
    Check 'v3 encrypted trap stored' (WaitNotification "snmpv3-aes-$stamp")
    Check 'replayed copy refused' ((SnmpRefused) -ge ($before + 1))
    RunCli @('snmp', 'send-test-v3', $hostIp, '162', 'selftest', 'sha', 'wrong-auth', 'aes', 'selftest-priv', "[Warning] snmpv3-badauth-$stamp") | Out-Null
    RunCli @('snmp', 'send-test-v3', $hostIp, '162', 'selftest', 'sha', 'selftest-auth', 'aes', 'wrong-priv', "[Warning] snmpv3-badpriv-$stamp") | Out-Null
    RunCli @('snmp', 'send-test-v3', $hostIp, '162', 'selftest', 'sha', 'selftest-auth', 'none', '-', "[Warning] snmpv3-nopriv-$stamp") | Out-Null
    RunCli @('snmp', 'send-test', $hostIp, '162', 'public', "[Warning] snmp-v2off-$stamp") | Out-Null
    Start-Sleep 2
    Check 'wrong auth password refused' (-not ((& $cli list --text "snmpv3-badauth-$stamp" 2>&1 | Out-String) -match "snmpv3-badauth-$stamp"))
    Check 'wrong privacy password refused' (-not ((& $cli list --text "snmpv3-badpriv-$stamp" 2>&1 | Out-String) -match "snmpv3-badpriv-$stamp"))
    Check 'unencrypted v3 refused (level)' (-not ((& $cli list --text "snmpv3-nopriv-$stamp" 2>&1 | Out-String) -match "snmpv3-nopriv-$stamp"))
    Check 'v2c refused while off' (-not ((& $cli list --text "snmp-v2off-$stamp" 2>&1 | Out-String) -match "snmp-v2off-$stamp"))
    Check 'refusals counted' ((SnmpRefused) -ge ($before + 5))
    Check 'config saved (v3 MD5 + DES)' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $true $false 'md5' 'des').Code -eq 0)
    Start-Sleep 2
    RunCli @('snmp', 'send-test-v3', $hostIp, '162', 'selftest', 'md5', 'selftest-auth', 'des', 'selftest-priv', "[Warning] snmpv3-des-$stamp") | Out-Null
    Check 'v3 MD5/DES trap stored' (WaitNotification "snmpv3-des-$stamp")
    RunCli @('snmp') | Out-Null
    Check 'config saved (v3 off)' ((SetMode 'managed_with_nat').Code -eq 0)
    Check 'v3 passwords cleared' (((RunCli @('snmp', 'password', 'auth', '--clear')).Code -eq 0) -and ((RunCli @('snmp', 'password', 'priv', '--clear')).Code -eq 0))

    Log '== time server (NTP)'
    Check 'NTP firewall rule exists' ($null -ne (Get-NetFirewallRule -DisplayName 'NasLanManager-NTP' -ErrorAction SilentlyContinue))
    Check 'NTP listening' (WaitListening 'ntp')
    # The answer follows Windows Time: synchronised -> stratum 2-15; otherwise stratum 16 and
    # "server clock not synchronized" (the NAS will not take the time).
    $w32 = Get-Service W32Time -ErrorAction SilentlyContinue
    Log ("W32Time: {0} ({1})" -f $w32.Status, $w32.StartType)
    Start-Sleep -Seconds 2
    $r = RunCli @('ntp', 'query', $hostIp)
    Check 'NTP answers' (($r.Code -eq 0) -and ($r.Text -match 'stratum \d+'))
    if ($w32.Status -ne 'Running') {
        Check 'NTP says not synchronized (W32Time stopped)' ($r.Text -match 'stratum 16' -and $r.Text -match 'not synchronized')
    }
    if ($w32.Status -eq 'Running') { Check 'W32Time still running' ((Get-Service W32Time).Status -eq 'Running') }
    RunCli @('ntp') | Out-Null

    Log '== webhook receiver (HTTP, then HTTPS)'
    $token = "selftest-token-$stamp"
    $auth = @{ Authorization = "Bearer $token" }
    Check 'short token refused' ((RunCli @('webhook', 'token', 'short')).Code -ne 0)
    Check 'token stored' ((RunCli @('webhook', 'token', $token)).Code -eq 0)
    Check 'config saved (webhook on)' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $true $false '' 'none' $true $true).Code -eq 0)
    $r = RunCli @('network', 'apply')
    Check 'webhook rule added (TCP 8088)' (($r.Code -eq 0) -and ($r.Text -match 'NasLanManager-Webhook'))
    Check 'webhook listening' (WaitListening 'webhook')
    $base = "http://${hostIp}:8088"
    Check 'health answered' ((Http 'GET' "$base/health" '' $auth) -eq 200)
    Check 'JSON accepted' ((Http 'POST' "$base/webhook" ('{"title":"hook-json-' + $stamp + '","message":"Fan 2 stopped","severity":"error","host":"selftest"}') $auth) -eq 200)
    Check 'ntfy accepted' ((Http 'POST' "$base/selftest" "hook-ntfy-$stamp body" @{ Authorization = "Bearer $token"; Title = "hook-ntfy-$stamp"; Priority = 'high'; Tags = 'disk' } 'text/plain') -eq 200)
    Check 'Gotify accepted' ((Http 'POST' "$base/message?token=$token" ('{"title":"hook-gotify-' + $stamp + '","message":"m","priority":8}')) -eq 200)
    Check 'missing token refused (401)' ((Http 'POST' "$base/webhook" ('{"title":"hook-anon-' + $stamp + '"}')) -eq 401)
    Check 'wrong token refused (401)' ((Http 'POST' "$base/webhook" ('{"title":"hook-wrong-' + $stamp + '"}') @{ Authorization = 'Bearer wrong-token-000000' }) -eq 401)
    Check 'JSON stored' (WaitNotification "hook-json-$stamp")
    Check 'ntfy stored' (WaitNotification "hook-ntfy-$stamp")
    Check 'Gotify stored' (WaitNotification "hook-gotify-$stamp")
    Check 'refused ones not stored' (-not ((& $cli list --text "hook-anon-$stamp" 2>&1 | Out-String) -match "hook-anon-$stamp"))
    RunCli @('webhook') | Out-Null
    Check 'config saved (webhook HTTPS)' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $true $false '' 'none' $true $true $true).Code -eq 0)
    Check 'network apply' ((RunCli @('network', 'apply')).Code -eq 0)
    Start-Sleep 3
    Check 'webhook listening (HTTPS)' (WaitListening 'webhook')
    Check 'HTTPS accepted' ((Http 'POST' "https://${hostIp}:8088/webhook" ('{"title":"hook-https-' + $stamp + '","message":"over TLS"}') $auth) -eq 200)
    Check 'HTTPS stored' (WaitNotification "hook-https-$stamp")
    Check 'plain HTTP refused on the HTTPS port' ((Http 'GET' "$base/health" '' $auth) -ne 200)
    Check 'config saved (webhook off)' ((SetMode 'managed_with_nat').Code -eq 0)
    $r = RunCli @('network', 'apply')
    Check 'webhook rule removed' (($r.Code -eq 0) -and ($null -eq (Get-NetFirewallRule -DisplayName 'NasLanManager-Webhook' -ErrorAction SilentlyContinue)))
    Check 'token cleared' ((RunCli @('webhook', 'token', '--clear')).Code -eq 0)

    Log '== forwarding (webhook and e-mail back to this PC)'
    $token = "selftest-token-$stamp"
    Check 'webhook token stored' ((RunCli @('webhook', 'token', $token)).Code -eq 0)
    Check 'SMTP password stored' ((RunCli @('smtp', 'password', 'selftest-pw')).Code -eq 0)
    Check 'config saved (webhook + SMTP 587 with login)' ((SetMode 'managed_with_nat' $HostCidr (Smtp $true 587 'start_tls' $true) $true '' $true $false '' 'none' $true $true).Code -eq 0)
    Check 'network apply' ((RunCli @('network', 'apply')).Code -eq 0)
    Check 'webhook listening' (WaitListening 'webhook')
    Check 'SMTP listening' (WaitListening 'smtp')
    $fwd = [pscustomobject]@{
        channels = @(
            [pscustomobject]@{ id = "hook-$stamp"; name = 'Webhook back'; enabled = $true; kind = [pscustomobject]@{ type = 'webhook'; url = "http://${hostIp}:8088/webhook" } },
            [pscustomobject]@{ id = "mail-$stamp"; name = 'Mail back'; enabled = $true; kind = [pscustomobject]@{ type = 'email'; host = $hostIp; port = 587; security = 'start_tls'; username = 'selftest'; from = 'selftest@naslanmanager.local'; to = @('me@naslanmanager.local'); verify_tls = $false } },
            [pscustomobject]@{ id = "bad-$stamp"; name = 'Wrong token'; enabled = $true; kind = [pscustomobject]@{ type = 'webhook'; url = "http://${hostIp}:8088/webhook" } }
        )
        rules = @(
            [pscustomobject]@{ id = 'quiet'; name = 'quiet'; enabled = $true; when = [pscustomobject]@{ keywords = @("fwdquiet-$stamp"); min_severity = 'debug' }; then = [pscustomobject]@{ forward = @(); toast = $false; mark_read = $true; archive = $true; stop = $true } },
            [pscustomobject]@{ id = 'errors'; name = 'errors'; enabled = $true; when = [pscustomobject]@{ keywords = @("fwd-$stamp"); min_severity = 'error' }; then = [pscustomobject]@{ forward = @("hook-$stamp", "mail-$stamp", "bad-$stamp"); toast = $true; mark_read = $false; archive = $false; stop = $false } }
        )
    }
    Check 'forwarding saved' ((SetPart 'forward' $fwd).Code -eq 0)
    Check 'channel secrets stored' (((RunCli @('forward', 'secret', "hook-$stamp", $token)).Code -eq 0) -and ((RunCli @('forward', 'secret', "mail-$stamp", 'selftest-pw')).Code -eq 0) -and ((RunCli @('forward', 'secret', "bad-$stamp", 'wrong-token-000000')).Code -eq 0))
    Check 'test message through the webhook channel' ((RunCli @('forward', 'test', "hook-$stamp")).Code -eq 0)
    Check 'test message through the mail channel' ((RunCli @('forward', 'test', "mail-$stamp")).Code -eq 0)
    Check 'wrong token reported by the test' ((RunCli @('forward', 'test', "bad-$stamp")).Code -ne 0)
    SendSyslog $hostIp "<11>selftest-app: fwd-$stamp disk failed"
    SendSyslog $hostIp "<11>selftest-app: fwdquiet-$stamp backup noise"
    $ok = $false
    for ($i = 0; $i -lt 20 -and -not $ok; $i++) { Start-Sleep 2; $ok = ((ForwardCount "hook-$stamp" 'sent') -ge 1) -and ((ForwardCount "mail-$stamp" 'sent') -ge 1) }
    RunCli @('forward') | Out-Null
    Check 'forwarded to the webhook and by mail' $ok
    Check 'wrong token failed permanently (no retries)' ((ForwardCount "bad-$stamp" 'failed') -ge 1 -and (ForwardCount "bad-$stamp" 'pending') -eq 0)
    Check 'original and both forwarded copies stored' ((CountFound "fwd-$stamp") -ge 3)
    Start-Sleep 6
    Check 'forwarded copies not forwarded again (loop guard)' (((ForwardCount "hook-$stamp" 'sent') -eq 1) -and ((ForwardCount "mail-$stamp" 'sent') -eq 1))
    $quiet = (& $cli list --archived --text "fwdquiet-$stamp" 2>&1 | Out-String)
    Check 'quiet rule archived the notification' ($quiet -match "fwdquiet-$stamp")
    Check 'forwarding cleared' ((SetPart 'forward' ([pscustomobject]@{ channels = @(); rules = @() })).Code -eq 0)
    foreach ($ch in "hook-$stamp", "mail-$stamp", "bad-$stamp") { RunCli @('forward', 'secret', $ch, '--clear') | Out-Null }
    Check 'config saved (webhook off)' ((SetMode 'managed_with_nat').Code -eq 0)
    Check 'network apply' ((RunCli @('network', 'apply')).Code -eq 0)
    RunCli @('webhook', 'token', '--clear') | Out-Null

    Log '== updates (signed releases only)'
    $r = RunCli @('update')
    Check 'update check refuses without a signing key, or reads latest.json' (($r.Code -ne 0 -and $r.Text -match 'signing key') -or ($r.Text -match 'current'))

    if ($NasPassword) {
        Log '== NAS status (QNAP)'
        $r = RunCli @('nas', 'test', "http://${NasIp}:8080", $NasUser, $NasPassword)
        Check 'QNAP login and read' (($r.Code -eq 0) -and ($r.Text -match 'model'))
        Check 'disks listed' ($r.Text -match '(?m)^disk ')
    }
    if ($NutHost) {
        Log '== UPS (NUT)'
        $r = RunCli @('ups', 'test', $NutHost, '3493', $NutUps)
        Check 'NUT server answers and has the UPS' ($r.Code -eq 0)
        $ups = [pscustomobject]@{ enabled = $true; host = $NutHost; port = 3493; ups_name = $NutUps; username = ''; poll_secs = 2; shutdown = [pscustomobject]@{ enabled = $false; battery_percent = 30; runtime_secs = 120; action = 'shutdown'; delay_secs = 60 } }
        Check 'UPS monitoring saved' ((SetPart 'ups' $ups).Code -eq 0)
        $ok = $false
        for ($i = 0; $i -lt 10 -and -not $ok; $i++) { Start-Sleep 2; $ok = ((& $cli ups | Out-String) -match 'state\s+connected') }
        Check 'UPS connected' $ok
        RunCli @('ups') | Out-Null
        RunCli @('ups', 'history', '1') | Out-Null
        RunCli @('ups', 'commands') | Out-Null
    }

    Log '== syslog over TLS on 6514'
    Check 'config saved' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $true $true).Code -eq 0)
    $r = RunCli @('network', 'apply')
    Check 'plain syslog rules replaced by TCP 6514' (($r.Code -eq 0) -and ($r.Text -match '- .*NasLanManager-Syslog-UDP') -and ($r.Text -match 'TCP 6514'))
    Check 'syslog listening (TLS)' (WaitListening 'syslog')
    Check 'syslog sent over TLS' (SendSyslogTls $hostIp 6514 "<11>selftest-app: syslog-tls-$stamp failed")
    Check 'TLS syslog stored' (WaitNotification "syslog-tls-$stamp")
    Check 'config saved' ((SetMode 'managed_with_nat').Code -eq 0)
    Check 'network apply (plain syslog again)' ((RunCli @('network', 'apply')).Code -eq 0)

    # --- settings the service must refuse --------------------------------------------------
    Log '== invalid DHCP settings are refused'
    Check 'range outside the subnet refused' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '10.0.0.5').Code -ne 0)

    # --- managed only: only the NetNat goes; receiver off: only its rule goes ----------------
    Log '== managed only, receivers off'
    Check 'config saved' ((SetMode 'managed_only' $HostCidr (Smtp $false 465 'tls' $true) $false).Code -eq 0)
    $r = RunCli @('network', 'apply')
    Check 'network apply (managed only)' ($r.Code -eq 0)
    Check 'only the NetNat and the receiver rules were removed' (($r.Text -match '- NetNat') -and ($r.Text -match '- .*NasLanManager-SMTP') -and ($r.Text -match '- .*NasLanManager-Syslog-TCP') -and ($r.Text -notmatch [char]0x21BB) -and ($r.Text -notmatch 'NasLanManager-DHCP'))
    Check 'NetNat gone' ($null -eq (Get-NetNat -Name 'NasLanManager-NAT' -ErrorAction SilentlyContinue))
    Check 'SMTP rule gone' ($null -eq (Get-NetFirewallRule -DisplayName 'NasLanManager-SMTP' -ErrorAction SilentlyContinue))
    Check 'SMTP off' ((SmtpState) -match 'state\s+off')
    Check 'syslog off' ((& $cli syslog | Out-String) -match 'state\s+off')
    Check 'SNMP off' ((& $cli snmp | Out-String) -match 'state\s+off')
    Check 'SNMP rule gone' ($null -eq (Get-NetFirewallRule -DisplayName 'NasLanManager-SNMP' -ErrorAction SilentlyContinue))
    Check 'NTP rule gone' ($null -eq (Get-NetFirewallRule -DisplayName 'NasLanManager-NTP' -ErrorAction SilentlyContinue))
    Check 'DHCP still running' ((& $cli dhcp | Out-String) -match 'state\s+running')

    # --- another subnet and back (editable host address) -----------------------------------
    if (-not $SkipSubnet) {
        $otherNas = NasIpIn $OtherCidr
        Log "== move to $OtherCidr and back"
        Check 'config saved' ((SetMode 'managed_with_nat' $OtherCidr).Code -eq 0)
        $r = RunCli @('network', 'apply')
        Check "network apply ($OtherCidr)" ($r.Code -eq 0)
        Check 'address replaced, adapter reconnected' (($r.Text -match [regex]::Escape($OtherCidr)) -and ($r.Text -match [char]0x21BB))
        Check "NAS moved to $otherNas" (WaitLease 120 $otherNas)
        Check "NAS answers ping at $otherNas" (Test-Connection $otherNas -Count 2 -Quiet)
        Check 'NetNat follows the subnet' ((Get-NetNat -Name 'NasLanManager-NAT' -ErrorAction SilentlyContinue).InternalIPInterfaceAddressPrefix -eq ($OtherCidr -replace '\.1/', '.0/'))
        Check 'journal has the new address' ((& $cli network | Out-String) -match [regex]::Escape($OtherCidr))
        Check 'config saved' ((SetMode 'managed_with_nat' $HostCidr).Code -eq 0)
        $r = RunCli @('network', 'apply')
        Check "network apply ($HostCidr)" ($r.Code -eq 0)
        Check "NAS back at $NasIp" (WaitLease 120 $NasIp)
    }

    # --- end state -----------------------------------------------------------------------
    if ($Restore) {
        Log '== revert (ICS back)'
        $r = RunCli @('network', 'revert')
        Check 'network revert' ($r.Code -eq 0)
        Check 'nothing left in the journal' ((& $cli network | Out-String) -match 'no network changes')
        Check 'firewall rule gone' ($null -eq (Get-NetFirewallRule -DisplayName 'NasLanManager-DHCP' -ErrorAction SilentlyContinue))
        $ok = $false
        for ($i = 0; $i -lt 20 -and -not $ok; $i++) { Start-Sleep 3; $ok = Test-Connection $NasIp -Count 1 -Quiet }
        Check 'NAS reachable again through ICS' $ok
    } else {
        Log '== managed + WinNAT, plain SMTP on 25 and syslog on, only the NAS allowed (left in place)'
        Check 'config saved' ((SetMode 'managed_with_nat' $HostCidr (Smtp) $true '' $false).Code -eq 0)
        Check 'password cleared' ((RunCli @('smtp', 'password', '--clear')).Code -eq 0)
        $r = RunCli @('network', 'apply')
        Check 'network apply (WinNAT again)' ($r.Code -eq 0)
        Check 'NAS answers ping' (Test-Connection $NasIp -Count 2 -Quiet)
    }
}

# --- diagnostics (always) --------------------------------------------------------------------
Log '== diagnostics'
RunCli @('network') | Out-Null
RunCli @('dhcp') | Out-Null
RunCli @('smtp') | Out-Null
RunCli @('syslog') | Out-Null
RunCli @('snmp') | Out-Null
RunCli @('cert') | Out-Null
RunCli @('net') | Out-Null
$log = Join-Path $env:ProgramData 'NasLanManager\logs\service.log'
if (Test-Path $log) {
    Log "> service.log (last 200 lines)"
    Get-Content $log -Tail 200 -Encoding UTF8 | ForEach-Object { Log "    $_" }
}

$pass = ($results | Where-Object { $_.Ok }).Count
$fail = ($results | Where-Object { -not $_.Ok }).Count
Log ''
Log "== result: $pass passed, $fail failed"
Log "report: $report"
if ($fail -gt 0) { exit 1 }
