//! Win32 host: a top-level window with a custom title bar over the Mica backdrop (doc §4),
//! rendering an [`App`]'s [`Frame`] into a 32-bit DIB.
//!
//! All windows live on the thread that runs the message loop; other threads call [`wake`].

use crate::canvas::Canvas;
use crate::frame::{draw_shape, Align, Font, Frame, Measure, Op, TextOp};
use crate::metrics::{self as m, font_height, scale};
pub use crate::textinput::{Key, KeyReply};
use crate::theme::{Accent, Theme};
use crate::Rect;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Instant;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmDefWindowProc, DwmExtendFrameIntoClientArea, DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, GdiFlush, GetDC, GetTextExtentPoint32W, InvalidateRect, ReleaseDC, ScreenToClient,
    SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FONT_WEIGHT, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::{
    CloseThemeData, DrawThemeTextEx, OpenThemeData, DTTOPTS, DTT_COMPOSITED, DTT_TEXTCOLOR, HTHEME, MARGINS,
    WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VIRTUAL_KEY, VK_BACK,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowRect, IsIconic, IsZoomed, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, HTCAPTION, HTCLIENT, HTTOP, IDC_ARROW, IDC_HAND, IDC_IBEAM, MINMAXINFO,
    NCCALCSIZE_PARAMS, SIZE_MINIMIZED, SM_CXPADDEDBORDER, SM_CYCAPTION, SM_CYSIZEFRAME, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

const WM_NCCALCSIZE: u32 = 0x0083;
const WM_NCHITTEST: u32 = 0x0084;
const WM_NCLBUTTONDOWN: u32 = 0x00A1;
const WM_NCLBUTTONUP: u32 = 0x00A2;
const WM_SYSCOMMAND: u32 = 0x0112;
const HTMINBUTTON: isize = 8;
const HTMAXBUTTON: isize = 9;
const HTCLOSE: isize = 20;
const DWMWA_CAPTION_BUTTON_BOUNDS: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(5);
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
/// Posted by [`wake`]: the app should pull new data ([`App::poll`]).
const WM_APP_WAKE: u32 = WM_APP + 40;
const ANIM_TIMER: usize = 1;

/// Context for building a frame.
pub struct PaintCx<'a> {
    /// Size of the UI area (below the title bar).
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
    pub theme: &'a Theme,
    /// A Mica backdrop is active: leave the rail transparent and tint the page background.
    pub backdrop: bool,
    pub measure: &'a dyn Measure,
    pub now: Instant,
    /// Windows' animation effects are on (Settings › Accessibility › Visual effects).
    pub animations: bool,
}

/// Context for input events (coordinates are in the UI area).
pub struct EventCx<'a> {
    pub dpi: u32,
    /// Shift is held (mouse events: extends a text selection).
    pub shift: bool,
    pub w: i32,
    pub h: i32,
    pub measure: &'a dyn Measure,
    pub now: Instant,
}

/// A window's content. Every handler returns `true` when the window must be repainted.
pub trait App {
    fn title(&self) -> String;
    fn paint(&mut self, cx: &PaintCx) -> Frame;
    fn mouse_move(&mut self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
        false
    }
    fn mouse_down(&mut self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
        false
    }
    fn mouse_up(&mut self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
        false
    }
    fn mouse_leave(&mut self) -> bool {
        false
    }
    /// The pointer was taken away while a button was held (another window or the system
    /// has the mouse now): no release will come for that press, so end it and any drag
    /// without acting. Not called for an ordinary release. May come with nothing held.
    /// Returns whether to repaint.
    fn capture_lost(&mut self) -> bool {
        false
    }
    /// Right button released (window coordinates below the title bar).
    fn right_click(&mut self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
        false
    }
    fn wheel(&mut self, _delta: i32, _x: i32, _y: i32, _cx: &EventCx) -> bool {
        false
    }
    /// True while an animation is running (the window repaints at every display refresh).
    fn animating(&self, _now: Instant) -> bool {
        false
    }
    fn hand_cursor(&self, _x: i32, _y: i32) -> bool {
        false
    }
    /// I-beam cursor (over a text box).
    fn text_cursor(&self, _x: i32, _y: i32) -> bool {
        false
    }
    /// A control in the title bar at (x, y) (y is negative there: coordinates are below the
    /// title bar, as for the other handlers). It gets the pointer; the rest of the title bar
    /// stays a caption (drag to move, double-click to maximise).
    fn titlebar_client(&self, _x: i32, _y: i32) -> bool {
        false
    }
    /// Keyboard input. Return what to repaint and, for copy / cut, the clipboard text.
    fn key(&mut self, _k: &Key, _cx: &EventCx) -> KeyReply {
        KeyReply::default()
    }
    /// The window lost keyboard focus.
    fn focus_lost(&mut self) -> bool {
        false
    }
    /// Called on the UI thread after [`wake`]; pull data shared with other threads here.
    fn poll(&mut self) -> bool {
        false
    }
    fn closed(&mut self) {}
    /// A window opened with [`open_alert`]: the client size it wants, in physical pixels.
    /// The window follows it when it changes.
    fn size(&self, _dpi: u32, _measure: &dyn Measure) -> Option<(i32, i32)> {
        None
    }
    /// A window opened with [`open_alert`]: pressing at (x, y) moves the window.
    fn drag_region(&self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------------
// System theme and backdrop
// ---------------------------------------------------------------------------------------------

fn reg_dword(key: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut v: u32 = 0;
    let mut size = 4u32;
    // SAFETY: correctly sized DWORD buffer.
    let st = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut size),
        )
    };
    (st == ERROR_SUCCESS).then_some(v)
}

pub fn system_is_dark() -> bool {
    reg_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    ) == Some(0)
}

pub fn system_accent() -> Accent {
    let mut buf = [0u8; 32];
    let mut size = buf.len() as u32;
    // SAFETY: buffer and size match.
    let st = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if st == ERROR_SUCCESS {
        if let Some(a) = Accent::from_palette(&buf[..size as usize]) {
            return a;
        }
    }
    reg_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor"))
        .map(Accent::from_dwm)
        .unwrap_or_default()
}

pub fn system_theme() -> Theme {
    Theme::new(system_is_dark(), system_accent())
}

fn transparency_enabled() -> bool {
    reg_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("EnableTransparency"),
    ) != Some(0)
}

/// Real OS build (RtlGetVersion ignores manifest shims).
fn build_number() -> u32 {
    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    type RtlGetVersion = unsafe extern "system" fn(*mut OsVersionInfoW) -> i32;
    // SAFETY: ntdll is always loaded; the signature matches RtlGetVersion.
    unsafe {
        let Ok(ntdll) = GetModuleHandleW(w!("ntdll.dll")) else {
            return 0;
        };
        let Some(p) = GetProcAddress(ntdll, windows::core::s!("RtlGetVersion")) else {
            return 0;
        };
        let f: RtlGetVersion = std::mem::transmute(p);
        let mut info = OsVersionInfoW {
            size: std::mem::size_of::<OsVersionInfoW>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd: [0; 128],
        };
        if f(&mut info) == 0 {
            info.build
        } else {
            0
        }
    }
}

/// Applies Mica (doc §4). Returns whether a backdrop is active.
unsafe fn apply_backdrop(hwnd: HWND, dark: bool) -> bool {
    let d: i32 = dark as i32;
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const i32 as _, 4);
    if !transparency_enabled() {
        return false;
    }
    let build = build_number();
    let mica: i32 = 2; // DWMSBT_MAINWINDOW
    if build >= 22621 && DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &mica as *const i32 as _, 4).is_ok() {
        return true;
    }
    let on: i32 = 1;
    build >= 22000 && DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(1029), &on as *const i32 as _, 4).is_ok()
}

/// Call once at start-up, before creating windows.
/// The program's icon (resource 1, embedded by `build_res.rs`) at the system's large or
/// small icon size; Windows' default icon when the resource is missing.
pub fn app_icon(small: bool) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadIconW, LoadImageW, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
        SM_CXSMICON,
    };
    // SAFETY: plain resource loads; a shared icon from LoadImage without LR_SHARED is owned by
    // the caller, and these live for the whole process.
    unsafe {
        let size = GetSystemMetrics(if small { SM_CXSMICON } else { SM_CXICON });
        if let Ok(m) = GetModuleHandleW(None) {
            if let Ok(h) = LoadImageW(
                Some(m.into()),
                windows::core::PCWSTR(1 as _),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) {
                return HICON(h.0);
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

/// A GUI-subsystem program started from a terminal sends `eprintln!` output there. Without a
/// parent console (started from Explorer) this does nothing.
pub fn attach_parent_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: plain call; failure just means there is no console to attach to.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn init_dpi_awareness() {
    // SAFETY: process-wide setting; failure (already set by a manifest) is harmless.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

// ---------------------------------------------------------------------------------------------
// Fonts and text
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Fonts {
    dpi: u32,
    map: HashMap<Font, HFONT>,
}

impl Fonts {
    unsafe fn get(&mut self, font: Font, dpi: u32) -> HFONT {
        if self.dpi != dpi {
            self.clear();
            self.dpi = dpi;
        }
        *self.map.entry(font).or_insert_with(|| {
            let (pt, weight, face) = font.spec();
            CreateFontW(
                font_height(pt, dpi),
                0,
                0,
                0,
                FONT_WEIGHT(weight).0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                &HSTRING::from(face),
            )
        })
    }

    unsafe fn clear(&mut self) {
        for (_, f) in self.map.drain() {
            let _ = DeleteObject(f.into());
        }
    }
}

struct GdiMeasure {
    dc: HDC,
    fonts: RefCell<Fonts>,
    dpi: u32,
}

impl Measure for GdiMeasure {
    fn text_width(&self, text: &str, font: Font) -> i32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return 0;
        }
        // SAFETY: memory DC owned by the window state; fonts are cached.
        unsafe {
            let f = self.fonts.borrow_mut().get(font, self.dpi);
            let old = SelectObject(self.dc, f.into());
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &wide, &mut sz);
            SelectObject(self.dc, old);
            sz.cx
        }
    }
}

unsafe fn draw_text(hdc: HDC, htheme: HTHEME, fonts: &mut Fonts, dpi: u32, t: &TextOp) {
    // A zero-length string crashed the process inside DrawThemeTextEx/DrawTextW (2026-11-21,
    // settings page stepper buttons); `Frame` drops empty text, this guards any other path.
    if t.text.is_empty() {
        return;
    }
    let f = fonts.get(t.font, dpi);
    let old = SelectObject(hdc, f.into());
    let mut flags: DRAW_TEXT_FORMAT = DT_NOPREFIX
        | match t.align {
            Align::Left => DT_LEFT,
            Align::Center => DT_CENTER,
            Align::Right => DT_RIGHT,
        };
    flags = if t.single_line {
        flags | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS
    } else {
        flags | DT_WORDBREAK
    };
    let mut rc = RECT {
        left: t.rect.x,
        top: t.rect.y,
        right: t.rect.right(),
        bottom: t.rect.bottom(),
    };
    let wide: Vec<u16> = t.text.encode_utf16().collect();
    let color = COLORREF(crate::color::to_colorref(t.color));
    let mut drawn = false;
    if !htheme.is_invalid() {
        let opts = DTTOPTS {
            dwSize: std::mem::size_of::<DTTOPTS>() as u32,
            dwFlags: DTT_COMPOSITED | DTT_TEXTCOLOR,
            crText: color,
            ..Default::default()
        };
        drawn = DrawThemeTextEx(htheme, hdc, 0, 0, &wide, flags, &mut rc, Some(&opts)).is_ok();
    }
    if !drawn {
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut buf = wide.clone();
        DrawTextW(hdc, &mut buf, &mut rc, flags);
    }
    SelectObject(hdc, old);
}

// ---------------------------------------------------------------------------------------------
// Window state
// ---------------------------------------------------------------------------------------------

struct State {
    app: Box<dyn App>,
    theme: Theme,
    backdrop: bool,
    fonts: Fonts,
    measure: GdiMeasure,
    htheme: HTHEME,
    tracking: bool,
    timer: bool,
    /// Repaints at every display refresh while animating (see [`Pacer`]).
    pacer: Option<Pacer>,
    /// High surrogate waiting for its pair (WM_CHAR delivers UTF-16 units).
    surrogate: Option<u16>,
    /// The back buffer, kept between paints and made again only when the size changes.
    surface: Option<Surface>,
    /// Windows' animation effects are on.
    animations: bool,
    /// An alert window being moved with the pointer.
    drag: Option<Drag>,
}

/// A window move in progress: where the pointer and the window were when it began (screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drag {
    cursor: (i32, i32),
    window: (i32, i32),
}

impl Drag {
    /// The window's position with the pointer at `cursor`, kept inside `area` (the work area
    /// of the monitor under the pointer); `size` is the window's.
    fn position(&self, cursor: (i32, i32), size: (i32, i32), area: Rect) -> (i32, i32) {
        let x = self.window.0 + cursor.0 - self.cursor.0;
        let y = self.window.1 + cursor.1 - self.cursor.1;
        kept_inside((x, y), size, area)
    }
}

/// `pos` (the top-left corner of a window of `size`) moved as little as needed to have the
/// window inside `area`; a window larger than `area` keeps its top-left corner in it.
fn kept_inside(pos: (i32, i32), size: (i32, i32), area: Rect) -> (i32, i32) {
    (
        pos.0.min(area.right() - size.0).max(area.x),
        pos.1.min(area.bottom() - size.1).max(area.y),
    )
}

// ---------------------------------------------------------------------------------------------
// Alert windows: no caption, always on top, never activated ([`open_alert`]). They share the
// window class, the state map and the painting with the main window; what differs is here.
// ---------------------------------------------------------------------------------------------

const MA_NOACTIVATE: isize = 3;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const WM_CAPTURECHANGED: u32 = 0x0215;
/// DWMWA_WINDOW_CORNER_PREFERENCE and DWMWCP_ROUND (Windows 11).
const DWMWA_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
const DWMWCP_ROUND: i32 = 2;

/// Style and extended style of an alert window: a bare popup (no caption, system menu or
/// close box), on top of everything, never activated, not on the taskbar or in Alt+Tab.
fn alert_styles() -> (
    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE,
    windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE,
) {
    use windows::Win32::UI::WindowsAndMessaging::{WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP};
    (WS_POPUP, WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW)
}

/// Whether `hwnd` is an alert window: the main window always has a caption style.
fn is_bare(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_CAPTION};
    // SAFETY: plain query; an unknown handle answers 0 (no caption), and such a window has
    // no state, so nothing is done for it.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    style & WS_CAPTION.0 != WS_CAPTION.0
}

/// Messages an alert window always answers the same way: a click never activates it,
/// closing it (Alt+F4, the system menu) does nothing, and all of it is client area.
fn bare_reply(msg: u32, wp: usize) -> Option<isize> {
    match msg {
        WM_MOUSEACTIVATE => Some(MA_NOACTIVATE),
        WM_CLOSE => Some(0),
        WM_SYSCOMMAND if wp & 0xFFF0 == SC_CLOSE => Some(0),
        WM_NCHITTEST => Some(HTCLIENT as isize),
        _ => None,
    }
}

/// Top-left corner that puts a `w` × `h` window in the middle of `area`.
fn centered(area: Rect, w: i32, h: i32) -> (i32, i32) {
    (area.x + ((area.w - w) / 2).max(0), area.y + ((area.h - h) / 2).max(0))
}

fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut on = windows::core::BOOL(1);
    // SAFETY: the out pointer is a BOOL, as this query wants.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut windows::core::BOOL as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    on.as_bool()
}

/// The work area of the monitor nearest to `pt` (screen coordinates).
unsafe fn work_area_at(pt: POINT) -> Option<Rect> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
        return None;
    }
    let r = mi.rcWork;
    Some(Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top))
}

/// Gives an alert window the size its app wants (after its content or the DPI changed).
/// Not inside `with_state`: resizing sends messages back to the window.
unsafe fn fit_bare(hwnd: HWND) {
    let dpi = GetDpiForWindow(hwnd).max(96);
    let want = with_state(hwnd, |st| {
        st.measure.dpi = dpi;
        st.app.size(dpi, &st.measure)
    })
    .flatten();
    let Some((w, h)) = want else { return };
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    if (rc.right - rc.left, rc.bottom - rc.top) == (w, h) {
        return;
    }
    // Grown at the edge of the screen: back onto the work area of its monitor. When the
    // position or the work area cannot be read, only the size changes.
    let mut wr = RECT::default();
    let at = if GetWindowRect(hwnd, &mut wr).is_ok() {
        let middle = POINT {
            x: wr.left + (wr.right - wr.left) / 2,
            y: wr.top + (wr.bottom - wr.top) / 2,
        };
        work_area_at(middle).map(|area| kept_inside((wr.left, wr.top), (w, h), area))
    } else {
        None
    };
    let _ = match at {
        Some((x, y)) => SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE),
        None => SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE),
    };
}

/// What an alert window handles differently; `None`: as the main window does.
unsafe fn bare_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    if let Some(r) = bare_reply(msg, wp.0) {
        return Some(LRESULT(r));
    }
    match msg {
        // No custom frame and no minimum size.
        WM_NCCALCSIZE | WM_GETMINMAXINFO => Some(DefWindowProcW(hwnd, msg, wp, lp)),
        WM_DPICHANGED => {
            with_state(hwnd, |st| st.fonts.clear());
            fit_bare(hwnd);
            repaint(hwnd);
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_xy(lp);
            let (w, h, _) = ui_size(hwnd);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let drags = with_state(hwnd, |st| {
                st.measure.dpi = dpi;
                let cx = EventCx {
                    dpi,
                    shift: false,
                    w,
                    h,
                    measure: &st.measure,
                    now: Instant::now(),
                };
                st.app.drag_region(x, y, &cx)
            });
            if drags != Some(true) {
                return None;
            }
            // Without both positions there is nothing to drag from.
            let (mut cur, mut wr) = (POINT::default(), RECT::default());
            if GetCursorPos(&mut cur).is_err() || GetWindowRect(hwnd, &mut wr).is_err() {
                return Some(LRESULT(0));
            }
            with_state(hwnd, |st| {
                st.drag = Some(Drag {
                    cursor: (cur.x, cur.y),
                    window: (wr.left, wr.top),
                })
            });
            SetCapture(hwnd);
            Some(LRESULT(0))
        }
        WM_MOUSEMOVE | WM_LBUTTONUP => {
            let up = msg == WM_LBUTTONUP;
            let drag = with_state(hwnd, |st| if up { st.drag.take() } else { st.drag }).flatten()?;
            // A position that cannot be read moves nothing (zeros would throw the window
            // into the corner of the screen).
            let (mut cur, mut wr) = (POINT::default(), RECT::default());
            let known = GetCursorPos(&mut cur).is_ok() && GetWindowRect(hwnd, &mut wr).is_ok();
            if let Some(area) = work_area_at(cur).filter(|_| known) {
                let (x, y) = drag.position((cur.x, cur.y), (wr.right - wr.left, wr.bottom - wr.top), area);
                // Outside `with_state`: moving sends messages back to this window.
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if up {
                // Outside `with_state` (the drag is already taken out of the state): the
                // WM_CAPTURECHANGED this sends finds no drag and no held button.
                let _ = ReleaseCapture();
            }
            Some(LRESULT(0))
        }
        WM_CAPTURECHANGED => {
            // The move ends here; the held button as in the main window (`window_message`).
            with_state(hwnd, |st| st.drag = None);
            None
        }
        _ => None,
    }
}

/// A memory DC with a 32-bit top-down DIB selected into it.
struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Surface {
    unsafe fn new(hdc: HDC, w: i32, h: i32) -> Option<Self> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dc = CreateCompatibleDC(Some(hdc));
        if dc.is_invalid() {
            return None;
        }
        match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(dc, bmp.into());
                Some(Self {
                    dc,
                    bmp,
                    old,
                    bits: bits as *mut u32,
                    w,
                    h,
                })
            }
            Ok(bmp) => {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                None
            }
            Err(_) => {
                let _ = DeleteDC(dc);
                None
            }
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

thread_local! {
    static STATES: RefCell<HashMap<isize, State>> = RefCell::new(HashMap::new());
}

fn key(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

/// Runs `f` on the window's state. Returns `None` when the window is unknown or its state is
/// already borrowed (a message re-entered the window procedure); a panic here would abort the
/// process, so re-entrant messages are simply left to the default handling.
fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATES.with(|s| {
        let mut map = s.try_borrow_mut().ok()?;
        map.get_mut(&key(hwnd)).map(f)
    })
}

const SC_MINIMIZE: usize = 0xF020;
const SC_CLOSE: usize = 0xF060;
const SC_RESTORE: usize = 0xF120;

thread_local! {
    /// The caption button under the last non-client press (0 = none).
    static CAPTION_PRESSED: Cell<isize> = const { Cell::new(0) };
}

fn is_caption_code(code: isize) -> bool {
    matches!(code, HTMINBUTTON | HTMAXBUTTON | HTCLOSE)
}

/// While maximized, `DwmDefWindowProc` stops hit-testing the caption buttons DWM still
/// draws, so the close button could not be clicked; hit-test them here instead.
unsafe fn maximized_caption_hit(hwnd: HWND, sx: i32, sy: i32) -> Option<isize> {
    if !IsZoomed(hwnd).as_bool() {
        return None;
    }
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr).ok()?;
    let mut b = RECT::default();
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_BUTTON_BOUNDS,
        &mut b as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .ok()?;
    let mut origin = POINT::default();
    let _ = ClientToScreen(hwnd, &mut origin);
    let bounds = crate::Rect::new(b.left, b.top, b.right - b.left, b.bottom - b.top);
    let hit = m::caption_button(bounds, origin.y - wr.top, sx - wr.left, sy - wr.top)?;
    Some(match hit {
        m::CaptionButton::Minimize => HTMINBUTTON,
        m::CaptionButton::Maximize => HTMAXBUTTON,
        m::CaptionButton::Close => HTCLOSE,
    })
}

unsafe fn resize_frame_h(hwnd: HWND) -> i32 {
    let dpi = GetDpiForWindow(hwnd).max(96);
    GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
}

/// Height of the custom title bar strip (at least the system caption, so DWM's caption
/// buttons fit).
unsafe fn titlebar_h(hwnd: HWND) -> i32 {
    // An alert window has no title bar: all of it belongs to the app.
    if is_bare(hwnd) {
        return 0;
    }
    let dpi = GetDpiForWindow(hwnd).max(96);
    (GetSystemMetricsForDpi(SM_CYCAPTION, dpi) + resize_frame_h(hwnd)).max(scale(m::TITLEBAR_H, dpi))
}

unsafe fn ui_size(hwnd: HWND) -> (i32, i32, i32) {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let tb = titlebar_h(hwnd);
    (rc.right - rc.left, (rc.bottom - rc.top - tb).max(1), tb)
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Frame pacing for animations. A 16 ms `SetTimer` fires on the 15.6 ms system tick, so it
/// came every 31 ms (about 32 frames a second, unevenly): animations looked jerky. Instead a
/// thread waits for each DWM composition (`DwmFlush`, the display refresh) and asks for a
/// repaint, so frames follow the display. While nothing moves the thread is parked.
struct Pacer {
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
    thread: std::thread::Thread,
    /// Kept only for tests (the thread is never joined: it ends by itself).
    #[allow(dead_code)]
    join: Option<std::thread::JoinHandle<()>>,
}

const PACER_OFF: u8 = 0;
const PACER_ON: u8 = 1;
const PACER_QUIT: u8 = 2;

impl Pacer {
    fn start(hwnd: HWND) -> Option<Pacer> {
        Pacer::spawn(hwnd.0 as isize, true)
    }

    /// The thread for window `raw`, running or parked.
    fn spawn(raw: isize, on: bool) -> Option<Pacer> {
        use std::sync::atomic::Ordering;
        let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(if on { PACER_ON } else { PACER_OFF }));
        let flag = state.clone();
        let join = std::thread::Builder::new()
            .name("nlm-frame-pacer".into())
            .spawn(move || loop {
                match flag.load(Ordering::Acquire) {
                    PACER_QUIT => break,
                    PACER_OFF => {
                        std::thread::park();
                        continue;
                    }
                    _ => {}
                }
                let t = Instant::now();
                // SAFETY: plain calls; the window handle may be stale (then they fail).
                let flushed = unsafe { DwmFlush() }.is_ok();
                if !flushed || t.elapsed() < std::time::Duration::from_millis(1) {
                    // No composition (remote session): about 60 frames a second.
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
                if flag.load(Ordering::Acquire) != PACER_ON {
                    continue;
                }
                let hwnd = HWND(raw as *mut core::ffi::c_void);
                if !unsafe { InvalidateRect(Some(hwnd), None, false) }.as_bool() {
                    break; // the window is gone
                }
            })
            .ok()?;
        Some(Pacer {
            state,
            thread: join.thread().clone(),
            join: Some(join),
        })
    }

    fn set(&self, on: bool) {
        let v = if on { PACER_ON } else { PACER_OFF };
        self.state.store(v, std::sync::atomic::Ordering::Release);
        if on {
            self.thread.unpark();
        }
    }
}

impl Drop for Pacer {
    /// The window is gone: the thread ends (also when parked).
    fn drop(&mut self) {
        self.state.store(PACER_QUIT, std::sync::atomic::Ordering::Release);
        self.thread.unpark();
    }
}

/// Frames are wanted while something moves, but never for a minimised window (nothing is
/// shown, and Windows sends it no WM_PAINT to stop the pacer).
fn pacing_wanted(animating: bool, minimised: bool) -> bool {
    animating && !minimised
}

unsafe fn update_timer(hwnd: HWND, st: &mut State) {
    let want = pacing_wanted(st.app.animating(Instant::now()), IsIconic(hwnd).as_bool());
    if want == st.timer {
        return;
    }
    st.timer = want;
    match (&st.pacer, want) {
        (Some(p), _) => p.set(want),
        (None, true) => {
            st.pacer = Pacer::start(hwnd);
            if st.pacer.is_none() {
                // No thread: the old timer (about 32 frames a second).
                SetTimer(Some(hwnd), ANIM_TIMER, 16, None);
            }
        }
        (None, false) => {
            let _ = KillTimer(Some(hwnd), ANIM_TIMER);
        }
    }
}

unsafe fn repaint(hwnd: HWND) {
    let _ = InvalidateRect(Some(hwnd), None, false);
}

/// Copies the pixels of `r` (inside a surface `w` wide) out of a DIB.
unsafe fn copy_out(bits: *const u32, w: i32, r: Rect) -> Vec<u32> {
    let mut out = Vec::with_capacity((r.w * r.h) as usize);
    for y in r.y..r.bottom() {
        let row = bits.add((y * w + r.x) as usize);
        out.extend_from_slice(std::slice::from_raw_parts(row, r.w as usize));
    }
    out
}

/// Mixes what was drawn into `r` with the saved pixels from before: `alpha` 1 keeps the new
/// pixels, 0 the old ones. The surface is premultiplied, so a per-channel mix is exact.
unsafe fn blend_back(bits: *mut u32, w: i32, r: Rect, saved: &[u32], alpha: f32) {
    let a = (alpha.clamp(0.0, 1.0) * 256.0) as u32;
    for y in r.y..r.bottom() {
        let row = bits.add((y * w) as usize);
        let src = &saved[((y - r.y) * r.w) as usize..][..r.w as usize];
        for x in r.x..r.right() {
            let new = *row.add(x as usize);
            let old = src[(x - r.x) as usize];
            if new == old {
                continue;
            }
            let mut out = 0u32;
            for shift in [0u32, 8, 16, 24] {
                let (n, o) = ((new >> shift) & 0xFF, (old >> shift) & 0xFF);
                let v = (o * (256 - a) + n * a) >> 8;
                out |= v.min(255) << shift;
            }
            *row.add(x as usize) = out;
        }
    }
}

/// Puts back the saved pixels of `r` everywhere except inside `keep`.
unsafe fn restore_outside(bits: *mut u32, w: i32, r: Rect, keep: Rect, saved: &[u32]) {
    for y in r.y..r.bottom() {
        let row = bits.add((y * w) as usize);
        let src = &saved[((y - r.y) * r.w) as usize..][..r.w as usize];
        for x in r.x..r.right() {
            if !keep.contains(x, y) {
                *row.add(x as usize) = src[(x - r.x) as usize];
            }
        }
    }
}

unsafe fn paint(hwnd: HWND, st: &mut State) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let (w, h, tb) = ui_size(hwnd);
    let full_h = h + tb;
    let dpi = GetDpiForWindow(hwnd).max(96);
    st.measure.dpi = dpi;

    if st.surface.as_ref().is_none_or(|s| s.w != w || s.h != full_h) {
        st.surface = None;
        st.surface = Surface::new(hdc, w.max(1), full_h.max(1));
    }
    if let Some((mem, bits)) = st
        .surface
        .as_ref()
        .filter(|s| s.w == w && s.h == full_h)
        .map(|s| (s.dc, s.bits))
    {
        let px = std::slice::from_raw_parts_mut(bits, (w * full_h) as usize);
        let mut canvas = Canvas::new(w, full_h, px);
        let t = st.theme;

        // Base: transparent over Mica, otherwise the opaque rail color.
        if st.backdrop {
            canvas.clear(0, 0.0);
        } else {
            canvas.clear(t.sidebar_bg, 1.0);
        }

        let cx = PaintCx {
            w,
            h,
            dpi,
            theme: &t,
            backdrop: st.backdrop,
            measure: &st.measure,
            now: Instant::now(),
            animations: st.animations,
        };
        let mut frame = st.app.paint(&cx);
        frame.translate(0, tb);
        let title = TextOp {
            rect: Rect::new(scale(m::TITLE_X, dpi), 0, w / 2, tb),
            text: st.app.title(),
            font: Font::WindowTitle,
            color: t.text_primary,
            align: Align::Left,
            single_line: true,
            alpha: 1.0,
        };
        if tb > 0 {
            frame.ops.insert(0, Op::Text(title));
        }

        let mut clip: Option<Rect> = None;
        let mut gdi_pending = false;
        for op in &frame.ops {
            match op {
                Op::Text(text) => {
                    // DrawThemeTextEx with DTT_COMPOSITED ignores the DC's clip region
                    // (2026-11-22: scrolled lists drew over cards and the title bar), so
                    // clipping is done on the pixels: back up the text's area, draw, put
                    // back what lies outside the clip.
                    let surface = Rect::new(0, 0, w, full_h);
                    let area = text.rect.inflate(2).intersect(&surface);
                    let visible = match (clip, area) {
                        (_, None) => None,
                        (None, Some(a)) => Some((a, None)),
                        (Some(c), Some(a)) => a.intersect(&c).map(|v| (a, (v != a).then_some(v))),
                    };
                    let Some((area, partial)) = visible else { continue };
                    // A faded text (Tor ui-design §5.2) also needs the pixels from before.
                    let fading = text.alpha < 1.0;
                    let backup = (partial.is_some() || fading).then(|| {
                        let _ = GdiFlush();
                        copy_out(bits as *const u32, w, area)
                    });
                    draw_text(mem, st.htheme, &mut st.fonts, dpi, text);
                    gdi_pending = true;
                    if let Some(saved) = &backup {
                        let _ = GdiFlush();
                        gdi_pending = false;
                        if fading {
                            blend_back(bits, w, area, saved, text.alpha);
                        }
                        if let Some(keep) = partial {
                            restore_outside(bits, w, area, keep, saved);
                        }
                    }
                }
                other => {
                    if gdi_pending {
                        let _ = GdiFlush();
                        gdi_pending = false;
                    }
                    if let Op::Clip(c) = other {
                        clip = *c;
                    }
                    draw_shape(&mut canvas, other);
                }
            }
        }
        let _ = GdiFlush();
        if !st.backdrop {
            canvas.flatten_onto(t.sidebar_bg);
        }
        let _ = BitBlt(hdc, 0, 0, w, full_h, Some(mem), 0, 0, SRCCOPY);
    }
    let _ = EndPaint(hwnd, &ps);
    update_timer(hwnd, st);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if is_bare(hwnd) {
        if let Some(r) = bare_message(hwnd, msg, wp, lp) {
            return r;
        }
        let r = window_message(hwnd, msg, wp, lp);
        // New data or a click may change what the window shows, and with it its height. So
        // may the passing of time, which the app only sees when it paints.
        if matches!(msg, WM_APP_WAKE | WM_LBUTTONUP | WM_PAINT) {
            fit_bare(hwnd);
        }
        return r;
    }
    // DWM draws and hit-tests the caption buttons over the extended frame.
    let mut dwm = LRESULT(0);
    if DwmDefWindowProc(hwnd, msg, wp, lp, &mut dwm).as_bool() {
        return dwm;
    }
    window_message(hwnd, msg, wp, lp)
}

unsafe fn window_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wp.0 != 0 => {
            // Keep the side / bottom resize borders but let the client area start at the top.
            let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
            let top = params.rgrc[0].top;
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            params.rgrc[0].top = top;
            if IsZoomed(hwnd).as_bool() {
                params.rgrc[0].top += resize_frame_h(hwnd);
            }
            r
        }
        WM_NCHITTEST => {
            let hit = DefWindowProcW(hwnd, msg, wp, lp);
            if hit.0 != HTCLIENT as isize {
                return hit;
            }
            let (sx, sy) = lparam_xy(lp);
            if let Some(code) = maximized_caption_hit(hwnd, sx, sy) {
                return LRESULT(code);
            }
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut pt);
            if !IsZoomed(hwnd).as_bool() && pt.y < resize_frame_h(hwnd) {
                return LRESULT(HTTOP as isize);
            }
            let tb = titlebar_h(hwnd);
            if pt.y < tb {
                // A title-bar control (the page search box, Tor ui-design §7.1) is client area.
                if with_state(hwnd, |st| st.app.titlebar_client(pt.x, pt.y - tb)) == Some(true) {
                    return hit;
                }
                return LRESULT(HTCAPTION as isize);
            }
            hit
        }
        // Our own caption-button hits (maximized only): act on release over the same button,
        // and keep DefWindowProc from tracking them with the classic non-client buttons.
        WM_NCLBUTTONDOWN if is_caption_code(wp.0 as isize) => {
            CAPTION_PRESSED.with(|p| p.set(wp.0 as isize));
            LRESULT(0)
        }
        WM_NCLBUTTONUP if is_caption_code(wp.0 as isize) => {
            let pressed = CAPTION_PRESSED.with(|p| p.replace(0));
            if pressed == wp.0 as isize {
                let cmd = match pressed {
                    HTMINBUTTON => SC_MINIMIZE,
                    HTMAXBUTTON => SC_RESTORE,
                    _ => SC_CLOSE,
                };
                let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(cmd), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if with_state(hwnd, |st| paint(hwnd, st)).is_none() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if wp.0 as u32 == SIZE_MINIMIZED {
                // Minimised: no frames, and the window-sized pixel buffer is let go (it is
                // made again at the next paint after restoring).
                let _ = with_state(hwnd, |st| {
                    update_timer(hwnd, st);
                    st.surface = None;
                });
            } else {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            repaint(hwnd);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let dpi = GetDpiForWindow(hwnd).max(96);
            let mmi = &mut *(lp.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize = POINT {
                x: scale(m::WINDOW_MIN_W, dpi),
                y: scale(m::WINDOW_MIN_H, dpi),
            };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            with_state(hwnd, |st| st.fonts.clear());
            repaint(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            // DWM calls may send messages back to this window: keep them outside `with_state`.
            let theme = system_theme();
            let backdrop = if is_bare(hwnd) {
                // An alert window is opaque: only its frame follows light and dark.
                let d: i32 = theme.dark as i32;
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const i32 as _, 4);
                false
            } else {
                apply_backdrop(hwnd, theme.dark)
            };
            let animations = animations_enabled();
            with_state(hwnd, |st| {
                st.theme = theme;
                st.backdrop = backdrop;
                st.animations = animations;
            });
            repaint(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lp);
            let (w, h, tb) = ui_size(hwnd);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let dirty = with_state(hwnd, |st| {
                if msg == WM_MOUSEMOVE && !st.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    st.tracking = TrackMouseEvent(&mut tme).is_ok();
                }
                st.measure.dpi = dpi;
                let cx = EventCx {
                    dpi,
                    shift: shift_down(),
                    w,
                    h,
                    measure: &st.measure,
                    now: Instant::now(),
                };
                let y = y - tb;
                let d = match msg {
                    WM_MOUSEMOVE => st.app.mouse_move(x, y, &cx),
                    WM_LBUTTONDOWN => {
                        // Drags (scrollbars, text selection) keep the pointer outside the window.
                        // Keep this call inside the `with_state` borrow, like the release
                        // below: taking the capture from another window of this thread
                        // sends that window WM_CAPTURECHANGED at once.
                        SetCapture(hwnd);
                        st.app.mouse_down(x, y, &cx)
                    }
                    _ => {
                        // Do NOT move this call out of the `with_state` borrow or after
                        // `mouse_up`. `ReleaseCapture` sends WM_CAPTURECHANGED to this
                        // window before it returns. That message is answered with
                        // `App::capture_lost`, which lets go of the held button (below).
                        // Here the state is still borrowed, so that handler's `with_state`
                        // fails and does nothing, and `mouse_up` below still finds the
                        // press it belongs to. Outside the borrow the press would be
                        // dropped first and no button of any window would ever act.
                        let _ = ReleaseCapture();
                        st.app.mouse_up(x, y, &cx)
                    }
                };
                update_timer(hwnd, st);
                d
            })
            .unwrap_or(false);
            if dirty {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Our own `SetCapture` and `ReleaseCapture` for a button are called inside
            // `with_state` (above): this borrow then fails and the press is kept for
            // `mouse_up`. Any other loss of the capture ends the press and the drags.
            if with_state(hwnd, |st| st.app.capture_lost()) == Some(true) {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = lparam_xy(lp);
            let (w, h, tb) = ui_size(hwnd);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let dirty = with_state(hwnd, |st| {
                st.measure.dpi = dpi;
                let cx = EventCx {
                    dpi,
                    shift: shift_down(),
                    w,
                    h,
                    measure: &st.measure,
                    now: Instant::now(),
                };
                let d = st.app.right_click(x, y - tb, &cx);
                update_timer(hwnd, st);
                d
            })
            .unwrap_or(false);
            if dirty {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if with_state(hwnd, |st| {
                st.tracking = false;
                st.app.mouse_leave()
            }) == Some(true)
            {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let (sx, sy) = lparam_xy(lp);
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut pt);
            let (w, h, tb) = ui_size(hwnd);
            let dpi = GetDpiForWindow(hwnd).max(96);
            if with_state(hwnd, |st| {
                let cx = EventCx {
                    dpi,
                    shift: shift_down(),
                    w,
                    h,
                    measure: &st.measure,
                    now: Instant::now(),
                };
                let d = st.app.wheel(delta, pt.x, pt.y - tb, &cx);
                update_timer(hwnd, st);
                d
            }) == Some(true)
            {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
            let _ = ScreenToClient(hwnd, &mut pt);
            let tb = titlebar_h(hwnd);
            let hand = pt.y >= tb && with_state(hwnd, |st| st.app.hand_cursor(pt.x, pt.y - tb)) == Some(true);
            if hand {
                if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(c));
                    return LRESULT(1);
                }
            }
            let beam = with_state(hwnd, |st| {
                (pt.y >= tb || st.app.titlebar_client(pt.x, pt.y - tb)) && st.app.text_cursor(pt.x, pt.y - tb)
            }) == Some(true);
            if beam {
                if let Ok(c) = LoadCursorW(None, IDC_IBEAM) {
                    SetCursor(Some(c));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_KEYDOWN | WM_CHAR => {
            let k = if msg == WM_KEYDOWN {
                let shift = shift_down();
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_BACK => Some(Key::Back),
                    VK_DELETE => Some(Key::Delete),
                    VK_LEFT => Some(Key::Left { shift }),
                    VK_RIGHT => Some(Key::Right { shift }),
                    VK_HOME => Some(Key::Home { shift }),
                    VK_END => Some(Key::End { shift }),
                    VK_RETURN => Some(Key::Enter),
                    VK_ESCAPE => Some(Key::Escape),
                    VK_TAB => Some(Key::Tab { shift }),
                    VK_UP => Some(Key::Up),
                    VK_DOWN => Some(Key::Down),
                    _ => None,
                }
            } else {
                let unit = wp.0 as u16;
                match unit {
                    0x01 => Some(Key::SelectAll),
                    0x03 => Some(Key::Copy),
                    0x18 => Some(Key::Cut),
                    0x16 => clipboard_text(hwnd).map(Key::Paste),
                    0xD800..=0xDBFF => {
                        with_state(hwnd, |st| st.surrogate = Some(unit));
                        None
                    }
                    0xDC00..=0xDFFF => with_state(hwnd, |st| st.surrogate.take())
                        .flatten()
                        .and_then(|hi| char::decode_utf16([hi, unit]).next()?.ok())
                        .map(Key::Char),
                    u if u >= 0x20 && u != 0x7F => char::from_u32(u as u32).map(Key::Char),
                    _ => None,
                }
            };
            let Some(k) = k else {
                return DefWindowProcW(hwnd, msg, wp, lp);
            };
            let (w, h, _) = ui_size(hwnd);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let reply = with_state(hwnd, |st| {
                let cx = EventCx {
                    dpi,
                    shift: shift_down(),
                    w,
                    h,
                    measure: &st.measure,
                    now: Instant::now(),
                };
                let r = st.app.key(&k, &cx);
                update_timer(hwnd, st);
                r
            })
            .unwrap_or_default();
            if let Some(text) = &reply.clipboard {
                set_clipboard_text(hwnd, text);
            }
            if reply.repaint {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if with_state(hwnd, |st| st.app.focus_lost()) == Some(true) {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_WAKE => {
            if with_state(hwnd, |st| {
                let d = st.app.poll();
                update_timer(hwnd, st);
                d
            }) == Some(true)
            {
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let state = STATES.with(|s| s.try_borrow_mut().ok().and_then(|mut m| m.remove(&key(hwnd))));
            if let Some(mut st) = state {
                st.app.closed();
                st.surface = None;
                st.fonts.clear();
                st.measure.fonts.borrow_mut().clear();
                let _ = DeleteDC(st.measure.dc);
                if !st.htheme.is_invalid() {
                    let _ = CloseThemeData(st.htheme);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn shift_down() -> bool {
    // SAFETY: plain state query.
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

const CF_UNICODETEXT: u32 = 13;

/// Unicode text on the clipboard, if any.
fn clipboard_text(hwnd: HWND) -> Option<String> {
    // SAFETY: the clipboard is opened and closed here; the global block is only read while
    // locked, up to its terminating NUL within its allocated size.
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let out = (|| {
            let h = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hg = HGLOBAL(h.0);
            let p = GlobalLock(hg) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(hg) / 2;
            let mut n = 0;
            while n < max && *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(hg);
            Some(s)
        })();
        let _ = CloseClipboard();
        out
    }
}

fn set_clipboard_text(hwnd: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the block is sized for `wide`, filled while locked, and handed to the clipboard,
    // which then owns it; on failure it is freed here.
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let p = GlobalLock(hg) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(hg);
                if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hg.0))).is_err() {
                    let _ = GlobalFree(Some(hg));
                }
            } else {
                let _ = GlobalFree(Some(hg));
            }
        }
        let _ = CloseClipboard();
    }
}

/// Registers the window class (once) and returns its name.
unsafe fn register_class(hinst: windows::Win32::Foundation::HINSTANCE) -> PCWSTR {
    let class = w!("NasLanManagerFluentWindow");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        hIcon: app_icon(false),
        hIconSm: app_icon(true),
        lpszClassName: class,
        ..Default::default()
    };
    // Fails harmlessly when the class already exists.
    RegisterClassExW(&wc);
    class
}

/// Keeps the state of the new window `hwnd`.
unsafe fn add_state(hwnd: HWND, app: Box<dyn App>, theme: Theme, backdrop: bool, dpi: u32) {
    let screen = GetDC(None);
    let mdc = CreateCompatibleDC(Some(screen));
    ReleaseDC(None, screen);
    let state = State {
        app,
        theme,
        backdrop,
        fonts: Fonts::default(),
        measure: GdiMeasure {
            dc: mdc,
            fonts: RefCell::new(Fonts::default()),
            dpi,
        },
        htheme: OpenThemeData(Some(hwnd), w!("WINDOW")),
        tracking: false,
        timer: false,
        pacer: None,
        surrogate: None,
        surface: None,
        animations: animations_enabled(),
        drag: None,
    };
    STATES.with(|s| {
        if let Ok(mut m) = s.try_borrow_mut() {
            m.insert(key(hwnd), state);
        }
    });
}

/// Opens an alert window for `app`: no title bar or close box, always on top, in the middle
/// of the primary monitor's work area, sized by [`App::size`]. Showing it and clicking in it
/// never take the keyboard focus from the window in use; it is not on the taskbar; Alt+F4
/// does not close it: only [`close`] does. It can live next to the main window: every window
/// has its own state, and its frame pacer ends with it. Returns its handle as an integer.
pub fn open_alert(app: Box<dyn App>) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, HWND_TOPMOST, SPI_GETWORKAREA, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    // SAFETY: standard window creation on the UI thread.
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = register_class(hinst.into());
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let (style, ex) = alert_styles();
        let title = HSTRING::from(app.title());
        // Created on the primary monitor, so its DPI is that monitor's.
        let hwnd = CreateWindowExW(
            ex,
            class,
            &title,
            style,
            work.left,
            work.top,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let dpi = GetDpiForWindow(hwnd).max(96);
        let theme = system_theme();
        let dark: i32 = theme.dark as i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const i32 as _, 4);
        // Rounded like every Windows 11 window (DWM also draws the border and the shadow).
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CORNER_PREFERENCE, &DWMWCP_ROUND as *const i32 as _, 4);
        add_state(hwnd, app, theme, false, dpi);
        // Without its state (the map was in use: opened from inside another window's
        // handler) the window would stay empty: give up, the caller tries again.
        let Some(size) = with_state(hwnd, |st| st.app.size(dpi, &st.measure)) else {
            let _ = DestroyWindow(hwnd);
            return None;
        };
        let (w, h) = size.unwrap_or((scale(420, dpi), scale(280, dpi)));
        let area = Rect::new(work.left, work.top, work.right - work.left, work.bottom - work.top);
        let (x, y) = centered(area, w, h);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Some(key(hwnd))
    }
}

/// Destroys a window (UI thread; not from inside one of its [`App`] handlers).
pub fn close(hwnd: isize) {
    // SAFETY: plain call; a handle that is gone just fails.
    unsafe {
        let _ = DestroyWindow(HWND(hwnd as *mut core::ffi::c_void));
    }
}

/// Opens a window for `app`. Returns its handle as an integer (usable from other threads with
/// [`wake`] / [`focus`]).
pub fn open(app: Box<dyn App>) -> Option<isize> {
    // SAFETY: standard window creation on the UI thread.
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = register_class(hinst.into());
        let title = HSTRING::from(app.title());
        let hwnd = CreateWindowExW(
            Default::default(),
            class,
            &title,
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let dpi = GetDpiForWindow(hwnd).max(96);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            scale(m::WINDOW_W, dpi),
            scale(m::WINDOW_H, dpi),
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let theme = system_theme();
        let backdrop = apply_backdrop(hwnd, theme.dark);
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        add_state(hwnd, app, theme, backdrop, dpi);
        // Re-run WM_NCCALCSIZE so the client area covers the caption.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        Some(key(hwnd))
    }
}

/// Asks the window to call [`App::poll`] (safe from any thread).
pub fn wake(hwnd: isize) {
    // SAFETY: posting a message; a destroyed window just makes the call fail.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_APP_WAKE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Whether the window still exists (UI thread).
pub fn is_open(hwnd: isize) -> bool {
    STATES.with(|s| s.try_borrow().map(|m| m.contains_key(&hwnd)).unwrap_or(true))
}

/// Restores and activates the window (UI thread).
pub fn focus(hwnd: isize) {
    let h = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain window management calls.
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

/// Sets the window's caption (taskbar, Alt+Tab); the drawn title comes from [`App::title`].
pub fn set_title(hwnd: isize, title: &str) {
    let t = HSTRING::from(title);
    // SAFETY: plain call on our own window; a destroyed one just fails.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(HWND(hwnd as *mut core::ffi::c_void), &t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pacer's thread ends when the window's state is dropped, also while parked (it
    /// used to park forever after a window closed).
    #[test]
    fn pacer_thread_ends_when_dropped() {
        let mut p = Pacer::spawn(0, false).expect("a thread");
        let join = p.join.take().expect("its handle");
        drop(p);
        let started = Instant::now();
        while !join.is_finished() {
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "still running");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The reminder window: no caption or close box, always on top, never activated, not on
    /// the taskbar.
    #[test]
    fn alert_window_styles() {
        use windows::Win32::UI::WindowsAndMessaging::{
            WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU,
        };
        let (style, ex) = alert_styles();
        assert!(style.contains(WS_POPUP));
        assert_eq!(style.0 & (WS_CAPTION.0 | WS_SYSMENU.0), 0);
        for flag in [WS_EX_TOPMOST, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW] {
            assert!(ex.contains(flag));
        }
        assert!(!ex.contains(WS_EX_APPWINDOW));
    }

    /// Clicking never activates it; closing (Alt+F4, the system menu) does nothing; the whole
    /// window is client area (the app decides what drags it).
    #[test]
    fn alert_ignores_close_and_activation() {
        const WM_MOUSEACTIVATE: u32 = 0x0021;
        assert_eq!(bare_reply(WM_MOUSEACTIVATE, 0), Some(MA_NOACTIVATE));
        assert_eq!(bare_reply(WM_CLOSE, 0), Some(0));
        assert_eq!(bare_reply(WM_SYSCOMMAND, SC_CLOSE), Some(0));
        // The low four bits of the command are used by the system.
        assert_eq!(bare_reply(WM_SYSCOMMAND, SC_CLOSE | 2), Some(0));
        assert_eq!(bare_reply(WM_NCHITTEST, 0), Some(HTCLIENT as isize));
        assert_eq!(bare_reply(WM_SYSCOMMAND, SC_MINIMIZE), None);
        assert_eq!(bare_reply(WM_PAINT, 0), None);
        assert_eq!(bare_reply(WM_LBUTTONDOWN, 0), None);
    }

    #[test]
    fn alert_opens_in_the_middle_of_the_work_area() {
        assert_eq!(centered(Rect::new(0, 0, 1920, 1032), 420, 272), (750, 380));
        // A taskbar on the left or top moves the work area.
        assert_eq!(centered(Rect::new(60, 40, 1000, 800), 400, 200), (360, 340));
        // Larger than the work area: its top-left corner stays reachable.
        assert_eq!(centered(Rect::new(0, 0, 300, 200), 420, 272), (0, 0));
    }

    /// A dragged window follows the pointer and stays inside the work area.
    #[test]
    fn dragged_window_stays_on_the_work_area() {
        let area = Rect::new(0, 0, 1920, 1032);
        let drag = Drag {
            cursor: (800, 500),
            window: (750, 380),
        };
        assert_eq!(drag.position((830, 480), (420, 272), area), (780, 360));
        assert_eq!(drag.position((-500, -500), (420, 272), area), (0, 0));
        assert_eq!(drag.position((5000, 5000), (420, 272), area), (1500, 760));
        // Another monitor, left of the primary one.
        let left = Rect::new(-1920, 0, 1920, 1080);
        assert_eq!(drag.position((-1000, 500), (420, 272), left), (-1050, 380));
    }

    /// S8: an app is told that the pointer was taken away; by default nothing happens.
    #[test]
    fn capture_loss_is_optional_for_apps() {
        struct Plain;
        impl App for Plain {
            fn title(&self) -> String {
                String::new()
            }
            fn paint(&mut self, _p: &PaintCx) -> Frame {
                Frame::default()
            }
        }
        assert!(!Plain.capture_lost());
    }

    /// Notes the mouse events it gets.
    struct Recorder(std::rc::Rc<RefCell<Vec<&'static str>>>);

    impl Recorder {
        fn note(&self, what: &'static str) -> bool {
            self.0.borrow_mut().push(what);
            true
        }
    }

    impl App for Recorder {
        fn title(&self) -> String {
            String::new()
        }
        fn paint(&mut self, _p: &PaintCx) -> Frame {
            Frame::default()
        }
        fn mouse_down(&mut self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
            self.note("down")
        }
        fn mouse_up(&mut self, _x: i32, _y: i32, _cx: &EventCx) -> bool {
            self.note("up")
        }
        fn capture_lost(&mut self) -> bool {
            self.note("lost")
        }
    }

    /// A window of the real class that is never shown, destroyed at the end of the test.
    struct Hidden {
        hwnd: HWND,
        log: std::rc::Rc<RefCell<Vec<&'static str>>>,
    }

    impl Hidden {
        fn new(alert: bool) -> Self {
            let (style, ex) = if alert {
                alert_styles()
            } else {
                (WS_OVERLAPPEDWINDOW, Default::default())
            };
            let log = std::rc::Rc::new(RefCell::new(Vec::new()));
            // SAFETY: standard window creation; the window lives and dies on this thread.
            let hwnd = unsafe {
                let hinst = GetModuleHandleW(None).unwrap();
                let class = register_class(hinst.into());
                let title = w!("");
                let hwnd = CreateWindowExW(
                    ex,
                    class,
                    title,
                    style,
                    0,
                    0,
                    400,
                    300,
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                )
                .expect("a window");
                add_state(hwnd, Box::new(Recorder(log.clone())), system_theme(), false, 96);
                hwnd
            };
            Self { hwnd, log }
        }

        /// Sends a message with the pointer at (100, 200).
        fn send(&self, msg: u32) {
            use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
            // SAFETY: a message to our own window; it is handled before this returns.
            unsafe { SendMessageW(self.hwnd, msg, Some(WPARAM(0)), Some(LPARAM(200 << 16 | 100))) };
        }

        fn has_capture(&self) -> bool {
            // SAFETY: plain query for this thread.
            unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() == self.hwnd }
        }

        fn events(&self) -> Vec<&'static str> {
            std::mem::take(&mut *self.log.borrow_mut())
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            close(key(self.hwnd));
        }
    }

    const WM_CANCELMODE: u32 = 0x001F;

    /// An ordinary press and release: the app hears of the release while it still holds the
    /// press. `ReleaseCapture` announces the loss from inside `with_state`, where it is
    /// ignored; reported to the app first, it would drop the press of every button.
    #[test]
    fn a_release_is_not_a_lost_capture() {
        for alert in [false, true] {
            let w = Hidden::new(alert);
            w.send(WM_LBUTTONDOWN);
            assert!(w.has_capture(), "alert {alert}");
            w.send(WM_LBUTTONUP);
            assert!(!w.has_capture(), "alert {alert}");
            assert_eq!(w.events(), ["down", "up"], "alert {alert}");
        }
    }

    /// The capture is lost while the button is held: the app is told, once. WM_CANCELMODE
    /// makes `DefWindowProcW` release it (the system sends it for a message box, and
    /// `EnableWindow` does).
    #[test]
    fn a_lost_capture_is_reported_once() {
        for alert in [false, true] {
            let w = Hidden::new(alert);
            w.send(WM_LBUTTONDOWN);
            w.send(WM_CANCELMODE);
            assert!(!w.has_capture(), "alert {alert}");
            assert_eq!(w.events(), ["down", "lost"], "alert {alert}");
            w.send(WM_LBUTTONUP);
            assert_eq!(w.events(), ["up"], "alert {alert}");
        }
    }

    /// Another window takes the capture outside the handlers: the holder is told.
    #[test]
    fn a_capture_taken_by_another_window_is_reported() {
        for alert in [false, true] {
            let (w, other) = (Hidden::new(alert), Hidden::new(false));
            w.send(WM_LBUTTONDOWN);
            // SAFETY: both windows belong to this thread.
            unsafe { SetCapture(other.hwnd) };
            assert_eq!(w.events(), ["down", "lost"], "alert {alert}");
            assert!(other.events().is_empty());
        }
    }

    /// Losing the capture also ends the move of an alert window. The move is set up here, not
    /// by a press: that reads the pointer's position, which fails while another desktop has
    /// the input (lock screen, UAC prompt).
    #[test]
    fn a_lost_capture_ends_the_move_of_an_alert_window() {
        let w = Hidden::new(true);
        let moving = || with_state(w.hwnd, |st| st.drag.is_some()).unwrap();
        with_state(w.hwnd, |st| {
            st.drag = Some(Drag {
                cursor: (100, 20),
                window: (0, 0),
            })
        });
        // SAFETY: a window of this thread; outside `with_state`, as in `bare_message`.
        unsafe { SetCapture(w.hwnd) };
        assert!(moving() && w.has_capture());
        w.send(WM_CANCELMODE);
        assert!(!moving() && !w.has_capture());
        assert_eq!(w.events(), ["lost"]);
    }

    /// S2: an alert window that grew (a line was added to it) is moved back onto the work
    /// area; one that fits stays where it is.
    #[test]
    fn grown_window_is_moved_back_onto_the_work_area() {
        let area = Rect::new(0, 0, 1920, 1032);
        assert_eq!(kept_inside((750, 380), (420, 300), area), (750, 380));
        assert_eq!(kept_inside((750, 760), (420, 300), area), (750, 732), "the bottom edge");
        assert_eq!(
            kept_inside((1600, 100), (420, 300), area),
            (1500, 100),
            "the right edge"
        );
        assert_eq!(kept_inside((-30, -30), (420, 300), area), (0, 0));
        // Larger than the work area: the top-left corner stays visible.
        assert_eq!(kept_inside((10, 10), (420, 2000), area), (10, 0));
        let left = Rect::new(-1920, 0, 1920, 1080);
        assert_eq!(kept_inside((-400, 900), (420, 300), left), (-420, 780));
    }

    /// Nothing is repainted for a minimised window, even mid-animation.
    #[test]
    fn no_frames_while_minimised() {
        assert!(pacing_wanted(true, false));
        assert!(!pacing_wanted(true, true));
        assert!(!pacing_wanted(false, false));
    }
}
