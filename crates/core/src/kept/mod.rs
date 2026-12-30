//! Private keys Boxfish keeps its own encrypted copy of. One file per key in
//! `keys/`: what may be shown lies there readable, the text of the key is
//! sealed for the current user. A key's password is in the system store under
//! the id of the key.
//!
//! All of this may wait: for the disk, for the Keychain of a Mac, which asks
//! the person, or for the making of an RSA key. None of it is for the thread
//! that draws: run it through [`crate::secrets::aside`] or [`aside`].

mod format;

pub(crate) use format::{Decoded, can_sign, decode};

use crate::model::{AuthMethod, Host, new_id};
use crate::seal::Sealer;
use crate::secrets::{Secret, Store, Wanted};
use crate::ssh::SecretText;
use crate::text::{error_text, io_text};
use data_encoding::BASE64;
use russh::keys::ssh_key::private::{KeypairData, RsaKeypair};
use russh::keys::ssh_key::{LineEnding, PublicKey, public::KeyData};
use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKey};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use zeroize::Zeroizing;

const DIR: &str = "keys";
/// Part of the name of a file that could not be read and was set aside.
const DAMAGED: &str = ".damaged-";
/// Far above any private key.
const MAX_TEXT: u64 = 1024 * 1024;
const RSA_BITS: usize = 4096;

/// What may be shown about a kept key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptKey {
    pub id: String,
    pub name: String,
    /// As SSH names it, for example `ssh-ed25519`.
    pub algorithm: String,
    pub bits: u32,
    /// The OpenSSH line without a comment; see [`KeptKey::public_line`].
    pub public_key: String,
    /// `SHA256:...`, as printed by `ssh-keygen -l`.
    pub fingerprint: String,
    /// The text of the key needs a password.
    pub locked: bool,
}

impl KeptKey {
    /// `Ed25519`, `RSA 4096`, `ECDSA 256`.
    pub fn kind_text(&self) -> String {
        kind_text(&self.algorithm, self.bits)
    }

    /// The public half as one line for `authorized_keys`, named after the key.
    pub fn public_line(&self) -> String {
        match comment(&self.name) {
            name if name.is_empty() => self.public_key.clone(),
            name => format!("{} {name}", self.public_key),
        }
    }
}

fn kind_text(algorithm: &str, bits: u32) -> String {
    match algorithm {
        "ssh-ed25519" => "Ed25519".into(),
        "ssh-rsa" => format!("RSA {bits}"),
        _ if algorithm.starts_with("ecdsa-") => format!("ECDSA {bits}"),
        other => other.into(),
    }
}

/// A name that can neither end its line nor mean anything to a shell.
pub(crate) fn comment(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || " -_.@".contains(c) => c,
            _ => '_',
        })
        .take(100)
        .collect();
    safe.trim().to_string()
}

/// What a text holds, before anything is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    pub algorithm: String,
    pub bits: u32,
    pub fingerprint: String,
    pub public_key: String,
    /// The comment written into the key, a fair first name for it.
    pub comment: String,
    pub locked: bool,
}

impl KeyInfo {
    pub fn kind_text(&self) -> String {
        kind_text(&self.algorithm, self.bits)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    pub key: KeptKey,
    /// The same key was kept before: `key` is that one, nothing changed.
    pub existing: bool,
    /// The key is kept, but its password could not be saved: why.
    pub password_not_saved: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// By name.
    pub keys: Vec<KeptKey>,
    /// Files that are no kept key or cannot be read. They are left where they
    /// are or set aside, never written over.
    pub damaged: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewKind {
    Ed25519,
    Rsa4096,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("{}", t!("Укажи название ключа"))]
    NoName,
    #[error("{}", t!("Это не закрытый ключ: {0}", .0))]
    NotAKey(&'static str),
    #[error("{}", t!("Это открытый ключ, а нужен закрытый: обычно это файл рядом, без .pub на конце"))]
    PublicKey,
    #[error("{}", t!("Это сертификат, а нужен закрытый ключ"))]
    Certificate,
    #[error("{}", t!("Ключ зашифрован, нужен пароль ключа"))]
    NeedsPassword,
    #[error("{}", t!("Пароль не подошёл к этому ключу"))]
    WrongPassword,
    #[error("{}", t!("Этого ключа в Boxfish уже нет"))]
    Gone,
    #[error("{}", t!("Файл этого ключа в Boxfish повреждён"))]
    Damaged,
    /// Nothing was stored.
    #[error("{}", t!("Ключ не сохранён, его не удалось зашифровать: {0}", .0))]
    Seal(String),
    #[error("{}", t!("Не удалось расшифровать сохранённый ключ: {0}", .0))]
    Unseal(String),
    #[error("{}", t!("Такой файл уже есть: {0}. Выбери другое имя", .0.display()))]
    Exists(PathBuf),
    #[error("{}", t!("Не удалось прочитать файл ключа: {0}", .0))]
    Read(String),
    #[error("{}", t!("Не удалось записать ключ: {0}", .0))]
    Write(String),
    /// The system store of passwords; the text says what failed.
    #[error("{0}")]
    Store(String),
    #[error("{}", t!("Не удалось создать ключ"))]
    Generate,
}

/// Runs what may take long on a thread of its own, for work that needs no
/// store of passwords. It goes on when the future is dropped.
pub async fn aside<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
    Ok(crate::ssh::runtime().spawn_blocking(work).await?)
}

/// Hosts that sign in with the key.
pub fn hosts_using<'a>(id: &str, hosts: &'a [Host]) -> Vec<&'a Host> {
    hosts
        .iter()
        .filter(|host| host.auth == AuthMethod::Key && host.key_id.as_deref() == Some(id))
        .collect()
}

/// The text of a key file, to be looked at with [`inspect`] and added.
pub fn read_file(path: &Path) -> Result<SecretText, KeyError> {
    let read = || -> io::Result<Zeroizing<Vec<u8>>> {
        let file = fs::File::open(path)?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(16 * 1024));
        file.take(MAX_TEXT + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = read().map_err(|error| KeyError::Read(io_text(&error)))?;
    if bytes.len() as u64 > MAX_TEXT {
        return Err(KeyError::NotAKey(t!("файл слишком большой")));
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok(SecretText::from(text)),
        Err(_) => Err(KeyError::NotAKey(t!("формат не распознан"))),
    }
}

/// The key in `text` and whether it needed the password.
fn open(text: &str, password: Option<&SecretText>) -> Result<(PrivateKey, bool), KeyError> {
    let decoded = match decode(text, None) {
        Decoded::Encrypted => {
            let password = password
                .filter(|password| !password.expose().is_empty())
                .ok_or(KeyError::NeedsPassword)?;
            (decode(text, Some(password)), true)
        }
        decoded => (decoded, false),
    };
    match decoded {
        (Decoded::Key(key), locked) if can_sign(&key) => Ok((*key, locked)),
        (Decoded::Key(_), _) => Err(KeyError::NotAKey(t!("такой вид ключа не поддерживается"))),
        (Decoded::Encrypted, _) => Err(KeyError::NeedsPassword),
        (Decoded::WrongPassphrase, _) => Err(KeyError::WrongPassword),
        (Decoded::Public, _) => Err(KeyError::PublicKey),
        (Decoded::Certificate, _) => Err(KeyError::Certificate),
        (Decoded::Broken(reason, _), _) => Err(KeyError::NotAKey(reason)),
    }
}

fn info_of(key: &PrivateKey, locked: bool) -> Result<KeyInfo, KeyError> {
    let public = key.public_key();
    let bits = match public.key_data() {
        KeyData::Rsa(rsa) => rsa.key_size(),
        _ => match public.algorithm() {
            Algorithm::Ecdsa { curve } => match curve {
                EcdsaCurve::NistP256 => 256,
                EcdsaCurve::NistP384 => 384,
                EcdsaCurve::NistP521 => 521,
            },
            _ => 256,
        },
    };
    let mut bare = public.clone();
    bare.set_comment("");
    let public_key = bare
        .to_openssh()
        .map_err(|_| KeyError::NotAKey(t!("такой вид ключа не поддерживается")))?;
    Ok(KeyInfo {
        algorithm: public.algorithm().as_str().to_string(),
        bits,
        fingerprint: public.fingerprint(HashAlg::Sha256).to_string(),
        public_key,
        comment: String::from_utf8_lossy(public.comment().as_bytes())
            .trim()
            .to_string(),
        locked,
    })
}

/// What `text` holds, without keeping it.
pub fn inspect(text: &SecretText, password: Option<&SecretText>) -> Result<KeyInfo, KeyError> {
    let (key, locked) = open(text.expose(), password)?;
    info_of(&key, locked)
}

/// A kept key as it lies on the disk.
#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    key: KeptKey,
    /// Base64 of the sealed text of the key.
    sealed: String,
}

/// Ids come from `hosts.json`, which may be edited by hand, and name files.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn parse(bytes: &[u8], id: &str) -> Option<(KeptKey, Vec<u8>)> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut stored: Stored = serde_json::from_slice(bytes).ok()?;
    let sealed = BASE64.decode(stored.sealed.as_bytes()).ok()?;
    stored.key.public_key = checked_public_key(&stored.key)?;
    (stored.key.id == id && is_id(id) && !sealed.is_empty()).then_some((stored.key, sealed))
}

/// The file may be edited by hand and this line goes into a script on a server,
/// so it is used only as written anew from the key it parses to.
fn checked_public_key(key: &KeptKey) -> Option<String> {
    let mut public = PublicKey::from_openssh(&key.public_key).ok()?;
    let same = public.fingerprint(HashAlg::Sha256).to_string() == key.fingerprint;
    public.set_comment("");
    public.to_openssh().ok().filter(|_| same)
}

/// Two threads must not add the same key twice.
fn changing() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn store_error(error: anyhow::Error) -> KeyError {
    KeyError::Store(error_text(&error))
}

/// The keys of one data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptKeys {
    dir: PathBuf,
    sealer: Sealer,
}

impl KeptKeys {
    /// Touches neither the disk nor the Keychain yet.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join(DIR),
            sealer: Sealer::for_dir(data_dir),
        }
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// The public details of every key; nothing is unsealed.
    pub fn list(&self) -> Result<Listing, KeyError> {
        let failed = |error: io::Error| KeyError::Read(io_text(&error));
        let mut listing = Listing::default();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(listing),
            Err(error) => return Err(failed(error)),
        };
        for entry in entries {
            let path = entry.map_err(failed)?.path();
            let name = path.file_name().and_then(|name| name.to_str());
            let Some(id) = name.and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if id.contains(DAMAGED) {
                listing.damaged.push(path);
                continue;
            }
            match fs::read(&path) {
                Ok(bytes) => match parse(&bytes, id) {
                    Some((key, _)) => listing.keys.push(key),
                    None => {
                        let aside = self.dir.join(format!("{id}{DAMAGED}{}.json", new_id()));
                        match fs::rename(&path, &aside) {
                            Ok(()) => listing.damaged.push(aside),
                            Err(_) => listing.damaged.push(path),
                        }
                    }
                },
                // Deleted meanwhile.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => listing.damaged.push(path),
            }
        }
        listing
            .keys
            .sort_by_cached_key(|key| (key.name.to_lowercase(), key.id.clone()));
        listing.damaged.sort();
        Ok(listing)
    }

    /// The public details of one key and its sealed text.
    fn read(&self, id: &str) -> Result<(KeptKey, Vec<u8>), KeyError> {
        if !is_id(id) {
            return Err(KeyError::Gone);
        }
        match fs::read(self.file(id)) {
            Ok(bytes) => parse(&bytes, id).ok_or(KeyError::Damaged),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let aside = format!("{id}{DAMAGED}");
                let was_damaged = fs::read_dir(&self.dir).is_ok_and(|entries| {
                    entries
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with(&aside))
                });
                Err(match was_damaged {
                    true => KeyError::Damaged,
                    false => KeyError::Gone,
                })
            }
            Err(error) => Err(KeyError::Read(io_text(&error))),
        }
    }

    pub fn get(&self, id: &str) -> Result<KeptKey, KeyError> {
        Ok(self.read(id)?.0)
    }

    /// The text of a key as it was added.
    pub(crate) fn text(&self, id: &str) -> Result<(KeptKey, Zeroizing<String>), KeyError> {
        let (key, sealed) = self.read(id)?;
        let text = self
            .sealer
            .unseal(&sealed)
            .map_err(|error| KeyError::Unseal(io_text(&error)))?
            .ok_or(KeyError::Damaged)?;
        let text = Zeroizing::new(text);
        match std::str::from_utf8(&text) {
            Ok(text) => Ok((key, Zeroizing::new(text.to_string()))),
            Err(_) => Err(KeyError::Damaged),
        }
    }

    fn write(&self, key: &KeptKey, sealed: &[u8]) -> Result<(), KeyError> {
        let stored = Stored {
            key: key.clone(),
            sealed: BASE64.encode(sealed),
        };
        fs::create_dir_all(&self.dir).map_err(|error| KeyError::Write(io_text(&error)))?;
        crate::store::save(&self.file(&key.id), &stored)
            .map_err(|error| KeyError::Write(error_text(&error)))
    }

    /// Keeps the key in `text`. A locked one needs its `password`, which is
    /// saved in `remember` when that is given.
    pub fn add(
        &self,
        name: &str,
        text: &SecretText,
        password: Option<&SecretText>,
        remember: Option<&dyn Store>,
    ) -> Result<Added, KeyError> {
        let seal = |data: &[u8]| self.sealer.seal(data);
        self.add_sealed(name, text, password, remember, seal)
    }

    fn add_sealed(
        &self,
        name: &str,
        text: &SecretText,
        password: Option<&SecretText>,
        remember: Option<&dyn Store>,
        seal: impl FnOnce(&[u8]) -> io::Result<Vec<u8>>,
    ) -> Result<Added, KeyError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(KeyError::NoName);
        }
        let text = format::normalize(text.expose());
        let (private, locked) = open(&text, password)?;
        let info = info_of(&private, locked)?;
        let _changing = changing();
        let kept = self.list()?.keys;
        if let Some(key) = kept.into_iter().find(|k| k.fingerprint == info.fingerprint) {
            return Ok(Added {
                key,
                existing: true,
                password_not_saved: None,
            });
        }
        let key = KeptKey {
            id: format!("key-{}", new_id()),
            name: name.to_string(),
            algorithm: info.algorithm,
            bits: info.bits,
            public_key: info.public_key,
            fingerprint: info.fingerprint,
            locked,
        };
        // Without a seal this ends here, before anything is on the disk.
        let sealed = seal(text.as_bytes()).map_err(|error| KeyError::Seal(io_text(&error)))?;
        self.write(&key, &sealed)?;
        let password_not_saved = match (remember, password) {
            (Some(store), Some(password)) if locked => store
                .set(&key.id, Secret::Passphrase, password.expose())
                .err()
                .map(|error| error_text(&error)),
            _ => None,
        };
        Ok(Added {
            key,
            existing: false,
            password_not_saved,
        })
    }

    /// Makes a key and keeps it, in the format of OpenSSH. An RSA one takes a
    /// while.
    pub fn generate(
        &self,
        name: &str,
        kind: NewKind,
        password: Option<&SecretText>,
        remember: Option<&dyn Store>,
    ) -> Result<Added, KeyError> {
        let text = new_key(name, kind, password)?;
        self.add(name, &text, password, remember)
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<KeptKey, KeyError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(KeyError::NoName);
        }
        let _changing = changing();
        let (mut key, sealed) = self.read(id)?;
        key.name = name.to_string();
        self.write(&key, &sealed)?;
        Ok(key)
    }

    /// Deletes the key and its saved password. Hosts keep pointing at it and
    /// say that it is gone; see [`hosts_using`].
    pub fn delete(&self, id: &str, store: &dyn Store) -> Result<(), KeyError> {
        let _changing = changing();
        let key = self.get(id)?;
        // The password goes first: without its key nobody would find it.
        if key.locked {
            store.delete(id, Secret::Passphrase).map_err(store_error)?;
        }
        fs::remove_file(self.file(id)).map_err(|error| KeyError::Write(io_text(&error)))
    }

    /// Writes the text of the key to a new file for its owner alone.
    pub fn save_to(&self, id: &str, path: &Path) -> Result<(), KeyError> {
        let (_, text) = self.text(id)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path).map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => KeyError::Exists(path.to_path_buf()),
            _ => KeyError::Write(io_text(&error)),
        })?;
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        written.map_err(|error| {
            drop(file);
            let _ = fs::remove_file(path);
            KeyError::Write(io_text(&error))
        })
    }

    /// Whether the password of the key is saved. It is not read.
    pub fn password_saved(
        &self,
        id: &str,
        store: &dyn Store,
        wanted: &Wanted,
    ) -> Result<bool, KeyError> {
        store
            .has(id, Secret::Passphrase, wanted)
            .map_err(store_error)
    }

    /// Saves a password after it has opened the key.
    pub fn save_password(
        &self,
        id: &str,
        password: &SecretText,
        store: &dyn Store,
    ) -> Result<(), KeyError> {
        let (_, text) = self.text(id)?;
        open(&text, Some(password))?;
        store
            .set(id, Secret::Passphrase, password.expose())
            .map_err(store_error)
    }

    pub fn forget_password(&self, id: &str, store: &dyn Store) -> Result<(), KeyError> {
        store.delete(id, Secret::Passphrase).map_err(store_error)
    }
}

/// The text of a new key, not kept yet: a window that was closed meanwhile
/// drops it and nothing is left behind.
pub fn new_key(
    name: &str,
    kind: NewKind,
    password: Option<&SecretText>,
) -> Result<SecretText, KeyError> {
    if name.trim().is_empty() {
        return Err(KeyError::NoName);
    }
    new_key_text(name, kind, password).map_err(|_| KeyError::Generate)
}

fn new_key_text(
    name: &str,
    kind: NewKind,
    password: Option<&SecretText>,
) -> anyhow::Result<SecretText> {
    let mut rng = russh::keys::key::safe_rng();
    let mut key = match kind {
        NewKind::Ed25519 => PrivateKey::random(&mut rng, Algorithm::Ed25519)?,
        NewKind::Rsa4096 => {
            let pair = RsaKeypair::random(&mut rng, RSA_BITS)?;
            PrivateKey::new(KeypairData::Rsa(pair), "")?
        }
    };
    key.set_comment(comment(name));
    if let Some(password) = password.filter(|password| !password.expose().is_empty()) {
        key = key.encrypt(&mut rng, password.expose())?;
    }
    Ok(SecretText::from(key.to_openssh(LineEnding::LF)?.as_str()))
}

#[cfg(test)]
mod tests;
