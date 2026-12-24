//! The program carries its icon images: `prestissimo.exe` has two icon resources, id 1 for a dark
//! taskbar and id 2 for a light one (`crates/tui/prestissimo.rc`). Id 1 comes first, so the Start
//! menu shortcut (`prestissimo.exe,0`) shows the dark-background mark.
//!
//! The test opens the built program as a data file, so it runs no code from it and needs no
//! window.
#![cfg(windows)]

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{FreeLibrary, HINSTANCE, HMODULE};
use windows::Win32::System::LibraryLoader::{
    LoadLibraryExW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, LoadImageW, HICON, IMAGE_ICON, LR_DEFAULTCOLOR};

/// Resource id of the mark for a dark taskbar.
const ICON_DARK_BG: usize = 1;
/// Resource id of the mark for a light taskbar.
const ICON_LIGHT_BG: usize = 2;

/// The built `prestissimo.exe`: it sits in the folder above the test program's `deps` folder, as
/// `prestissimo-engine.exe` does for `e2e_real_engine.rs`.
fn program() -> PathBuf {
    let beside_tests = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(|dir| dir.join("prestissimo.exe")));
    let exe = beside_tests
        .filter(|path| path.exists())
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_prestissimo")));
    assert!(exe.exists(), "build prestissimo first: {}", exe.display());
    exe
}

/// The icon with this resource id, at 16 by 16, if the module carries it.
fn icon_16(module: HMODULE, id: usize) -> Option<HICON> {
    // MAKEINTRESOURCE: a small integer in the place of a name.
    let name = PCWSTR(id as *const u16);
    // SAFETY: `module` is loaded and stays loaded for the call, and `name` is a resource id.
    let image = unsafe {
        LoadImageW(Some(HINSTANCE::from(module)), name, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR)
    };
    image.ok().map(|handle| HICON(handle.0))
}

#[test]
fn the_program_carries_both_icon_marks() {
    let path: Vec<u16> = program().as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `path` ends in a zero, and the module is freed below.
    let module = unsafe {
        LoadLibraryExW(
            PCWSTR(path.as_ptr()),
            None,
            LOAD_LIBRARY_AS_IMAGE_RESOURCE | LOAD_LIBRARY_AS_DATAFILE,
        )
    }
    .expect("open prestissimo.exe to read its resources");

    let dark = icon_16(module, ICON_DARK_BG);
    let light = icon_16(module, ICON_LIGHT_BG);
    let found = (dark.is_some(), light.is_some());

    for icon in [dark, light].into_iter().flatten() {
        // SAFETY: each icon was made by LoadImageW above and is destroyed once.
        let _ = unsafe { DestroyIcon(icon) };
    }
    // SAFETY: `module` came from LoadLibraryExW above and is freed once.
    let _ = unsafe { FreeLibrary(module) };

    assert_eq!(found, (true, true), "icon resources 1 (dark) and 2 (light) in prestissimo.exe");
}
