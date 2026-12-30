//! Where the connection to Telegram is kept: one entry of the system's
//! protected store. Nothing of it is in a file of Boxfish.

use boxfish_core::secrets;
use std::path::Path;

/// One text that only this user of the system can read.
///
/// Each call may wait for the person, whom the system asks, so none is made
/// between the messages. `load` gives `None` only when there is certainly no
/// entry. An error says nothing on purpose: the text of the entry holds the
/// token.
#[allow(clippy::result_unit_err)]
pub trait Vault: Send + Sync + 'static {
    fn load(&self) -> Result<Option<String>, ()>;
    fn save(&self, text: &str) -> Result<(), ()>;
    fn delete(&self) -> Result<(), ()>;
}

/// The Credential Manager or the Keychain.
pub struct SystemVault {
    account: String,
}

impl SystemVault {
    /// The entry of the window that keeps its data in `BOXFISH_DATA_DIR`, or
    /// of the usual one. Another folder of data is another Boxfish, and must
    /// not listen to the same bot.
    pub fn for_current_data() -> Self {
        let dir = std::env::var_os("BOXFISH_DATA_DIR").filter(|dir| !dir.is_empty());
        Self::of(dir.as_deref().map(Path::new))
    }

    fn of(dir: Option<&Path>) -> Self {
        let account = match dir {
            None => "telegram".into(),
            Some(dir) => {
                let text = dir.to_string_lossy().replace('\\', "/");
                let digest = ring::digest::digest(
                    &ring::digest::SHA256,
                    text.trim_end_matches('/').as_bytes(),
                );
                let tag: String = digest.as_ref()[..8]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                format!("telegram-{tag}")
            }
        };
        Self { account }
    }
}

impl Vault for SystemVault {
    fn load(&self) -> Result<Option<String>, ()> {
        secrets::get_named(&self.account).map_err(|_| ())
    }

    fn save(&self, text: &str) -> Result<(), ()> {
        secrets::set_named(&self.account, text).map_err(|_| ())
    }

    fn delete(&self) -> Result<(), ()> {
        secrets::delete_named(&self.account).map_err(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_folder_of_data_has_its_own_entry() {
        let usual = SystemVault::of(None).account;
        let one = SystemVault::of(Some(Path::new("C:/one"))).account;
        let other = SystemVault::of(Some(Path::new("C:/other"))).account;
        assert_eq!(usual, "telegram");
        assert_ne!(one, usual);
        assert_ne!(one, other);
        assert_eq!(one, SystemVault::of(Some(Path::new("C:\\one\\"))).account);
    }

    /// An entry of a test, removed also when the test fails.
    struct Entry(SystemVault);

    impl Drop for Entry {
        fn drop(&mut self) {
            let _ = self.0.delete();
        }
    }

    #[test]
    fn round_trip_in_the_system_store() {
        let entry = Entry(SystemVault {
            account: format!("telegram-test-{}", boxfish_core::model::new_id()),
        });
        let vault = &entry.0;
        assert_eq!(vault.load(), Ok(None));
        vault.save("invented {\"token\":\"1:x\"}").unwrap();
        let read = vault.load();
        vault.delete().unwrap();
        assert_eq!(read, Ok(Some("invented {\"token\":\"1:x\"}".into())));
        assert_eq!(vault.load(), Ok(None));
        vault.delete().unwrap();
    }
}
