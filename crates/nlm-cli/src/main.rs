//! nlm-cli [--dev] <command>
//!
//!   status                     service version, data folder, counts
//!   list [--unread] [--archived] [--text <s>] [--limit <n>]
//!   show <id>                  one notification (JSON)
//!   read <id>... | unread <id>... | pin <id>... | archive <id>... | delete <id>...
//!   read-all
//!   retention                  apply the retention policy now
//!   test <title> [body]        create a test notification (elevated prompt)
//!   config                     print the configuration (JSON)
//!   config set <file.json>     replace the configuration (elevated prompt)
//!   dhcp                       state of the DHCP server for the direct link
//!   smtp                       state of the e-mail receiver
//!   smtp password <pw> | --clear   set / clear its login password (elevated)
//!   syslog                     state of the syslog receiver
//!   ntp                        state of the time server (NTP)
//!   ntp query <host> [port]    ask a time server once (no service needed)
//!   snmp                       state of the SNMP trap receiver
//!   snmp password auth|priv <pw> | --clear   set / clear the SNMPv3 passwords (elevated)
//!   snmp v3 reset              forget the SNMPv3 senders' boots / time (elevated; after a NAS reset)
//!   snmp send-test <host> [port] [community] [text]   send a v2c test trap (no service needed)
//!   snmp send-test-v3 <host> <port> <user> <none|md5|sha> <authpw|-> <none|des|aes> <privpw|->
//!                     [text] [--twice]   an SNMPv3 test trap (--twice: send it again, a replay)
//!   webhook                    state of the webhook receiver
//!   webhook token <t> | --generate | --clear   set the webhook token (elevated; --generate
//!                              prints a new random one)
//!   forward                    forwarding channels: queued, sent, failed, last error
//!   forward test <channel>     send a test message through a saved channel now
//!   forward retry [channel]    queue failed deliveries again
//!   forward secret <channel> <value> | --clear   password / token / webhook URL (elevated)
//!   ups                        UPS state (NUT): values, link, countdown
//!   ups test <host> [port] [ups] [user] [password]   connect, check the login, list UPS
//!   ups scan <prefix>          NUT servers in prefix.1–254 (e.g. 192.168.137)
//!   ups commands | ups run <cmd> [--grant <pid>]   instant commands of the UPS (run: elevated;
//!                              --grant lets process <pid>, the control center, run further
//!                              commands without UAC until 15 minutes pass unused)
//!   ups history [hours]        samples and statistics (default 24 h)
//!   ups cancel                 cancel the shutdown countdown
//!   ups calibration reset      forget the runtime learned from discharges (elevated; new battery)
//!   ups password <pw> | --clear   the NUT password (elevated), for the server configured now.
//!                              Saving another server deletes it, unless that happens within
//!                              120 seconds of setting it: then it is taken to the new server.
//!   nas | nas refresh          NAS status (QNAP) / read it now
//!   nas test <url> [user|-] [password]   log in and read once (omitted / "-": the stored one)
//!   nas user <name> | --clear     the NAS user name (elevated; encrypted store), for the
//!                              address configured now, like "ups password": the same 120
//!                              seconds apply, to user name and password together
//!   nas probe                     save the answers of read-only NAS requests to the log
//!                                 folder (elevated; for adding NAS details)
//!   nas password <pw> | --clear   the NAS password (elevated), as for "nas user"
//!   update | update download   latest release / download and verify its installer
//!   update install <path> --wait-pid <pid> [--result <file>]
//!                              start a downloaded installer (elevated; the control center
//!                              runs this through UAC: only administrators can read the
//!                              download folder). Only an installer directly in that folder.
//!   cert                       the receivers' TLS certificate
//!   cert renew [--result <file>]   replace it now (elevated; --result for the control center)
//!   network [state]            network changes made by NasLanManager
//!   network apply              switch the network to the configured mode (elevated)
//!   network revert             mode off and undo every change (elevated)
//!   network apply-config <file.json> [--result <file>]
//!                              save the configuration and apply it in one go (elevated; the
//!                              control center runs this through UAC and reads --result). A
//!                              top-level "smtp_password", "snmp_auth_password",
//!                              "snmp_priv_password", "webhook_token" (string, or null to
//!                              clear) are stored in the encrypted store first and never in
//!                              the configuration. "ups_password", "nas_username",
//!                              "nas_password" (string, or null to clear) and
//!                              "forward_secrets" ({"<channel>": value or null}) too, but
//!                              together with the configuration: they are for the addresses
//!                              in it.
//!   watch                      print events as they arrive
//!   sbom [--text]              software bill of materials: CycloneDX 1.5 JSON (or a table);
//!                              no service needed
//!   net [--json] [--en]        read-only network report (adapters, ICS, UDP 67, NetNat);
//!                              runs locally, no service needed
//!   net ics-off | ics-restore | dhcp-poc …   M1 tools (`nlm-cli net help`)
//!
//! `--dev` talks to `nlm-service --console` instead of the installed service.

mod net;

use nlm_core::notification::{Folder, Query, Severity};
use nlm_ipc::{DeviceCredentials, Request, Response, SnmpPasswords, TestNotification};

fn usage() -> ! {
    eprintln!(
        "{}",
        include_str!("main.rs")
            .lines()
            .take_while(|l| l.starts_with("//!"))
            .map(|l| l.trim_start_matches("//!").trim_start_matches(' '))
            .collect::<Vec<_>>()
            .join("\n")
    );
    std::process::exit(2)
}

fn ids(args: &[String]) -> Vec<i64> {
    let v: Vec<i64> = args.iter().filter_map(|a| a.parse().ok()).collect();
    if v.is_empty() {
        usage()
    }
    v
}

fn build_request(args: &[String]) -> Request {
    let Some(cmd) = args.first() else { usage() };
    let rest = &args[1..];
    match cmd.as_str() {
        "status" => Request::Status,
        "list" => {
            let mut q = Query::default();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--unread" => q.unread_only = true,
                    "--archived" => q.folder = Some(Folder::Archived),
                    "--all" => q.folder = None,
                    "--text" => q.text = it.next().cloned(),
                    "--limit" => q.limit = it.next().and_then(|v| v.parse().ok()).unwrap_or(q.limit),
                    _ => usage(),
                }
            }
            Request::List(q)
        }
        "show" => Request::Get { id: ids(rest)[0] },
        "read" => Request::SetRead {
            ids: ids(rest),
            read: true,
        },
        "unread" => Request::SetRead {
            ids: ids(rest),
            read: false,
        },
        "pin" => Request::SetPinned {
            ids: ids(rest),
            pinned: true,
        },
        "archive" => Request::Archive { ids: ids(rest) },
        "delete" => Request::Delete { ids: ids(rest) },
        "read-all" => Request::MarkAllRead,
        "retention" => Request::ApplyRetention,
        "config" => match rest.first().map(String::as_str) {
            None => Request::GetConfig,
            Some("set") => {
                let path = rest.get(1).unwrap_or_else(|| usage());
                let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
                    eprintln!("error: {path}: {e}");
                    std::process::exit(1)
                });
                Request::SetConfig(parse_config(&text).unwrap_or_else(|e| {
                    eprintln!("error: {path}: {e}");
                    std::process::exit(1)
                }))
            }
            _ => usage(),
        },
        "syslog" => Request::SyslogStatus,
        "ups" => match rest.first().map(String::as_str) {
            None => Request::UpsStatus,
            Some("test") => Request::UpsTest {
                host: rest.get(1).cloned().unwrap_or_else(|| usage()),
                port: rest.get(2).and_then(|p| p.parse().ok()).unwrap_or(3493),
                ups: rest.get(3).cloned().unwrap_or_default(),
                username: rest.get(4).cloned().unwrap_or_default(),
                password: rest.get(5).cloned(),
            },
            Some("scan") => Request::UpsScan(rest.get(1).cloned().unwrap_or_else(|| usage())),
            Some("commands") => Request::UpsCommands,
            Some("run") => match rest.get(1) {
                Some(cmd) if nlm_core::ups::is_command_name(cmd) => Request::UpsRun(cmd.clone()),
                _ => usage(),
            },
            Some("history") => Request::UpsHistory {
                hours: rest.get(1).and_then(|h| h.parse().ok()).unwrap_or(24),
                max: 60,
            },
            Some("cancel") => Request::CancelShutdown,
            Some("calibration") if rest.get(1).map(String::as_str) == Some("reset") => Request::ResetUpsCalibration,
            Some("password") => match rest.get(1).map(String::as_str) {
                Some("--clear") => Request::SetUpsPassword(None),
                Some(p) => Request::SetUpsPassword(Some(p.to_string())),
                None => usage(),
            },
            _ => usage(),
        },
        "nas" => match rest.first().map(String::as_str) {
            None => Request::NasStatus,
            Some("refresh") => Request::NasRefresh,
            Some("test") => Request::NasTest {
                url: rest.get(1).cloned().unwrap_or_else(|| usage()),
                username: rest.get(2).filter(|u| *u != "-").cloned(),
                password: rest.get(3).cloned(),
                verify_tls: false,
            },
            Some("probe") => Request::NasProbe,
            Some("user") => match rest.get(1).map(String::as_str) {
                Some("--clear") => Request::SetNasUsername(None),
                Some(u) => Request::SetNasUsername(Some(u.to_string())),
                None => usage(),
            },
            Some("password") => match rest.get(1).map(String::as_str) {
                Some("--clear") => Request::SetNasPassword(None),
                Some(p) => Request::SetNasPassword(Some(p.to_string())),
                None => usage(),
            },
            _ => usage(),
        },
        "update" => match rest.first().map(String::as_str) {
            None => Request::UpdateCheck,
            Some("download") => Request::UpdateDownload,
            _ => usage(),
        },
        "forward" => match (rest.first().map(String::as_str), rest.get(1), rest.get(2)) {
            (None, _, _) => Request::ForwardStatus,
            (Some("test"), Some(id), _) => Request::TestChannel(id.clone()),
            (Some("retry"), id, _) => Request::RetryDeliveries(id.cloned()),
            (Some("secret"), Some(id), Some(v)) => Request::SetChannelSecret {
                channel: id.clone(),
                secret: (v != "--clear").then(|| v.clone()),
            },
            _ => usage(),
        },
        "webhook" => match (rest.first().map(String::as_str), rest.get(1).map(String::as_str)) {
            (None, _) => Request::WebhookStatus,
            (Some("token"), Some("--clear")) => Request::SetWebhookToken(None),
            (Some("token"), Some("--generate")) => {
                let t = nlm_core::token::random_token();
                println!("token     {t}");
                Request::SetWebhookToken(Some(t))
            }
            (Some("token"), Some(t)) => Request::SetWebhookToken(Some(t.to_string())),
            _ => usage(),
        },
        "ntp" => match rest.first().map(String::as_str) {
            None => Request::NtpStatus,
            _ => usage(),
        },
        "snmp" => match (
            rest.first().map(String::as_str),
            rest.get(1).map(String::as_str),
            rest.get(2),
        ) {
            (None, _, _) => Request::SnmpStatus,
            (Some("v3"), Some("reset"), None) => Request::ResetSnmpState,
            (Some("password"), Some(which @ ("auth" | "priv")), Some(p)) => {
                let v = Some((p != "--clear").then(|| p.clone()));
                Request::SetSnmpPasswords(if which == "auth" {
                    snmp_passwords(v, None)
                } else {
                    snmp_passwords(None, v)
                })
            }
            _ => usage(),
        },
        "cert" => match rest.first().map(String::as_str) {
            None => Request::Certificate,
            Some("renew") => Request::RenewCertificate,
            _ => usage(),
        },
        "dhcp" => Request::DhcpStatus,
        "smtp" => match (rest.first().map(String::as_str), rest.get(1).map(String::as_str)) {
            (None, _) => Request::SmtpStatus,
            (Some("password"), Some("--clear")) => Request::SetSmtpPassword(None),
            (Some("password"), Some(p)) => Request::SetSmtpPassword(Some(p.to_string())),
            _ => usage(),
        },
        "network" => match rest.first().map(String::as_str) {
            Some("apply") => Request::ApplyNetwork,
            Some("revert") => Request::RevertNetwork,
            Some("state") | None => Request::NetworkJournal,
            Some("report") => Request::NetworkReport,
            // The configuration part; run() then sends ApplyNetwork on the same connection.
            Some("apply-config") => {
                let path = rest.get(1).unwrap_or_else(|| usage());
                let text = config_text(args).unwrap_or_else(|e| {
                    eprintln!("error: {path}: {e}");
                    std::process::exit(1)
                });
                Request::SetConfig(parse_config(&text).unwrap_or_else(|e| {
                    eprintln!("error: {path}: {e}");
                    std::process::exit(1)
                }))
            }
            _ => usage(),
        },
        "test" => Request::Inject(TestNotification {
            title: rest.first().cloned().unwrap_or_else(|| usage()),
            body: rest.get(1).cloned().unwrap_or_default(),
            severity: Severity::Info,
        }),
        "watch" => Request::Subscribe,
        _ => usage(),
    }
}

/// The optional passwords of an apply-config file ("smtp_password", "snmp_auth_password",
/// "snmp_priv_password"): Some(Some(p)) set, Some(None) clear, None leave as it is.
#[cfg_attr(not(windows), allow(dead_code))]
/// The `network apply-config` file, read once: the request and the secrets come from the
/// same bytes. With `--sha256 <hex>` (the control center passes the hash of what it wrote
/// before asking for UAC) other bytes are refused, so a file swapped while the prompt was
/// shown is not applied. Not a reparse point, at most 4 MB.
fn config_text(args: &[String]) -> Result<String, String> {
    static TEXT: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| {
        let path = args.get(2).ok_or("no file")?;
        let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("not a regular file".into());
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("file too large".into());
        }
        if let Some(want) = args
            .windows(2)
            .find(|w| w[0] == "--sha256")
            .map(|w| w[1].to_ascii_lowercase())
        {
            if nlm_core::update_core::hex(&nlm_core::update_core::sha256(&bytes)) != want {
                return Err("the file changed after it was written; nothing applied".into());
            }
        }
        String::from_utf8(bytes).map_err(|e| e.to_string())
    })
    .clone()
}

/// Writes the `--result` file for the control center: a new file only (an existing file,
/// link or junction at that name is refused, not followed: we run elevated, M2).
#[cfg_attr(not(windows), allow(dead_code))]
fn write_result(path: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(text.as_bytes())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn rest_passwords(args: &[String]) -> [Option<Option<String>>; 7] {
    let text = config_text(args).unwrap_or_default();
    [
        "smtp_password",
        "snmp_auth_password",
        "snmp_priv_password",
        "webhook_token",
        "ups_password",
        "nas_username",
        "nas_password",
    ]
    .map(|k| password_field(&text, k))
}

/// "forward_secrets" of an apply-config file: channel id → Some(value) / None (clear).
#[cfg_attr(not(windows), allow(dead_code))]
fn forward_secrets(args: &[String]) -> Vec<(String, Option<String>)> {
    // The same bytes as the configuration and the other secrets (hash-checked, read once).
    forward_secrets_in(&config_text(args).unwrap_or_default())
}

fn forward_secrets_in(text: &str) -> Vec<(String, Option<String>)> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let Some(map) = v.get("forward_secrets").and_then(|m| m.as_object()) else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(k, v)| match v {
            serde_json::Value::Null => Some((k.clone(), None)),
            serde_json::Value::String(s) => Some((k.clone(), Some(s.clone()))),
            _ => None,
        })
        .collect()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn password_field(text: &str, key: &str) -> Option<Option<String>> {
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    match v.get(key)? {
        serde_json::Value::Null => Some(None),
        serde_json::Value::String(s) => Some(Some(s.clone())),
        _ => None,
    }
}

/// Unknown fields are ignored by the configuration's serde defaults, so a wrong file (for
/// example an IPC response) would silently reset everything: check the shape first.
fn parse_config(text: &str) -> Result<nlm_core::config::AppConfig, String> {
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let obj = v.as_object().ok_or("not a JSON object")?;
    if !obj.contains_key("network") || !obj.contains_key("retention") {
        return Err(
            "not a configuration file (expected \"network\" and \"retention\" at the top level; \
                    use the output of `nlm-cli config`)"
                .into(),
        );
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn print(resp: &Response) {
    match resp {
        Response::Dhcp(st) => print!("{}", st.render(now_unix())),
        Response::Smtp(st) => print!("{}", st.render(now_unix() as i64)),
        Response::Syslog(st) | Response::Snmp(st) | Response::Webhook(st) | Response::Ntp(st) => {
            print!("{}", st.render(now_unix() as i64))
        }
        Response::Certificate(Some(c)) => print!("{}", c.render(now_unix() as i64)),
        Response::Forward(st) => print!("{}", st.render(now_unix() as i64)),
        Response::Ups(st) => print!("{}", st.render(now_unix() as i64)),
        Response::Nas(st) => print!("{}", st.render(now_unix() as i64)),
        Response::Names(v) if v.is_empty() => println!("(none)"),
        Response::Names(v) => v.iter().for_each(|n| println!("{n}")),
        Response::UpsHistory { samples, stats } => {
            let f = |x: Option<f64>| x.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into());
            println!(
                "samples {}  input V min {} max {} avg {}  load max {} avg {}  charge min {}  outages {} ({} s on battery)",
                stats.samples,
                f(stats.min_input_voltage),
                f(stats.max_input_voltage),
                f(stats.avg_input_voltage),
                f(stats.max_load),
                f(stats.avg_load),
                f(stats.min_charge),
                stats.outages,
                stats.on_battery_secs
            );
            for s in samples {
                println!(
                    "{}  {:<10} in {:>6} load {:>5} charge {:>5}",
                    s.ts,
                    s.status,
                    f(s.input_voltage),
                    f(s.load),
                    f(s.charge)
                );
            }
        }
        Response::Update(i) => {
            println!("current   {}", i.current);
            println!("latest    {}{}", i.latest, if i.newer { "  (newer)" } else { "" });
            if !i.url.is_empty() {
                println!("installer {}", i.url);
            }
            println!(
                "approval  {}",
                match (i.approval_required, i.approved) {
                    (false, _) => "not required by this build",
                    (true, true) => "present (verified after download)",
                    (true, false) => "MISSING: will not install",
                }
            );
            if !i.page.is_empty() {
                println!("page      {}", i.page);
            }
        }
        Response::UpdateReady(p) => println!("verified installer: {p}"),
        Response::Certificate(None) => println!("no certificate yet (made when a receiver first uses TLS)"),
        Response::NetworkChanges(v) => {
            if v.is_empty() {
                println!("no change needed");
            }
            for line in v {
                println!("{line}");
            }
        }
        Response::NetReport(r) => print!("{}", r.render(true)),
        Response::Journal(j) => {
            if j.steps.is_empty() {
                println!("no network changes by NasLanManager");
            }
            for s in &j.steps {
                println!("{}", s.describe(true));
            }
        }
        // The configuration itself, so `config set` can read the file back.
        Response::Config(c) => println!("{}", serde_json::to_string_pretty(c).unwrap_or_default()),
        Response::Notifications(list) => {
            for n in list {
                let flags = format!("{}{}", if n.read { ' ' } else { '*' }, if n.pinned { 'P' } else { ' ' });
                println!(
                    "{:>6} {flags} {:<8} {:<7} {}  {}",
                    n.id,
                    format!("{:?}", n.severity).to_lowercase(),
                    n.source,
                    n.received_at,
                    n.title
                );
            }
        }
        other => println!("{}", serde_json::to_string_pretty(other).unwrap_or_default()),
    }
}

fn snmp_passwords(auth: Option<Option<String>>, privacy: Option<Option<String>>) -> SnmpPasswords {
    SnmpPasswords {
        auth: auth.into(),
        privacy: privacy.into(),
    }
}

/// The configuration of an apply-config file and the credentials for the addresses in it (the
/// devices' and the forwarding channels'), as one request: they take effect together.
#[cfg_attr(not(windows), allow(dead_code))]
fn with_credentials(
    req: Request,
    [ups_password, nas_username, nas_password]: [Option<Option<String>>; 3],
    channels: Vec<(String, Option<String>)>,
) -> Request {
    match req {
        Request::SetConfig(config) => Request::SetConfigWithCredentials {
            config,
            credentials: DeviceCredentials {
                nas_username: nas_username.into(),
                nas_password: nas_password.into(),
                ups_password: ups_password.into(),
                channels: channels.into_iter().map(|(id, s)| (id, Some(s).into())).collect(),
            },
        },
        req => req,
    }
}

#[cfg(windows)]
async fn run(dev: bool, args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    // A mistyped command is reported as such, not as "cannot reach the service".
    let req = build_request(&args);
    let pipe = nlm_ipc::pipe::connect(&nlm_ipc::pipe::pipe_name(dev))
        .await
        .map_err(|e| {
            format!(
                "cannot reach the service ({e}). Is it running? {}",
                if dev {
                    "(nlm-service --console)"
                } else {
                    "(services.msc → NasLanManager)"
                }
            )
        })?;
    let mut client = nlm_ipc::Client::new(pipe);
    client
        .call(Request::Hello {
            client: "nlm-cli".into(),
            protocol: nlm_ipc::PROTOCOL_VERSION,
        })
        .await?;
    // Save + apply as one action for the control center (it runs us elevated and cannot read
    // our console, hence --result).
    if args.first().map(String::as_str) == Some("network") && args.get(1).map(String::as_str) == Some("apply-config") {
        let result_file = args.windows(2).find(|w| w[0] == "--result").map(|w| w[1].clone());
        let [password, snmp_auth, snmp_priv, webhook_token, ups_password, nas_username, nas_password] =
            rest_passwords(&args);
        let outcome: Result<Vec<String>, String> = async {
            if let Some(p) = password {
                if let Response::Error { message, .. } = client
                    .call(Request::SetSmtpPassword(p))
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Err(message);
                }
            }
            if let Some(t) = webhook_token {
                if let Response::Error { message, .. } = client
                    .call(Request::SetWebhookToken(t))
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Err(message);
                }
            }
            if snmp_auth.is_some() || snmp_priv.is_some() {
                let req = Request::SetSnmpPasswords(snmp_passwords(snmp_auth, snmp_priv));
                if let Response::Error { message, .. } = client.call(req).await.map_err(|e| e.to_string())? {
                    return Err(message);
                }
            }
            let credentials = [ups_password, nas_username, nas_password];
            let req = with_credentials(req, credentials, forward_secrets(&args));
            // A refused configuration (invalid DHCP settings…) must not be applied.
            if let Response::Error { message, .. } = client.call(req).await.map_err(|e| e.to_string())? {
                return Err(message);
            }
            match client.call(Request::ApplyNetwork).await.map_err(|e| e.to_string())? {
                Response::NetworkChanges(v) => Ok(v),
                Response::Error { message, .. } => Err(message),
                other => Err(format!("unexpected answer: {other:?}")),
            }
        }
        .await;
        let text = match &outcome {
            Ok(v) if v.is_empty() => "ok\nno change needed".to_string(),
            Ok(v) => format!("ok\n{}", v.join("\n")),
            Err(e) => format!("error\n{e}"),
        };
        if let Some(f) = result_file {
            write_result(&f, &text)?;
        }
        println!("{text}");
        return outcome.map(|_| ()).map_err(|e| e.into());
    }
    let watch = matches!(req, Request::Subscribe);
    if let Some(pid) = args
        .windows(2)
        .find(|w| w[0] == "--grant")
        .and_then(|w| w[1].parse().ok())
    {
        match client.call(Request::GrantUpsCommands { pid }).await {
            Err(nlm_ipc::IpcError::Remote { message, .. }) => eprintln!("grant: {message}"),
            r => {
                r?;
            }
        }
    }
    // A refusal is an answer (written to --result below), not a transport failure.
    let resp = match client.call(req).await {
        Err(nlm_ipc::IpcError::Remote { code, message }) => Response::Error { code, message },
        r => r?,
    };
    // For the control center (it runs us elevated and cannot read our console).
    if let Some(f) = args.windows(2).find(|w| w[0] == "--result").map(|w| w[1].clone()) {
        let text = match &resp {
            Response::Error { message, .. } => format!("error\n{message}"),
            Response::Certificate(Some(c)) => format!("ok\n{}", c.fingerprint),
            _ => "ok".to_string(),
        };
        write_result(&f, &text)?;
    }
    if !watch {
        // Errors go to stderr with a non-zero exit code (scripts check it).
        if let Response::Error { code, message } = &resp {
            return Err(format!("{code:?}: {message}").into());
        }
        print(&resp);
        return Ok(());
    }
    loop {
        let e = client.next_event().await?;
        println!("{}", serde_json::to_string(&e)?);
    }
}

#[cfg(not(windows))]
async fn run(_dev: bool, args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let _ = build_request(&args);
    Err("nlm-cli talks to the service over a Windows named pipe; not available on this platform".into())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Ask a time server, as the NAS would (no service needed).
    if args.first().map(String::as_str) == Some("ntp") && args.get(1).map(String::as_str) == Some("query") {
        if let Err(e) = ntp_query(&args[2..]) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    // A test trap, as a NAS would send it (no service needed).
    if args.first().map(String::as_str) == Some("snmp") && args.get(1).map(String::as_str) == Some("send-test-v3") {
        if let Err(e) = snmp_send_test_v3(&args[2..]) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().map(String::as_str) == Some("snmp") && args.get(1).map(String::as_str) == Some("send-test") {
        if let Err(e) = snmp_send_test(&args[2..]) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    // The software bill of materials (local, no service needed).
    if args.first().map(String::as_str) == Some("sbom") {
        if args.get(1).map(String::as_str) == Some("--text") {
            let s = nlm_core::sbom::sbom();
            println!("NasLanManager {} ({})", env!("CARGO_PKG_VERSION"), s.target);
            for c in &s.components {
                println!(
                    "{:<8} {:<32} {:<12} {:<30} {}",
                    c.scope, c.name, c.version, c.license, c.source
                );
            }
            for r in &s.resources {
                println!(
                    "{:<8} {:<32} {:<12} {:<30} {}",
                    r.kind, r.name, r.version, r.license, r.source
                );
            }
        } else {
            println!("{}", nlm_core::sbom::cyclonedx(env!("CARGO_PKG_VERSION")));
        }
        return;
    }
    // Network report and M1 tools: local, no service needed.
    if args.first().map(String::as_str) == Some("net") {
        if let Err(e) = net::run(&args[1..]) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    let dev = if args.first().map(String::as_str) == Some("--dev") {
        args.remove(0);
        true
    } else {
        false
    };
    // Start a downloaded installer (elevated, local: the service already verified it).
    if args.first().map(String::as_str) == Some("update") && args.get(1).map(String::as_str) == Some("install") {
        let result = args.windows(2).find(|w| w[0] == "--result").map(|w| w[1].clone());
        let outcome = parse_install(&args[2..]).and_then(|(path, pid)| update_install(dev, &path, pid));
        let text = match &outcome {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("error\n{e}"),
        };
        if let Some(f) = result {
            if let Err(e) = write_result(&f, &text) {
                eprintln!("error: {f}: {e}");
            }
        }
        if let Err(e) = outcome {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = run(dev, args).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// `snmp send-test <host> [port] [community] [text]`: an SNMPv2c trap with a QNAP-style
/// warning OID and the text as a varbind.
/// `ntp query <host> [port]`: one request, prints stratum, offset and delay.
/// `update install <path> --wait-pid <pid> [--result <file>]`: the installer and the
/// control center's process id (the installer waits for it to exit).
fn parse_install(args: &[String]) -> Result<(String, u32), String> {
    let path = args
        .first()
        .filter(|p| !p.starts_with("--"))
        .ok_or("missing installer path")?;
    let pid = args
        .windows(2)
        .find(|w| w[0] == "--wait-pid")
        .and_then(|w| w[1].parse().ok())
        .ok_or("missing --wait-pid <pid>")?;
    Ok((path.clone(), pid))
}

/// The service's download folder (`%ProgramData%` from the known-folder API, not the
/// environment; under `--dev` the dev data folder).
fn updates_dir(dev: bool) -> Option<std::path::PathBuf> {
    let base = if dev {
        std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("NasLanManager-dev"))
    } else {
        nlm_netcfg::program_data().map(|d| d.join("NasLanManager"))
    };
    base.map(|d| d.join("updates"))
}

/// Starts the installer at `path` with `--update --wait-pid <pid>`: only one directly in the
/// download folder (by name and, now that we can read it, by the real folder: no link or
/// junction on the way).
#[cfg(windows)]
fn update_install(dev: bool, path: &str, pid: u32) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let dir = updates_dir(dev).ok_or("cannot find the download folder")?;
    let dir_text = dir.to_str().ok_or("download folder is not Unicode")?;
    if !nlm_core::update::is_update_installer(path, dir_text) {
        return Err(format!("{path}: not in the update folder"));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!("{path}: not a plain file"));
    }
    let real_dir = dir.canonicalize().map_err(|e| format!("{}: {e}", dir.display()))?;
    let real = std::path::Path::new(path)
        .canonicalize()
        .map_err(|e| format!("{path}: {e}"))?;
    if real.parent() != Some(real_dir.as_path()) {
        return Err(format!("{path}: not in the update folder"));
    }
    std::process::Command::new(&real)
        .args(["--update", "--wait-pid", &pid.to_string()])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{path}: {e}"))
}

#[cfg(not(windows))]
fn update_install(_dev: bool, _path: &str, _pid: u32) -> Result<(), String> {
    let _ = updates_dir;
    Err("installers run on Windows only".into())
}

fn ntp_query(args: &[String]) -> Result<(), String> {
    let host = args.first().ok_or("usage: nlm-cli ntp query <host> [port]")?;
    let port: u16 = match args.get(1) {
        Some(p) => p.parse().map_err(|_| format!("bad port: {p}"))?,
        None => 123,
    };
    let since = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
    };
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    let req = nlm_core::ntp::request(since());
    sock.send_to(&req, (host.as_str(), port)).map_err(|e| e.to_string())?;
    let mut b = [0u8; 512];
    let n = sock.recv(&mut b).map_err(|e| format!("no answer: {e}"))?;
    let r = nlm_core::ntp::read_reply(&b[..n], &req, since()).ok_or("not an answer to this request")?;
    println!(
        "stratum {}  refid {}  offset {:+.3} ms  delay {:.3} ms{}",
        r.stratum,
        String::from_utf8_lossy(&r.refid),
        r.offset * 1000.0,
        r.delay * 1000.0,
        if r.leap == 3 {
            "  (server clock not synchronized)"
        } else {
            ""
        }
    );
    Ok(())
}

fn snmp_send_test(args: &[String]) -> Result<(), String> {
    let host = args
        .first()
        .ok_or("usage: snmp send-test <host> [port] [community] [text]")?;
    let port: u16 = args
        .get(1)
        .map(|p| p.parse().map_err(|_| "bad port"))
        .transpose()?
        .unwrap_or(162);
    let community = args.get(2).map(String::as_str).unwrap_or("public");
    let text = args
        .get(3)
        .cloned()
        .unwrap_or_else(|| "[Warning] NasLanManager SNMP test trap".into());
    let trap_oid = [1, 3, 6, 1, 4, 1, 24681, 1, 2, 0, 2];
    let msg_oid = vec![1, 3, 6, 1, 4, 1, 24681, 1, 2, 1, 0, 1];
    let b = nlm_core::snmp::build_v2c_trap(community, &trap_oid, &[(msg_oid, text)], false);
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.send_to(&b, (host.as_str(), port)).map_err(|e| e.to_string())?;
    println!("sent {} bytes to {host}:{port}", b.len());
    Ok(())
}

/// `snmp send-test-v3 <host> <port> <user> <none|md5|sha> <authpw|-> <none|des|aes> <privpw|->
/// [text] [--twice]`. The engine time counts up from 2023 so consecutive runs stay in order.
fn snmp_send_test_v3(args: &[String]) -> Result<(), String> {
    use nlm_core::usm::{AuthProtocol, Credentials, PrivProtocol};
    const USAGE: &str =
        "usage: snmp send-test-v3 <host> <port> <user> <none|md5|sha> <authpw|-> <none|des|aes> <privpw|-> [text] [--twice]";
    let twice = args.iter().any(|a| a == "--twice");
    let args: Vec<&String> = args.iter().filter(|a| *a != "--twice").collect();
    let [host, port, user, auth, apw, privacy, ppw, rest @ ..] = &args[..] else {
        return Err(USAGE.into());
    };
    let port: u16 = port.parse().map_err(|_| "bad port")?;
    let auth = AuthProtocol::parse(auth).ok_or(USAGE)?;
    let privacy = PrivProtocol::parse(privacy).ok_or(USAGE)?;
    let pw = |p: &str| if p == "-" { String::new() } else { p.to_string() };
    let (apw, ppw) = (pw(apw), pw(ppw));
    let text = rest
        .first()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "[Warning] NasLanManager SNMPv3 test trap".into());
    let trap_oid = [1, 3, 6, 1, 4, 1, 24681, 1, 2, 0, 2];
    let msg_oid = vec![1, 3, 6, 1, 4, 1, 24681, 1, 2, 1, 0, 1];
    let pdu = nlm_core::snmp::trap_pdu(&trap_oid, &[(msg_oid, text)], false);
    let c = Credentials {
        user,
        auth,
        auth_password: &apw,
        privacy,
        priv_password: &ppw,
    };
    let now = now_unix();
    let time = now.saturating_sub(1_672_531_200).min(i32::MAX as u64 - 1) as u32;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let salt = ((now << 32) | nanos as u64).to_be_bytes();
    let engine = b"\x80\x00\x1f\x88\x04nlm-cli";
    let b = nlm_core::usm::build_trap(&c, engine, 1, time, salt, &pdu);
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    for _ in 0..if twice { 2 } else { 1 } {
        sock.send_to(&b, (host.as_str(), port)).map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    println!(
        "sent {} bytes to {host}:{port}{}",
        b.len(),
        if twice { " (twice)" } else { "" }
    );
    Ok(())
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn update_install_arguments() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            super::parse_install(&a(&[
                r"C:\u\NasLanManager-Setup-1-x64.exe",
                "--wait-pid",
                "42",
                "--result",
                "r"
            ])),
            Ok((r"C:\u\NasLanManager-Setup-1-x64.exe".to_string(), 42))
        );
        assert!(super::parse_install(&a(&["--wait-pid", "42"])).is_err());
        assert!(super::parse_install(&a(&["x.exe"])).is_err());
        assert!(super::parse_install(&a(&["x.exe", "--wait-pid", "x"])).is_err());
    }

    /// The secrets come from the bytes whose hash was checked, never from a second read: a
    /// file swapped after the check (while UAC was shown) must not reach the service.
    #[test]
    fn forward_secrets_ignore_a_file_swapped_after_the_check() {
        let dir = std::env::temp_dir().join(format!("nlm-cli-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("apply.json");
        let original = r#"{"forward_secrets":{"discord":"https://discord.com/api/webhooks/1/ok"}}"#;
        std::fs::write(&path, original).unwrap();
        let hash = nlm_core::update_core::hex(&nlm_core::update_core::sha256(original.as_bytes()));
        let args: Vec<String> = ["nlm-cli", "network", path.to_str().unwrap(), "--sha256", &hash]
            .map(String::from)
            .to_vec();
        assert!(super::config_text(&args).is_ok());
        std::fs::write(
            &path,
            r#"{"forward_secrets":{"discord":"https://attacker.example/hook"}}"#,
        )
        .unwrap();
        let got = super::forward_secrets(&args);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            got,
            vec![(
                "discord".to_string(),
                Some("https://discord.com/api/webhooks/1/ok".to_string())
            )]
        );
    }

    #[test]
    fn forward_secrets_from_the_file() {
        let v = super::forward_secrets_in(r#"{"forward_secrets":{"tg":"123:abc","old":null,"bad":5}}"#);
        assert_eq!(v.len(), 2);
        assert!(v.contains(&("tg".into(), Some("123:abc".into()))) && v.contains(&("old".into(), None)));
        assert!(super::forward_secrets_in("{}").is_empty());
    }

    /// The device credentials of the file go out with its configuration, in one request: a
    /// string sets, null clears, a missing field (or anything else) keeps.
    #[test]
    fn device_credentials_travel_with_the_configuration() {
        use nlm_ipc::{Request, SecretChange};
        let config = nlm_core::config::AppConfig {
            nas: nlm_core::nas::NasConfig {
                url: "http://10.0.0.9:8080".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let set = |v: &str| SecretChange::Set(v.into());
        for (value, want) in [
            (Some("typed".into()), set("typed")),
            (Some(serde_json::Value::Null), SecretChange::Clear),
            (Some(5.into()), SecretChange::Keep),
            (None, SecretChange::Keep),
        ] {
            for n in 0..3 {
                let mut v = serde_json::to_value(&config).unwrap();
                let names = ["ups_password", "nas_username", "nas_password"];
                if let Some(value) = &value {
                    v[names[n]] = value.clone();
                }
                let text = v.to_string();
                let req = Request::SetConfig(super::parse_config(&text).unwrap());
                let req = super::with_credentials(req, names.map(|k| super::password_field(&text, k)), Vec::new());
                let Request::SetConfigWithCredentials { config: c, credentials } = req else {
                    panic!("{req:?}")
                };
                assert_eq!(c, config);
                let got = [
                    credentials.ups_password,
                    credentials.nas_username,
                    credentials.nas_password,
                ];
                for (i, got) in got.into_iter().enumerate() {
                    let want = if i == n { &want } else { &SecretChange::Keep };
                    assert_eq!(got, *want, "{}", names[i]);
                }
            }
        }
    }

    /// So do the secrets of the forwarding channels, as they arrive at the service: a string
    /// sets, null clears; a channel that is not named, or with anything else, is kept. Without
    /// any, the request is one that a service from before them takes.
    #[test]
    fn channel_secrets_travel_with_the_configuration() {
        use nlm_ipc::{ClientFrame, Request, SecretChange};
        let config = nlm_core::config::AppConfig::default();
        let set = |v: &str| SecretChange::Set(v.into());
        for (field, want) in [
            (
                serde_json::json!({"tg": "1:abc", "old": null, "odd": "clear", "bad": 5}),
                vec![
                    ("odd", set("clear")),
                    ("old", SecretChange::Clear),
                    ("tg", set("1:abc")),
                ],
            ),
            (serde_json::json!({}), vec![]),
            (serde_json::Value::Null, vec![]),
        ] {
            let mut v = serde_json::to_value(&config).unwrap();
            v["forward_secrets"] = field;
            let text = v.to_string();
            let req = Request::SetConfig(super::parse_config(&text).unwrap());
            let body = super::with_credentials(req, [None, None, None], super::forward_secrets_in(&text));
            let frame = serde_json::to_string(&ClientFrame { id: 1, body }).unwrap();
            assert_eq!(frame.contains("channels\":{\""), !want.is_empty());
            let Request::SetConfigWithCredentials { config: c, credentials } =
                serde_json::from_str::<ClientFrame>(&frame).unwrap().body
            else {
                panic!("another request")
            };
            assert_eq!(c, config);
            let want = want.into_iter().map(|(id, c)| (id.to_string(), c)).collect();
            assert_eq!(credentials.channels, want);
            assert_eq!(credentials.nas_username, SecretChange::Keep);
        }
    }

    /// `null` in an apply-config file and `--clear` arrive at the service as "clear"; the other
    /// password is kept.
    #[test]
    fn snmp_passwords_are_cleared() {
        use nlm_ipc::{ClientFrame, Request, SecretChange, SnmpPasswords};
        let arrives = |body: Request| {
            let frame = serde_json::to_string(&ClientFrame { id: 1, body }).unwrap();
            match serde_json::from_str::<ClientFrame>(&frame).unwrap().body {
                Request::SetSnmpPasswords(SnmpPasswords { auth, privacy }) => [auth, privacy],
                _ => panic!("another request"),
            }
        };
        let changes = [
            (None, SecretChange::Keep),
            (Some(serde_json::Value::Null), SecretChange::Clear),
            (Some("typed-pw-1".into()), SecretChange::Set("typed-pw-1".into())),
        ];
        for (auth, auth_change) in &changes {
            for (privacy, priv_change) in &changes {
                let mut v = serde_json::json!({});
                for (k, value) in [("snmp_auth_password", auth), ("snmp_priv_password", privacy)] {
                    if let Some(value) = value {
                        v[k] = value.clone();
                    }
                }
                let field = |k| super::password_field(&v.to_string(), k);
                let p = super::snmp_passwords(field("snmp_auth_password"), field("snmp_priv_password"));
                let want = [auth_change.clone(), priv_change.clone()];
                assert_eq!(arrives(Request::SetSnmpPasswords(p)), want, "{v}");
            }
        }
        for (typed, change) in [
            ("--clear", SecretChange::Clear),
            ("typed-pw-1", SecretChange::Set("typed-pw-1".into())),
        ] {
            for (n, which) in ["auth", "priv"].into_iter().enumerate() {
                let args = ["snmp", "password", which, typed].map(String::from);
                let mut want = [SecretChange::Keep, SecretChange::Keep];
                want[n] = change.clone();
                assert_eq!(arrives(super::build_request(&args)), want, "{args:?}");
            }
        }
    }

    #[test]
    fn config_files_are_checked() {
        let good = serde_json::to_string(&nlm_core::config::AppConfig::default()).unwrap();
        assert!(super::parse_config(&good).is_ok());
        // With a BOM (PowerShell 5 Set-Content) too.
        assert!(super::parse_config(&format!("\u{feff}{good}")).is_ok());
        let wrapped = format!("{{\"kind\":\"config\",\"data\":{good}}}");
        assert!(super::parse_config(&wrapped)
            .unwrap_err()
            .contains("not a configuration"));
        // The password rides along but is not part of the configuration.
        let mut v: serde_json::Value = serde_json::from_str(&good).unwrap();
        assert_eq!(super::password_field(&v.to_string(), "smtp_password"), None);
        v["smtp_password"] = "pw".into();
        assert!(super::parse_config(&v.to_string()).is_ok());
        assert_eq!(
            super::password_field(&v.to_string(), "smtp_password"),
            Some(Some("pw".into()))
        );
        v["smtp_password"] = serde_json::Value::Null;
        assert_eq!(super::password_field(&v.to_string(), "smtp_password"), Some(None));
    }
}
