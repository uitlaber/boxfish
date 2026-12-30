//! Encryption for what is kept on disk only for the current user. Windows
//! does it itself (DPAPI). On macOS the key lies in the Keychain, see
//! `seal/mac.rs`. Elsewhere there is none.

use std::io;
use std::path::Path;

#[cfg(target_os = "macos")]
mod mac;

/// Whether this system has any encryption for us.
pub const ENCRYPTS: bool = cfg!(any(windows, target_os = "macos"));

/// The key could not be had. The text is ours and is shown to the person.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NoKey(pub(crate) String);

/// Encrypts what belongs to one data folder. Clones share the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealer {
    #[cfg(target_os = "macos")]
    keeper: std::sync::Arc<mac::Keeper>,
}

#[cfg(target_os = "macos")]
impl Sealer {
    /// Asks the Keychain for nothing yet.
    pub fn for_dir(data_dir: &Path) -> Self {
        Self {
            keeper: mac::keeper_for(data_dir),
        }
    }

    /// The first call may wait for the person: the Keychain asks them.
    /// Not for the thread that draws.
    pub fn seal(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        self.keeper.seal(data)
    }

    /// The same, but gives up when the Keychain does not answer soon.
    pub fn seal_soon(&self, data: &[u8]) -> Option<Vec<u8>> {
        self.keeper.seal_soon(data)
    }

    /// `None` when the data is damaged or was sealed with another key.
    pub fn unseal(&self, data: &[u8]) -> io::Result<Option<Vec<u8>>> {
        self.keeper.unseal(data)
    }
}

#[cfg(windows)]
impl Sealer {
    pub fn for_dir(_: &Path) -> Self {
        Self {}
    }

    pub fn seal(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        crypt(data, true).ok_or_else(|| io::Error::other(t!("Windows не зашифровала данные")))
    }

    pub fn seal_soon(&self, data: &[u8]) -> Option<Vec<u8>> {
        crypt(data, true)
    }

    pub fn unseal(&self, data: &[u8]) -> io::Result<Option<Vec<u8>>> {
        Ok(crypt(data, false))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl Sealer {
    pub fn for_dir(_: &Path) -> Self {
        Self {}
    }

    pub fn seal(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn seal_soon(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }

    pub fn unseal(&self, _: &[u8]) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[cfg(windows)]
fn crypt(data: &[u8], seal: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().ok()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: `input` points at `data` for the whole call and is only read;
    // on success `output` is a block of `cbData` bytes that we copy and free.
    unsafe {
        let done = match seal {
            true => CryptProtectData(&input, null(), null(), null(), null(), flags, &mut output),
            false => CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                flags,
                &mut output,
            ),
        };
        if done == 0 || output.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Some(bytes)
    }
}
