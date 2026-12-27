//! nlm-service
//!
//!   nlm-service              run as the Windows service (started by the SCM)
//!   nlm-service --console    run in the foreground for development (separate data folder
//!                            and pipe name: NasLanManager-dev)
//!   nlm-service --install    register the service (development helper; the installer does
//!   nlm-service --uninstall  this in releases). Both need an elevated prompt.
//!   nlm-service --revert-network   undo every network change recorded in the journal
//!                            (the uninstaller runs this; elevated)

#[cfg(windows)]
use log::error;
use log::info;
use nlm_service::app::App;
use nlm_service::{keyfile, logger, paths};
use std::time::Duration;
use tokio::sync::watch;

#[cfg(windows)]
mod winservice;

pub const SERVICE_NAME: &str = nlm_core::PRODUCT;

/// Runs until `shutdown` flips to true. The console mode (`dev`) also ends, with the error,
/// when its pipe fails; the installed service keeps running then (see `pipe_server::run`).
pub async fn run(dev: bool, mut shutdown: watch::Receiver<bool>) -> Result<(), Box<dyn std::error::Error>> {
    let dir = paths::data_dir(dev);
    #[cfg(windows)]
    {
        if dev {
            std::fs::create_dir_all(&dir)?;
        } else {
            use nlm_service::winsec;
            // H2: the folder itself a junction / link (into a folder some user controls):
            // moved aside, a real one made.
            // A junction or link anywhere inside (planted while the folder was still
            // writable by a user) is handled before the tree reset, so the reset never runs
            // through one into a folder elsewhere (2026-12 review).
            if dir.exists() && winsec::has_reparse_point(&dir) {
                let aside = winsec::replace_untrusted(&dir)?;
                eprintln!("data folder was a link; moved to {}", aside.display());
            }
            winsec::create_private_dir(&dir)?;
            // F12: whoever created the folder, it ends up SYSTEM + Administrators only. When
            // that fails and the owner is not trusted, the service does not read anything
            // from it.
            let locked = winsec::lock_down(&dir);
            // H2: after the reset only administrators can change the tree; a junction or
            // link still inside it (planted before) gets the whole folder replaced.
            if locked.is_ok() && winsec::has_reparse_point(&dir) {
                let aside = winsec::replace_untrusted(&dir)?;
                eprintln!("data folder held links; moved to {}", aside.display());
            }
            if let Err(e) = locked {
                if !nlm_service::winsec::trusted_owner(&dir) {
                    return Err(format!(
                        "{}: the data folder is owned by another account and its permissions cannot be reset ({e}); \
                         remove it as an administrator and reinstall",
                        dir.display()
                    )
                    .into());
                }
            }
        }
    }
    #[cfg(not(windows))]
    std::fs::create_dir_all(&dir)?;

    logger::init(&paths::log_dir(&dir), dev);
    // A panic on any thread goes to service.log (a service has no console to show it).
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        log::error!("panic on thread {thread}: {info}\n{bt}");
        log::logger().flush();
    }));
    info!(
        "NasLanManager service {} starting, data in {}",
        env!("CARGO_PKG_VERSION"),
        dir.display()
    );

    let key = keyfile::load_or_create(&paths::key_path(&dir))?;
    let app = App::open(&dir, &key).await?;
    #[cfg(windows)]
    if !dev {
        let d = dir.clone();
        tokio::task::spawn_blocking(move || {
            let ch = nlm_service::netmode::SystemChanger {
                program: std::env::current_exe().unwrap_or_default(),
            };
            for e in nlm_service::netmode::NetMode::new(&d).refresh_firewall(&ch) {
                log::warn!("firewall refresh: {e}");
            }
        });
    }
    drop(key);

    // DHCP for the direct link (waits until the configuration and the adapter allow it).
    let dhcp = {
        let events = app.event_sender();
        let opts = nlm_service::dhcp::Options::new(
            dir.join("dhcp-leases.json"),
            Box::new(move |st| {
                let _ = events.send(nlm_ipc::Event::Dhcp(st.clone()));
            }),
        );
        nlm_service::dhcp::start(nlm_service::dhcp::SystemNet, app.config().await.network, opts)
    };
    app.attach_dhcp(dhcp.clone());
    app.attach_smtp(nlm_service::smtp::start(app.clone(), shutdown.clone()));
    app.attach_syslog(nlm_service::syslog::start(app.clone(), shutdown.clone()));
    app.attach_snmp(nlm_service::snmp::start(app.clone(), shutdown.clone()));
    app.attach_ntp(nlm_service::ntp::start(app.clone(), shutdown.clone()));
    app.attach_webhook(nlm_service::webhook::start(app.clone(), shutdown.clone()));
    app.attach_forward(nlm_service::forward::start(app.clone(), shutdown.clone()));
    app.attach_ups(nlm_service::ups::start(app.clone(), shutdown.clone()));
    app.attach_nas(nlm_service::nas::start(app.clone(), shutdown.clone()));
    app.attach_guard(nlm_service::guard::start(app.clone(), shutdown.clone()));
    nlm_service::update::start(app.clone(), shutdown.clone());

    // Retention: once at start, then hourly.
    {
        let app = app.clone();
        let mut stop = shutdown.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            loop {
                tokio::select! {
                    _ = tick.tick() => app.retention_tick().await,
                    _ = stop.changed() => break,
                }
            }
        });
    }

    // Until told to stop. The installed service keeps running without its pipe (and tries
    // it again); only the console mode ends when the pipe fails, through the same steps as
    // any stop.
    #[cfg(windows)]
    let pipe = nlm_service::pipe_server::run(app.clone(), nlm_ipc::pipe::pipe_name(dev), dev, &mut shutdown).await;
    #[cfg(not(windows))]
    {
        let _ = shutdown.changed().await;
    }
    app.wait_network_idle(Duration::from_secs(60)).await;
    dhcp.stop();
    if let Some(u) = app.ups_handle() {
        u.wait_recorded();
    }
    #[cfg(windows)]
    if let Err(failed) = pipe {
        // The console prints it and exits with 1.
        error!("stopped: {failed}");
        log::logger().flush();
        return Err(failed.into());
    }
    info!("stopped");
    log::logger().flush();
    Ok(())
}

fn console() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let (tx, rx) = watch::channel(false);
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = tx.send(true);
        });
        if let Err(e) = run(true, rx).await {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    });
}

/// Undoes the recorded network changes of the installed service (uninstall).
fn revert_network() {
    let dir = paths::data_dir(false);
    let ch = nlm_service::netmode::SystemChanger {
        program: std::env::current_exe().unwrap_or_default(),
    };
    for e in nlm_service::guard::unpin_all(&dir) {
        eprintln!("pinned neighbor: {e}");
    }
    match nlm_service::netmode::NetMode::new(&dir).revert(&ch) {
        Ok(done) => {
            for d in &done {
                println!("{d}");
            }
            if done.is_empty() {
                println!("nothing to undo");
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

fn main() {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--console") => console(),
        Some("--revert-network") => revert_network(),
        #[cfg(windows)]
        Some("--install") => winservice::install(),
        #[cfg(windows)]
        Some("--uninstall") => winservice::uninstall(),
        #[cfg(windows)]
        None => winservice::dispatch(),
        _ => {
            eprintln!("usage: nlm-service [--console | --install | --uninstall | --revert-network]");
            std::process::exit(2);
        }
    }
}
