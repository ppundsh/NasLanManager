//! Win11 toasts for an unpackaged app.
//!
//! The AppUserModelID is registered under HKCU\Software\Classes\AppUserModelId so toasts show
//! "NasLanManager" as the sender. The installer will additionally create a Start-menu shortcut
//! carrying the same AUMID (CLAUDE.md §3).

use crate::text::{self, Lang};
use nlm_core::notification::Notification;
use windows::core::{w, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

pub const APP_ID: &str = "NasLanManager.Manager";

pub fn register_app_id() {
    let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    let name: Vec<u16> = "NasLanManager".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: valid key / value names and a NUL-terminated UTF-16 buffer of the stated size.
    unsafe {
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &key,
            w!("DisplayName"),
            REG_SZ.0,
            Some(name.as_ptr() as *const core::ffi::c_void),
            (name.len() * 2) as u32,
        );
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID));
    }
}

/// Shows one notification. Must run on a thread with COM initialized.
pub fn show(lang: Lang, n: &Notification) -> windows::core::Result<()> {
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(text::toast_xml(lang, n)))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    // Same tag = a re-sent duplicate replaces the earlier toast instead of stacking.
    toast.SetTag(&HSTRING::from(n.id.to_string()))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)
}
