//! A stand-in for a plugin built for a later plugin API: its DLL reports version 2, whatever its
//! manifest says. Prestissimo's tests check that the host refuses it before it resolves or calls
//! its start function, since a table from another version may be laid out differently.
//!
//! It is written by hand, without the SDK, as a DLL from another SDK version would be.

/// The plugin API version this DLL claims.
#[no_mangle]
pub extern "C" fn prestissimo_plugin_api() -> u32 {
    2
}

/// Never called by a correct host. It ends the process, so a test that reached it fails loudly.
#[no_mangle]
pub extern "C" fn prestissimo_plugin_start() {
    std::process::abort()
}
