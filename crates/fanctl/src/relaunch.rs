//! Setup starts this helper after replacing the programs. Explorer opens the new window as
//! the interactive desktop user, even when Setup itself started with an elevated token.

use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IServiceProvider,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{BSTR, Interface};

pub fn window() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::current_exe()?;
    let executable = BSTR::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>());
    let empty = VARIANT::default();
    let show = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                Anonymous: VARIANT_0_0_0 { lVal: 1 }, // SW_SHOWNORMAL
                ..Default::default()
            }),
        },
    };

    // Look up the desktop view's Shell.Application, which runs in Explorer. Creating a
    // Shell.Application directly would use the elevated caller's token.
    // https://devblogs.microsoft.com/oldnewthing/20131118-00/?p=2643
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| {
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
            let desktop = windows.FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut 0, SWFO_NEEDDISPATCH)?;
            let service = desktop.cast::<IServiceProvider>()?;
            let browser: IShellBrowser = service.QueryService(&SID_STopLevelBrowser)?;
            let view: IShellFolderViewDual = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
            let shell = view.Application()?.cast::<IShellDispatch2>()?;
            shell.ShellExecute(&executable, &empty, &empty, &empty, &show)
        })();
        CoUninitialize();
        result?;
    }
    Ok(())
}
