# dev-standards-template: release.config.psd1 v1
# Project settings of the release tools and of scripts/release-manifest.ps1.
# Repo and ApprovalNamespace must equal nlm_core::update::REPO and update_core::APPROVAL_NAMESPACE.
@{
    Repo              = 'ppundsh/NasLanManager'
    AppName           = 'NasLanManager'
    Description       = 'Windows 11 companion for a directly-cabled NAS, in pure Rust: DHCP/WinNAT for the link, an alert inbox for SMTP, Syslog, SNMP v1/v2c/v3 and webhooks with rule-based forwarding (Gmail, Telegram, Discord, ntfy…), QNAP disk/volume status, and UPS (NUT) monitoring with safe shutdown. Native Fluent UI, no WebView.'
    Topics            = @(
        'dhcp', 'fluent-design', 'nas', 'notifications', 'nut', 'qnap', 'rust', 'smtp', 'snmp', 'syslog', 'ups',
        'win32', 'windows', 'windows-11'
    )
    Type              = 'A'
    AssetBase         = 'naslanmanager'
    ApprovalNamespace = 'naslanmanager-release'
    VersionFiles      = @(
        @{ Path = 'Cargo.toml'; Regex = '(?m)^\[workspace\.package\][^\[]*?^version\s*=\s*"([^"]+)"' }
    )
}
