//! Tray icon, its menu and the Win32 message loop (main thread).

use crate::center;
use crate::link::{self, Command};
use crate::text::{self, tr, Lang};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SetForegroundWindow, TrackPopupMenu, TranslateMessage, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_NULL,
    WNDCLASSEXW,
};

const WM_TRAY: u32 = WM_APP + 1;
const WM_STATUS: u32 = WM_APP + 2;
/// From a second start: wParam is an [`Action`] code.
const WM_REMOTE: u32 = WM_APP + 3;
/// NAS or UPS state changed: maybe rebuild the jump list.
const WM_JUMP: u32 = WM_APP + 4;
/// The UPS countdown started, changed or ended: open, update or close its reminder window.
const WM_COUNTDOWN: u32 = WM_APP + 5;
const TRAY_ID: u32 = 1;
const ID_OPEN: usize = 5;
const ID_READ_ALL: usize = 10;
const ID_STOP_SHUTDOWN: usize = 11;
const ID_NAS: usize = 20;
const ID_UPS: usize = 21;
const ID_EXIT: usize = 99;

static HWND_VAL: AtomicIsize = AtomicIsize::new(0);
static START_ACTION: AtomicU32 = AtomicU32::new(0);

/// What a start of the program asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Sign-in start (Run entry): only the tray icon.
    TrayOnly,
    /// Show the control center, on a page when one is given.
    Open(Option<crate::ui::Page>),
    /// Stop a UPS shutdown that is counting down (jump list), then show the UPS page.
    CancelShutdown,
}

impl Action {
    /// `--autostart`, `--cancel-shutdown`, `--open overview|inbox|forward|nas|ups|network|settings|about`.
    pub fn from_args(args: &[String]) -> Self {
        use crate::ui::Page;
        let has = |a: &str| args.iter().any(|x| x == a);
        if has("--cancel-shutdown") {
            return Action::CancelShutdown;
        }
        if has("--autostart") {
            return Action::TrayOnly;
        }
        let page = args
            .windows(2)
            .find(|w| w[0] == "--open")
            .and_then(|w| match w[1].as_str() {
                "overview" => Some(Page::Overview),
                "inbox" => Some(Page::Notifications),
                "forward" => Some(Page::Forward),
                "nas" => Some(Page::Nas),
                "ups" => Some(Page::Ups),
                "network" => Some(Page::Network),
                "settings" => Some(Page::Settings),
                "about" => Some(Page::About),
                _ => None,
            });
        Action::Open(page)
    }

    fn code(self) -> u32 {
        match self {
            Action::TrayOnly => 0,
            Action::Open(None) => 1,
            Action::CancelShutdown => 2,
            Action::Open(Some(p)) => 10 + crate::ui::PAGES.iter().position(|x| *x == p).unwrap_or(0) as u32,
        }
    }

    fn from_code(c: u32) -> Self {
        match c {
            0 => Action::TrayOnly,
            2 => Action::CancelShutdown,
            n if n >= 10 => Action::Open(crate::ui::PAGES.get((n - 10) as usize).copied()),
            _ => Action::Open(None),
        }
    }

    fn run(self) {
        let l = lang();
        match self {
            Action::TrayOnly => {}
            Action::Open(None) => center::open(l),
            Action::Open(Some(p)) => center::open_page(l, p),
            Action::CancelShutdown => {
                link::send(Command::Ui(crate::bridge::UiCommand::CancelShutdown));
                center::open_page(l, crate::ui::Page::Ups);
            }
        }
    }
}

/// What to do once the tray is up (first start).
pub fn set_start_action(a: Action) {
    START_ACTION.store(a.code(), Ordering::Release);
}

fn class_name(dev: bool) -> PCWSTR {
    if dev {
        w!("NasLanManagerTray.dev")
    } else {
        w!("NasLanManagerTray")
    }
}

/// Hands `a` to the manager that is already running (its hidden tray window), and lets it
/// bring its window to the front.
pub fn forward_to_running(dev: bool, a: Action) {
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId};
    // The other one may still be starting: try for a few seconds.
    for _ in 0..30 {
        // SAFETY: plain window lookups and a posted message.
        unsafe {
            if let Ok(h) = FindWindowW(class_name(dev), PCWSTR::null()) {
                if !h.0.is_null() {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    if pid != 0 {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                    let _ = PostMessageW(Some(h), WM_REMOTE, WPARAM(a.code() as usize), LPARAM(0));
                    return;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// The language in use: the user's choice (Settings → 一般), else Windows' display language.
pub fn lang() -> Lang {
    crate::prefs::lang(system_lang())
}

fn system_lang() -> Lang {
    // SAFETY: plain query.
    let id = unsafe { GetUserDefaultUILanguage() };
    match id & 0x3ff {
        0x04 => Lang::Zh,
        0x11 => Lang::Ja,
        _ => Lang::En,
    }
}

/// False when another manager for the same mode is already running.
pub fn single_instance(dev: bool) -> bool {
    let name = if dev {
        w!("Local\\NasLanManager.Manager.dev")
    } else {
        w!("Local\\NasLanManager.Manager")
    };
    // SAFETY: the mutex handle is intentionally kept for the life of the process.
    unsafe {
        match CreateMutexW(None, true, name) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
}

/// Called from the link thread when the NAS or UPS state changed.
pub fn post_jump_list() {
    let h = HWND_VAL.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: posting to our own window; a stale handle just fails.
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut core::ffi::c_void)), WM_JUMP, WPARAM(0), LPARAM(0));
        }
    }
}

/// Writes the jump list's tasks in the current language (at start and after a language
/// change: they do not depend on anything else).
fn refresh_jump_list(_force: bool) {
    use std::sync::Mutex;
    static LAST: Mutex<Option<Lang>> = Mutex::new(None);
    let l = lang();
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if *last != Some(l) {
        crate::jumpwin::update(l);
        *last = Some(l);
    }
}

/// Called from the link thread when the countdown reminder has something to do.
pub fn post_countdown() {
    let h = HWND_VAL.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: posting to our own window; a stale handle just fails.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(h as *mut core::ffi::c_void)),
                WM_COUNTDOWN,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Called from the link thread when the status changed.
pub fn post_status_changed() {
    let h = HWND_VAL.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: posting to our own window; a stale handle just fails.
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut core::ffi::c_void)), WM_STATUS, WPARAM(0), LPARAM(0));
        }
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        ..Default::default()
    }
}

fn set_tip(d: &mut NOTIFYICONDATAW, s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(d.szTip.len() - 1).collect();
    d.szTip[..w.len()].copy_from_slice(&w);
    d.szTip[w.len()] = 0;
}

fn current_tip() -> String {
    let st = link::status();
    text::tooltip(lang(), st.connected, st.counts.unread)
}

unsafe fn add_icon(hwnd: HWND) {
    let mut d = icon_data(hwnd);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = nlm_fluent::win::app_icon(true);
    // A new icon (start, or Explorer restarted) shows this tip.
    let tip = current_tip();
    set_tip(&mut d, &tip);
    tip.clone_into(&mut SHOWN_TIP.lock().unwrap_or_else(|p| p.into_inner()));
    let _ = Shell_NotifyIconW(NIM_ADD, &d);
    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
}

/// The tooltip last given to the shell (status events come often; most change nothing).
static SHOWN_TIP: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// True when `tip` differs from what was last shown (and remembers it).
fn tip_changed(tip: &str) -> bool {
    let mut shown = SHOWN_TIP.lock().unwrap_or_else(|p| p.into_inner());
    if *shown == tip {
        return false;
    }
    tip.clone_into(&mut shown);
    true
}

unsafe fn update_tip(hwnd: HWND) {
    let tip = current_tip();
    if !tip_changed(&tip) {
        return;
    }
    let mut d = icon_data(hwnd);
    d.uFlags = NIF_TIP | NIF_SHOWTIP;
    set_tip(&mut d, &tip);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
}

unsafe fn remove_icon(hwnd: HWND) {
    let d = icon_data(hwnd);
    let _ = Shell_NotifyIconW(NIM_DELETE, &d);
}

unsafe fn show_menu(hwnd: HWND) {
    let lang = lang();
    let st = link::status();
    let Ok(menu) = CreatePopupMenu() else { return };
    let header = HSTRING::from(text::tooltip(lang, st.connected, st.counts.unread).replace('\n', " — "));
    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &header);
    // NAS disks and volumes, UPS: at a glance (clicking a line opens its page).
    let (nas, ups) = link::devices();
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let nas_line = HSTRING::from(crate::jumplist::nas_line(lang, nas.as_ref()));
    let _ = AppendMenuW(menu, MF_STRING, ID_NAS, &nas_line);
    for v in crate::jumplist::volume_lines(lang, nas.as_ref()) {
        let v = HSTRING::from(format!("　{v}"));
        let _ = AppendMenuW(menu, MF_STRING, ID_NAS, &v);
    }
    let ups_line = HSTRING::from(crate::jumplist::ups_line(lang, ups.as_ref()));
    let _ = AppendMenuW(menu, MF_STRING, ID_UPS, &ups_line);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let open = HSTRING::from(tr(lang, "開啟控制中心", "Open control center"));
    let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, &open);
    let read_all = HSTRING::from(tr(lang, "全部標為已讀", "Mark all as read"));
    let flags = if st.connected && st.counts.unread > 0 {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    };
    let _ = AppendMenuW(menu, flags, ID_READ_ALL, &read_all);
    // Always offered: stops a UPS countdown and a Windows shutdown already started.
    let stop = HSTRING::from(tr(lang, "停止關機", "Stop the shutdown"));
    let _ = AppendMenuW(
        menu,
        if st.connected { MF_STRING } else { MF_STRING | MF_GRAYED },
        ID_STOP_SHUTDOWN,
        &stop,
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let exit = HSTRING::from(tr(lang, "結束", "Exit"));
    let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, &exit);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    // Required so the menu closes when the user clicks elsewhere.
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        None,
        hwnd,
        None,
    );
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    match cmd.0 as usize {
        ID_OPEN => center::open(lang),
        ID_READ_ALL => link::send(Command::MarkAllRead),
        ID_STOP_SHUTDOWN => Action::CancelShutdown.run(),
        ID_NAS => center::open_page(lang, crate::ui::Page::Nas),
        ID_UPS => center::open_page(lang, crate::ui::Page::Ups),
        ID_EXIT => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event is in the low word of lParam.
            match (lp.0 as u32) & 0xffff {
                WM_CONTEXTMENU => show_menu(hwnd),
                NIN_SELECT => center::open(lang()),
                _ => {}
            }
            LRESULT(0)
        }
        WM_REMOTE => {
            Action::from_code(wp.0 as u32).run();
            LRESULT(0)
        }
        WM_JUMP => {
            refresh_jump_list(false);
            LRESULT(0)
        }
        WM_COUNTDOWN => {
            crate::countdown::host::sync();
            LRESULT(0)
        }
        WM_STATUS => {
            update_tip(hwnd);
            center::status_changed();
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_icon(hwnd);
            HWND_VAL.store(0, Ordering::Release);
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer restarted: the icon is gone, add it again.
            add_icon(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn run() {
    // SAFETY: standard Win32 window creation and message loop on the main thread.
    unsafe {
        // The UI thread is a single-threaded apartment (jump list, shell objects).
        let _ =
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        let class = class_name(link::dev());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // A hidden top-level window (not message-only) so it receives "TaskbarCreated".
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("NasLanManager"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        HWND_VAL.store(hwnd.0 as isize, Ordering::Release);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        add_icon(hwnd);
        // A countdown reported before this window existed could not be posted here.
        crate::countdown::host::sync();
        refresh_jump_list(true);
        Action::from_code(START_ACTION.load(Ordering::Acquire)).run();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    /// The tooltip goes to the shell only when its text changes.
    #[test]
    fn tip_is_sent_only_when_it_changes() {
        assert!(super::tip_changed("NasLanManager: 3 unread"));
        assert!(!super::tip_changed("NasLanManager: 3 unread"));
        assert!(super::tip_changed("NasLanManager: 4 unread"));
    }
}
