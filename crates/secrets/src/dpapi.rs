//! Windows' data protection (DPAPI) with the current user's key: `CryptProtectData` and
//! `CryptUnprotectData`, never with a prompt. What one account on one PC encrypts, only that
//! account on that PC (or wherever its roaming profile goes) can decrypt.

/// Mixed into every encryption, and needed to decrypt: a blob is Prestissimo's, not any
/// program's that asks DPAPI for the user's data in general.
pub const ENTROPY: &[u8] = b"prestissimo secret";

#[cfg(windows)]
pub use windows_impl::{decrypt, encrypt};

#[cfg(windows)]
mod windows_impl {
    use super::ENTROPY;
    use crate::SecretBytes;
    use std::ffi::c_void;
    use std::io;

    /// DATA_BLOB.
    #[repr(C)]
    struct Blob {
        len: u32,
        data: *mut u8,
    }

    impl Blob {
        /// A blob over `bytes`, which DPAPI only reads.
        fn over(bytes: &[u8]) -> io::Result<Blob> {
            let len = u32::try_from(bytes.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a secret of 4 GB or more"))?;
            Ok(Blob { len, data: bytes.as_ptr().cast_mut() })
        }

        fn empty() -> Blob {
            Blob { len: 0, data: std::ptr::null_mut() }
        }
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            input: *const Blob,
            description: *const u16,
            entropy: *const Blob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
        fn CryptUnprotectData(
            input: *const Blob,
            description: *mut *mut u16,
            entropy: *const Blob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    /// Never shows anything: a call that would need the user's input fails instead.
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    /// Copies DPAPI's output, zeroes its copy and frees it.
    ///
    /// # Safety
    /// `out` was filled by a successful CryptProtectData or CryptUnprotectData call.
    unsafe fn take(out: Blob) -> Vec<u8> {
        if out.data.is_null() {
            return Vec::new();
        }
        // SAFETY: DPAPI LocalAlloc'd `len` bytes at `data`, and hands them to the caller.
        unsafe {
            let bytes = std::slice::from_raw_parts(out.data, out.len as usize).to_vec();
            std::ptr::write_bytes(out.data, 0, out.len as usize);
            LocalFree(out.data.cast());
            bytes
        }
    }

    /// `secret` encrypted to the current user: DPAPI's blob, which starts with [`crate::HEADER`].
    pub fn encrypt(secret: &[u8]) -> io::Result<Vec<u8>> {
        let (input, entropy, mut out) = (Blob::over(secret)?, Blob::over(ENTROPY)?, Blob::empty());
        // SAFETY: the input and entropy blobs point at live bytes for the call; the output is
        // taken (and freed) only after a successful call.
        unsafe {
            let ok = CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null_mut(), std::ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out);
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(take(out))
        }
    }

    /// What `blob` holds, when the current user encrypted it here (with [`ENTROPY`]).
    pub fn decrypt(blob: &[u8]) -> io::Result<SecretBytes> {
        let (input, entropy, mut out) = (Blob::over(blob)?, Blob::over(ENTROPY)?, Blob::empty());
        // SAFETY: as in `encrypt`; no description is asked for.
        unsafe {
            let ok = CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            );
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(SecretBytes(take(out)))
        }
    }
}

#[cfg(not(windows))]
pub use other_impl::{decrypt, encrypt};

/// Off Windows there is no DPAPI: nothing is encrypted (Prestissimo runs on Windows only; the
/// build machine runs the other tests).
#[cfg(not(windows))]
mod other_impl {
    use crate::SecretBytes;
    use std::io;

    pub fn encrypt(_secret: &[u8]) -> io::Result<Vec<u8>> {
        Err(unsupported())
    }

    pub fn decrypt(_blob: &[u8]) -> io::Result<SecretBytes> {
        Err(unsupported())
    }

    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "secrets are encrypted with Windows' data protection, which only Windows has")
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn what_is_encrypted_decrypts_with_this_account_only_and_shows_nothing() {
        use super::{decrypt, encrypt};
        let secret = b"made-up secret 7f3a";
        let blob = encrypt(secret).unwrap();
        assert!(crate::is_encrypted(&blob), "a DPAPI blob");
        assert!(!blob.windows(secret.len()).any(|w| w == secret), "the blob does not hold the secret as it is");
        assert_eq!(decrypt(&blob).unwrap().as_bytes(), secret);
        // Twice is two different blobs (DPAPI salts each one), both readable.
        let again = encrypt(secret).unwrap();
        assert_ne!(blob, again);
        assert_eq!(decrypt(&again).unwrap().as_bytes(), secret);
        let mut damaged = blob.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 0x55;
        assert!(decrypt(&damaged).is_err(), "a damaged blob is refused");
        assert!(decrypt(b"plain text").is_err());
    }
}
