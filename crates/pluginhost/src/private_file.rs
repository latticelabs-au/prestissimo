//! Files only the current user can open, the way prestissimo saves the Apple Music token: the
//! access list names the current user, full control, and nobody else, with nothing inherited from
//! the folder, from the moment the file exists. Plugins' secrets are kept in such files.
//!
//! Moved here from `prestissimo-audiobookshelf`, which keeps its own copy until the Audiobooks
//! plugin is ported.

/// Whether an SDDL access list (`D:` part) lets exactly one account do everything, with nothing
/// inherited, and `is_me` says that account is the current user. Windows writes some accounts as
/// an alias instead of a SID (`LA` for the built-in Administrator), so `is_me` gets the trustee as
/// written. The same rule as prestissimo's token file check.
pub fn owner_only(sddl: &str, is_me: &dyn Fn(&str) -> bool) -> bool {
    let Some(rest) = sddl.strip_prefix("D:") else { return false };
    let (flags, aces) = rest.split_at(rest.find('(').unwrap_or(rest.len()));
    let Some(trustee) = aces.strip_prefix("(A;;FA;;;").and_then(|a| a.strip_suffix(')')) else { return false };
    flags.contains('P') && !trustee.is_empty() && !trustee.contains(['(', ')', ';']) && is_me(trustee)
}

#[cfg(windows)]
pub use windows_impl::{create_new, is_owner_only};

#[cfg(windows)]
mod windows_impl {
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::path::Path;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{LocalFree, GENERIC_WRITE, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        ConvertStringSidToSidW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn os_error(e: windows::core::Error) -> io::Error {
        io::Error::from_raw_os_error(e.code().0 & 0xFFFF)
    }

    /// Copies a LocalAlloc'd, NUL-terminated UTF-16 string and frees it.
    ///
    /// # Safety
    /// `p` is such a string, owned by the caller.
    unsafe fn take_wide(p: PWSTR) -> String {
        // SAFETY: the caller hands over a valid NUL-terminated string it owns.
        unsafe {
            let s = String::from_utf16_lossy(p.as_wide());
            LocalFree(Some(HLOCAL(p.0.cast())));
            s
        }
    }

    /// The current user's SID as text (S-1-5-21-...).
    pub fn user_sid() -> io::Result<String> {
        // SAFETY: out pointers to locals and a buffer of the size the first call asks for; the
        // token handle is owned (and closed) by `owned`, the SID string is freed by take_wide.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(os_error)?;
            let owned = OwnedHandle::from_raw_handle(token.0);
            let mut needed = 0u32;
            // Fails with ERROR_INSUFFICIENT_BUFFER, saying how much is needed.
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
            if needed == 0 {
                return Err(io::Error::last_os_error());
            }
            // u64 cells: TOKEN_USER holds pointers and must be aligned for them.
            let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
            GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), (buf.len() * 8) as u32, &mut needed).map_err(os_error)?;
            drop(owned);
            let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
            let mut text = PWSTR::null();
            ConvertSidToStringSidW(sid, &mut text).map_err(os_error)?;
            Ok(take_wide(text))
        }
    }

    /// Creates a new file (an error if it exists) that only the current user can open, from the
    /// moment it exists.
    pub fn create_new(path: &Path) -> io::Result<File> {
        let sddl = wide(std::ffi::OsStr::new(&format!("D:P(A;;FA;;;{})", user_sid()?)));
        let name = wide(path.as_os_str());
        // SAFETY: NUL-terminated strings and a descriptor that outlive the calls; the descriptor is
        // freed here and the handle is owned by the returned File.
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None).map_err(os_error)?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let h = CreateFileW(PCWSTR(name.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_NONE, Some(&sa), CREATE_NEW, FILE_ATTRIBUTE_NORMAL, None);
            LocalFree(Some(HLOCAL(sd.0)));
            let h = h.map_err(os_error)?;
            Ok(File::from_raw_handle(h.0))
        }
    }

    /// A file's access list as SDDL, for example `D:P(A;;FA;;;S-1-5-21-...)`.
    fn dacl_sddl(path: &Path) -> io::Result<String> {
        let name = wide(path.as_os_str());
        // SAFETY: out pointers to locals; the descriptor and the string are LocalAlloc'd by
        // Windows and freed here.
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            let err = GetNamedSecurityInfoW(PCWSTR(name.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, &mut sd);
            if err.0 != 0 {
                return Err(io::Error::from_raw_os_error(err.0 as i32));
            }
            let mut text = PWSTR::null();
            let converted = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, None);
            LocalFree(Some(HLOCAL(sd.0)));
            converted.map_err(os_error)?;
            Ok(take_wide(text))
        }
    }

    /// A SID written in SDDL (S-1-... text or an alias such as `LA`), in S-1-... form.
    fn canonical_sid(text: &str) -> io::Result<String> {
        let name = wide(std::ffi::OsStr::new(text));
        // SAFETY: a NUL-terminated string and out pointers to locals; both allocations are freed.
        unsafe {
            let mut sid = PSID::default();
            ConvertStringSidToSidW(PCWSTR(name.as_ptr()), &mut sid).map_err(os_error)?;
            let mut out = PWSTR::null();
            let converted = ConvertSidToStringSidW(sid, &mut out);
            LocalFree(Some(HLOCAL(sid.0)));
            converted.map_err(os_error)?;
            Ok(take_wide(out))
        }
    }

    /// Whether only the current user can open the file.
    pub fn is_owner_only(path: &Path) -> io::Result<bool> {
        let me = user_sid()?;
        let sddl = dacl_sddl(path)?;
        Ok(super::owner_only(&sddl, &|trustee| trustee == me || canonical_sid(trustee).is_ok_and(|s| s == me)))
    }
}

#[cfg(unix)]
pub use unix_impl::{create_new, is_owner_only};

#[cfg(unix)]
mod unix_impl {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    pub fn create_new(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
    }

    pub fn is_owner_only(path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::owner_only;

    #[test]
    fn only_a_protected_single_full_control_entry_for_me_counts() {
        let me = |t: &str| t == "S-1-5-21-1";
        assert!(owner_only("D:P(A;;FA;;;S-1-5-21-1)", &me));
        assert!(owner_only("D:PAI(A;;FA;;;S-1-5-21-1)", &me));
        assert!(!owner_only("D:(A;;FA;;;S-1-5-21-1)", &me), "inherited entries may follow");
        assert!(!owner_only("D:P(A;;FA;;;S-1-5-21-1)(A;;FA;;;SY)", &me), "a second account");
        assert!(!owner_only("D:P(A;;FA;;;S-1-5-21-2)", &me), "someone else");
        assert!(!owner_only("D:P(A;;FR;;;S-1-5-21-1)", &me), "not full control");
        assert!(!owner_only("", &me));
    }
}
