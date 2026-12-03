//! Writes the taskbar jump list (Windows): the tasks "停止關機" and "開啟控制中心" (no status:
//! that is in the tray menu).

use crate::text::{tr, Lang};

/// Rebuilds the jump list (main thread, COM initialized there). Errors are only logged:
/// the jump list is a convenience.
pub fn update(l: Lang) {
    if let Err(e) = build(l) {
        eprintln!("jump list: {e}");
    }
}

fn build(l: Lang) -> windows::core::Result<()> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
    };
    let exe = std::env::current_exe()
        .map_err(|e| windows::core::Error::new(windows::core::HRESULT(0x8000_4005u32 as i32), e.to_string()))?;
    let dev = if crate::link::dev() { " --dev" } else { "" };
    let link = |args: &str, title: &str| -> windows::core::Result<IShellLinkW> {
        // SAFETY: COM calls on objects created here.
        unsafe {
            let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            sl.SetPath(&HSTRING::from(exe.as_os_str()))?;
            sl.SetArguments(&HSTRING::from(format!("{args}{dev}")))?;
            sl.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
            sl.SetDescription(&HSTRING::from(title))?;
            let store: IPropertyStore = sl.cast()?;
            store.SetValue(&PKEY_Title, &PROPVARIANT::from(title))?;
            store.Commit()?;
            Ok(sl)
        }
    };
    // SAFETY: COM calls on objects created here; the list is committed or abandoned.
    unsafe {
        let list: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        list.SetAppID(&HSTRING::from(crate::toast::APP_ID))?;
        let mut slots = 0u32;
        let _removed: IObjectArray = list.BeginList(&mut slots)?;
        let tasks: IObjectCollection = CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        tasks.AddObject(&link("--cancel-shutdown", tr(l, "停止關機", "Stop the shutdown"))?)?;
        tasks.AddObject(&link("--open overview", tr(l, "開啟控制中心", "Open control center"))?)?;
        list.AddUserTasks(&tasks.cast::<IObjectArray>()?)?;
        list.CommitList()?;
    }
    Ok(())
}
