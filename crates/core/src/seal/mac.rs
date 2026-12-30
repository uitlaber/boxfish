//! AES-256-GCM with a random key that lies in the Keychain.
//!
//! A key once made is never replaced: everything sealed with it would be
//! lost. A new one is made only when the Keychain says plainly that there is
//! none, and it is added, not written over, so two programs that start
//! together end up with the same key.
//!
//! Which key a data folder has:
//! - the usual folder: the entry `data-key`;
//! - a folder among the temporary files, as tests, demos and trial runs have:
//!   a key in memory, gone with the process. The Keychain is not touched;
//! - any other folder of `BOXFISH_DATA_DIR`: an entry of its own.

use super::NoKey;
#[cfg(test)]
use super::Sealer;
use crate::{secrets, store};
use data_encoding::HEXLOWER;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::digest;
use ring::rand::{SecureRandom as _, SystemRandom};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The version of the format. It opens every sealed record and is
/// authenticated with it; the nonce and the encrypted data follow.
const MARK: &[u8; 4] = b"BXF1";
const KEY_LEN: usize = 32;
/// How long [`Keeper::seal_soon`] waits for the Keychain.
const SOON: Duration = Duration::from_secs(2);

/// Where the key is kept between runs. Errors are texts for the person.
pub(super) trait Vault: Send + Sync {
    /// `None` only when there is certainly no key.
    fn read(&self) -> Result<Option<Vec<u8>>, String>;
    /// Leaves the key that is already there alone; that is not an error.
    fn add(&self, key: &[u8]) -> Result<(), String>;
}

struct Keychain {
    service: &'static str,
    account: String,
}

fn refusal(code: i32) -> String {
    t!(
        "Связка ключей не дала ключ шифрования, код {code}; перезапусти Boxfish и разреши доступ",
        code = code
    )
}

impl Vault for Keychain {
    fn read(&self) -> Result<Option<Vec<u8>>, String> {
        secrets::keychain::read(self.service, &self.account).map_err(refusal)
    }

    fn add(&self, key: &[u8]) -> Result<(), String> {
        secrets::keychain::add(self.service, &self.account, key).map_err(refusal)
    }
}

#[derive(Default)]
struct Memory(Mutex<Option<Vec<u8>>>);

impl Vault for Memory {
    fn read(&self) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn add(&self, key: &[u8]) -> Result<(), String> {
        self.0.lock().unwrap().get_or_insert_with(|| key.to_vec());
        Ok(())
    }
}

/// `None` when there is no key and none was to be made.
fn obtain(vault: &dyn Vault, create: bool) -> Result<Option<LessSafeKey>, String> {
    let mut found = vault.read()?;
    if found.is_none() && create {
        let mut key = [0; KEY_LEN];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| t!("система не дала случайных чисел"))?;
        vault.add(HEXLOWER.encode(&key).as_bytes())?;
        // Somebody else's key may have been first. What is kept is the key.
        found = vault.read()?;
        if found.is_none() {
            return Err(t!("ключ шифрования не сохранился в Связке ключей").into());
        }
    }
    let Some(found) = found else {
        return Ok(None);
    };
    HEXLOWER
        .decode(&found)
        .ok()
        .and_then(|key| UnboundKey::new(&AES_256_GCM, &key).ok())
        .map(|key| Some(LessSafeKey::new(key)))
        .ok_or_else(|| t!("ключ шифрования в Связке ключей повреждён").into())
}

enum State {
    Unasked,
    /// Somebody waits for the vault. `late`: it has taken longer than
    /// [`SOON`], so the Keychain is probably asking the person.
    Asking {
        late: bool,
    },
    Ready(Box<LessSafeKey>),
    /// Remembered until the restart, or every write would ask again.
    Refused(String),
}

/// The key of one data folder, asked for once.
pub(super) struct Keeper {
    vault: Box<dyn Vault>,
    state: Mutex<State>,
    changed: Condvar,
}

impl std::fmt::Debug for Keeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keeper")
    }
}

/// Sealers are the same when they share the key.
impl PartialEq for Keeper {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Keeper {}

impl Keeper {
    fn new(vault: impl Vault + 'static) -> Arc<Self> {
        Arc::new(Self {
            vault: Box::new(vault),
            state: Mutex::new(State::Unasked),
            changed: Condvar::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn key(&self, create: bool) -> Result<Option<LessSafeKey>, NoKey> {
        let mut state = self.state();
        loop {
            match &*state {
                State::Ready(key) => return Ok(Some(LessSafeKey::clone(key))),
                State::Refused(text) => return Err(NoKey(text.clone())),
                State::Asking { .. } => {
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                State::Unasked => break,
            }
        }
        *state = State::Asking { late: false };
        // Not held meanwhile: `seal_soon` has to see that this takes long.
        drop(state);
        let found = obtain(&*self.vault, create);
        *self.state() = match &found {
            Ok(Some(key)) => State::Ready(Box::new(key.clone())),
            Ok(None) => State::Unasked,
            Err(text) => State::Refused(text.clone()),
        };
        self.changed.notify_all();
        found.map_err(NoKey)
    }

    fn key_soon(self: &Arc<Self>) -> Option<LessSafeKey> {
        let until = Instant::now() + SOON;
        let mut state = self.state();
        if matches!(*state, State::Unasked) {
            let keeper = self.clone();
            std::thread::Builder::new()
                .name("boxfish-key".into())
                .spawn(move || keeper.key(true))
                .ok()?;
        }
        loop {
            match &mut *state {
                State::Ready(key) => return Some(LessSafeKey::clone(key)),
                State::Refused(_) | State::Asking { late: true } => return None,
                State::Asking { late } if Instant::now() >= until => {
                    *late = true;
                    return None;
                }
                State::Unasked if Instant::now() >= until => return None,
                State::Asking { .. } | State::Unasked => {}
            }
            let left = until.saturating_duration_since(Instant::now());
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    pub(super) fn seal(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        let key = self.key(true).map_err(io::Error::other)?;
        let key = key.ok_or_else(|| io::Error::other("no key was made"))?;
        encrypt(&key, data).ok_or_else(|| io::Error::other("the data was not encrypted"))
    }

    pub(super) fn seal_soon(self: &Arc<Self>, data: &[u8]) -> Option<Vec<u8>> {
        encrypt(&self.key_soon()?, data)
    }

    pub(super) fn unseal(&self, data: &[u8]) -> io::Result<Option<Vec<u8>>> {
        let key = self.key(false).map_err(io::Error::other)?;
        Ok(key.and_then(|key| decrypt(&key, data)))
    }
}

fn encrypt(key: &LessSafeKey, data: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let mut body = data.to_vec();
    let unique = Nonce::assume_unique_for_key(nonce);
    key.seal_in_place_append_tag(unique, Aad::from(MARK), &mut body)
        .ok()?;
    Some([MARK.as_slice(), &nonce, &body].concat())
}

fn decrypt(key: &LessSafeKey, sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, body) = sealed.strip_prefix(MARK)?.split_at_checked(NONCE_LEN)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut body = body.to_vec();
    let len = key
        .open_in_place(nonce, Aad::from(MARK), &mut body)
        .ok()?
        .len();
    body.truncate(len);
    Some(body)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Place {
    Memory,
    /// The account of the Keychain entry.
    Entry(String),
}

/// The path without links; what does not exist yet is taken as it is.
fn real(path: &Path) -> PathBuf {
    for dir in path.ancestors() {
        if let Ok(found) = dir.canonicalize() {
            return match path.strip_prefix(dir) {
                Ok(rest) if !rest.as_os_str().is_empty() => found.join(rest),
                _ => found,
            };
        }
    }
    path.to_path_buf()
}

fn place_of(data_dir: &Path) -> Place {
    let dir = real(data_dir);
    let usual = store::usual_dir().ok().map(|usual| real(&usual));
    let temporary = [
        std::env::temp_dir(),
        "/tmp".into(),
        "/var/tmp".into(),
        "/var/folders".into(),
    ];
    let temporary = temporary.iter().map(|root| real(root)).any(|root| {
        // A strange TMPDIR must not turn the usual folder into a temporary one.
        let strange = usual.as_ref().is_some_and(|usual| usual.starts_with(&root));
        dir.starts_with(&root) && !strange
    });
    if temporary {
        return Place::Memory;
    }
    if usual.is_some_and(|usual| usual == dir) {
        return Place::Entry("data-key".into());
    }
    let hash = digest::digest(&digest::SHA256, dir.as_os_str().as_encoded_bytes());
    Place::Entry(format!("data-key-{}", HEXLOWER.encode(&hash.as_ref()[..8])))
}

pub(super) fn keeper_for(data_dir: &Path) -> Arc<Keeper> {
    static KEEPERS: Mutex<Option<HashMap<Place, Arc<Keeper>>>> = Mutex::new(None);
    let place = place_of(data_dir);
    let mut keepers = KEEPERS.lock().unwrap_or_else(PoisonError::into_inner);
    keepers
        .get_or_insert_default()
        .entry(place.clone())
        .or_insert_with(|| match place {
            Place::Memory => Keeper::new(Memory::default()),
            Place::Entry(account) => Keeper::new(Keychain {
                service: secrets::SERVICE,
                account,
            }),
        })
        .clone()
}

#[cfg(test)]
impl Sealer {
    /// A key of its own, in memory.
    pub(crate) fn alone() -> Self {
        Self {
            keeper: Keeper::new(Memory::default()),
        }
    }

    /// The vault says no every time.
    pub(crate) fn refused() -> Self {
        Self {
            keeper: Keeper::new(tests::Refusing::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[derive(Default)]
    pub(super) struct Refusing(Arc<AtomicUsize>);

    impl Vault for Refusing {
        fn read(&self) -> Result<Option<Vec<u8>>, String> {
            self.0.fetch_add(1, SeqCst);
            Err(refusal(-128))
        }

        fn add(&self, _: &[u8]) -> Result<(), String> {
            panic!("a refusal must not make a new key");
        }
    }

    #[test]
    fn data_comes_back_and_no_change_goes_unnoticed() {
        let sealer = Sealer::alone();
        for data in [b"".as_slice(), b"SECRET=1", &[0xff; 100_000]] {
            let sealed = sealer.seal(data).unwrap();
            assert_eq!(sealer.unseal(&sealed).unwrap().as_deref(), Some(data));
        }
        let sealed = sealer.seal(b"SECRET=1").unwrap();
        assert!(!sealed.windows(6).any(|part| part == b"SECRET"));
        // Every record has a nonce of its own.
        assert_ne!(sealed, sealer.seal(b"SECRET=1").unwrap());
        for at in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert_eq!(sealer.unseal(&changed).unwrap(), None, "byte {at}");
            assert_eq!(sealer.unseal(&sealed[..at]).unwrap(), None, "cut at {at}");
        }
        let longer = [sealed.as_slice(), b"x"].concat();
        assert_eq!(sealer.unseal(&longer).unwrap(), None);
        // Somebody else's key.
        let other = Sealer::alone();
        assert_eq!(other.unseal(&sealed).unwrap(), None);
        other.seal(b"x").unwrap();
        assert_eq!(other.unseal(&sealed).unwrap(), None);
    }

    #[test]
    fn reading_makes_no_key() {
        let vault = Memory::default();
        assert!(obtain(&vault, false).unwrap().is_none());
        assert!(vault.0.lock().unwrap().is_none());
        assert!(obtain(&vault, true).unwrap().is_some());
        let made = vault.0.lock().unwrap().clone();
        assert!(obtain(&vault, true).unwrap().is_some());
        assert_eq!(*vault.0.lock().unwrap(), made);
    }

    #[test]
    fn a_refusal_is_asked_for_once_and_makes_no_key() {
        let asked = Arc::new(AtomicUsize::new(0));
        let keeper = Keeper::new(Refusing(asked.clone()));
        for _ in 0..3 {
            let error = keeper.seal(b"x").unwrap_err();
            assert!(crate::text::io_text(&error).contains("Связка ключей"));
            assert!(keeper.unseal(b"x").is_err());
            assert!(keeper.seal_soon(b"x").is_none());
        }
        assert_eq!(asked.load(SeqCst), 1);
    }

    /// The person says no after a while.
    struct SlowRefusal(Arc<Barrier>);

    impl Vault for SlowRefusal {
        fn read(&self) -> Result<Option<Vec<u8>>, String> {
            self.0.wait();
            Err(refusal(-128))
        }

        fn add(&self, _: &[u8]) -> Result<(), String> {
            panic!("neither silence nor a refusal makes a new key");
        }
    }

    #[test]
    fn a_silent_keychain_that_refuses_in_the_end_makes_no_key() {
        let answer = Arc::new(Barrier::new(2));
        let keeper = Keeper::new(SlowRefusal(answer.clone()));
        assert!(keeper.seal_soon(b"x").is_none());
        assert!(matches!(*keeper.state(), State::Asking { late: true }));
        answer.wait();
        assert!(keeper.seal(b"x").is_err());
        assert!(keeper.unseal(b"x").is_err());
        assert!(matches!(*keeper.state(), State::Refused(_)));
    }

    #[test]
    fn a_damaged_key_is_an_error_and_stays() {
        for damaged in ["", "rubbish", "00ff", &"zz".repeat(32), &"0a".repeat(33)] {
            let vault = Memory(Mutex::new(Some(damaged.into())));
            assert!(obtain(&vault, true).is_err(), "{damaged}");
            assert_eq!(*vault.0.lock().unwrap(), Some(damaged.into()));
        }
    }

    /// Answers when told to, as the Keychain does when it asks the person.
    struct Slow(Arc<Barrier>, Memory);

    impl Vault for Slow {
        fn read(&self) -> Result<Option<Vec<u8>>, String> {
            if self.1.read()?.is_none() {
                self.0.wait();
            }
            self.1.read()
        }

        fn add(&self, key: &[u8]) -> Result<(), String> {
            self.1.add(key)
        }
    }

    #[test]
    fn a_question_to_the_person_holds_nobody_up_for_long() {
        let answer = Arc::new(Barrier::new(2));
        let keeper = Keeper::new(Slow(answer.clone(), Memory::default()));
        assert!(keeper.seal_soon(b"x").is_none());
        // The first one has waited for all the others.
        let started = Instant::now();
        assert!(keeper.seal_soon(b"x").is_none());
        assert!(started.elapsed() < SOON);
        answer.wait();
        let sealed = keeper.seal(b"x").unwrap();
        assert!(keeper.seal_soon(b"x").is_some());
        assert_eq!(keeper.unseal(&sealed).unwrap().unwrap(), b"x");
    }

    /// An entry of this test alone, removed also when the test fails.
    struct TestEntry(String);

    impl TestEntry {
        const SERVICE: &str = "Boxfish test";

        fn new() -> Self {
            Self(format!("data-key-{}", crate::model::new_id()))
        }

        fn vault(&self) -> Keychain {
            Keychain {
                service: Self::SERVICE,
                account: self.0.clone(),
            }
        }
    }

    impl Drop for TestEntry {
        fn drop(&mut self) {
            let _ = secrets::keychain::delete(Self::SERVICE, &self.0);
        }
    }

    #[test]
    fn those_who_start_together_get_one_key_from_the_keychain() {
        const MANY: usize = 6;
        let entry = TestEntry::new();
        assert_eq!(entry.vault().read(), Ok(None));
        let start = Barrier::new(MANY);
        // Keepers share nothing but the Keychain, as separate programs do.
        let sealed: Vec<Vec<u8>> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..MANY)
                .map(|_| {
                    scope.spawn(|| {
                        let keeper = Keeper::new(entry.vault());
                        start.wait();
                        keeper.seal(b"same").unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let later = Keeper::new(entry.vault());
        for sealed in &sealed {
            assert_eq!(later.unseal(sealed).unwrap().as_deref(), Some(&b"same"[..]));
        }
        // Separate programs too. A question to the person would be a failure.
        let own = std::env::current_exe().unwrap();
        let programs = |entry: &TestEntry| -> Vec<_> {
            let start = || {
                std::process::Command::new(&own)
                    .args(["--exact", "seal::mac::tests::another_program", "--ignored"])
                    .args(["--nocapture", "--test-threads=1"])
                    .env(PROGRAM, &entry.0)
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            };
            let started: Vec<_> = (0..4).map(|_| start()).collect();
            started
                .into_iter()
                .map(|child| {
                    let out = child.wait_with_output().unwrap();
                    let text = String::from_utf8(out.stdout).unwrap();
                    let sealed = text.split('=').nth(1).expect(&text);
                    HEXLOWER.decode(sealed.as_bytes()).unwrap()
                })
                .collect()
        };
        let fresh = TestEntry::new();
        let sealed = programs(&fresh);
        let reader = Keeper::new(fresh.vault());
        for sealed in &sealed {
            assert_eq!(
                reader.unseal(sealed).unwrap().as_deref(),
                Some(&b"same"[..])
            );
        }
        // Adding again changes nothing.
        let key = entry.vault().read().unwrap();
        entry.vault().add(b"another").unwrap();
        assert_eq!(entry.vault().read().unwrap(), key);
    }

    /// Names the entry for [`another_program`].
    const PROGRAM: &str = "BOXFISH_TEST_KEY_ENTRY";

    #[test]
    #[ignore = "a part of the test above, which starts it"]
    fn another_program() {
        use security_framework::os::macos::keychain::SecKeychain;
        let Ok(account) = std::env::var(PROGRAM) else {
            return;
        };
        let _quiet = SecKeychain::disable_user_interaction().unwrap();
        let keeper = Keeper::new(Keychain {
            service: TestEntry::SERVICE,
            account,
        });
        let sealed = keeper.seal(b"same").unwrap();
        println!("\n={}=", HEXLOWER.encode(&sealed));
    }

    #[test]
    fn a_temporary_folder_never_reaches_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(place_of(dir.path()), Place::Memory);
        assert_eq!(place_of(&dir.path().join("not/yet")), Place::Memory);
        assert_eq!(place_of(Path::new("/tmp/boxfish-demo")), Place::Memory);
        let usual = store::usual_dir().unwrap();
        assert_eq!(place_of(&usual), Place::Entry("data-key".into()));
        // A folder somebody chose for good has a key of its own.
        let chosen = usual.with_file_name("Boxfish of a test");
        let Place::Entry(account) = place_of(&chosen) else {
            panic!("not in the Keychain");
        };
        assert!(account.starts_with("data-key-"), "{account}");
    }
}
