# release.config.psd1 — the only project-specific values of the shared release standard
# (same as CBXShell-RS). Scripts that read it:
#   scripts\release-manifest.ps1, scripts\approve-release.ps1
@{
    # GitHub owner/repo that hosts the releases (must match nlm_core::update::REPO)
    Repo              = 'ppundsh/NasLanManager'
    # Installer built into dist\ and attached to every release; {version} is replaced
    Asset             = 'NasLanManager-Setup-{version}-x64.exe'
    # First line of the approval statement; must equal nlm_core::update_core::APPROVAL_NAMESPACE
    ApprovalNamespace = 'naslanmanager-release'
    # Where the version lives, and a regex whose first group captures it
    VersionFile       = 'Cargo.toml'
    VersionRegex      = '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"'
}
