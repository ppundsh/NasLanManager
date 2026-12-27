//! nlm-manager: tray icon and Win11 toasts for NasLanManager.
//!
//!   nlm-manager          talk to the installed service
//!   nlm-manager --dev    talk to `nlm-service --console`
//!
//! Threads: the main thread runs the Win32 message loop (tray icon, menu); a background
//! thread runs tokio, keeps a subscription to the service and shows toasts.

// Always a GUI program (no console window of its own); started from a terminal it writes its
// log lines to that terminal (see `attach_parent_console`).
#![windows_subsystem = "windows"]

#[cfg_attr(not(windows), allow(dead_code))]
mod about;
#[cfg_attr(not(windows), allow(dead_code))]
mod bridge;
#[cfg_attr(not(windows), allow(dead_code))]
mod countdown;
#[cfg_attr(not(windows), allow(dead_code))]
mod form;
#[cfg_attr(not(windows), allow(dead_code))]
mod forward;
mod guard_page;
#[cfg_attr(not(windows), allow(dead_code))]
mod inbox;
mod ja;
#[cfg_attr(not(windows), allow(dead_code))]
mod jumplist;
#[cfg_attr(not(windows), allow(dead_code))]
mod nas;
#[cfg_attr(not(windows), allow(dead_code))]
mod network;
#[cfg_attr(not(windows), allow(dead_code))]
mod nutnames;
#[cfg_attr(not(windows), allow(dead_code))]
mod overview;
mod prefs;
#[cfg_attr(not(windows), allow(dead_code))]
mod receivers;
#[cfg_attr(not(windows), allow(dead_code))]
mod settings_home;
#[cfg_attr(not(windows), allow(dead_code))]
mod settings_search;
#[cfg_attr(not(windows), allow(dead_code))]
mod text;
#[cfg_attr(not(windows), allow(dead_code))]
mod ui;
#[cfg_attr(not(windows), allow(dead_code))]
mod ups;

#[cfg(windows)]
mod center;
#[cfg(windows)]
mod handoff;
#[cfg(windows)]
mod jumpwin;
#[cfg(windows)]
mod link;
#[cfg(windows)]
mod toast;
#[cfg(windows)]
mod tray;

#[cfg(windows)]
fn main() {
    nlm_fluent::win::attach_parent_console();
    let args: Vec<String> = std::env::args().collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    // The countdown reminder with made-up data (debug builds only): no service, no commands.
    #[cfg(debug_assertions)]
    if has("--preview-countdown") {
        countdown::host::preview(&args);
        return;
    }
    let dev = has("--dev");
    install_panic_log(dev);
    prefs::init(dev);
    // Started by the Run entry at sign-in, but this user turned that off.
    if has("--autostart") && !prefs::get().autostart {
        return;
    }
    // What this start asks for: the sign-in start only puts the icon in the tray; any other
    // (Start menu, taskbar, jump list) opens the window, on a page when one is named.
    let action = tray::Action::from_args(&args);
    if !tray::single_instance(dev) {
        // Already running: that one does it (shows its window, cancels…).
        tray::forward_to_running(dev, action);
        return;
    }
    tray::set_start_action(action);
    nlm_fluent::win::init_dpi_awareness();
    nlm_fluent::frame::set_cjk_ui(tray::lang().cjk());
    toast::register_app_id();
    link::start(dev);
    // In the background, and whatever happens to it: start-up does not depend on it.
    let _ = std::thread::Builder::new()
        .name("clean-up".into())
        .spawn(move || handoff::clean_up(dev));
    tray::run();
}

/// A panic inside the window procedure cannot unwind into Windows and aborts the process
/// without a word, so the hook records message, location and backtrace first:
/// `%LOCALAPPDATA%\NasLanManager[-dev]\manager-crash.log` (and stderr).
#[cfg(windows)]
fn install_panic_log(dev: bool) {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::PathBuf::from(d).join(if dev { "NasLanManager-dev" } else { "NasLanManager" }));
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let text = format!(
            "=== nlm-manager {} panic at unix {secs} (thread {thread})\n{info}\n{bt}\n",
            env!("CARGO_PKG_VERSION")
        );
        if let Some(dir) = &dir {
            let _ = std::fs::create_dir_all(dir);
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("manager-crash.log"))
            {
                let _ = f.write_all(text.as_bytes());
            }
        }
        default(info);
    }));
}

#[cfg(not(windows))]
fn main() {
    eprintln!("nlm-manager runs on Windows only");
    std::process::exit(2);
}
