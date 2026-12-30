//! Reading a private key from its text: every format Boxfish takes, from a
//! file on disk and from a kept copy alike.

use crate::ssh::SecretText;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use data_encoding::{BASE64, BASE64_MIME, HEXLOWER_PERMISSIVE};
use russh::keys::{self, Algorithm, PrivateKey};
use zeroize::Zeroizing;

/// What the text of a key file turned out to be.
pub(crate) enum Decoded {
    Key(Box<PrivateKey>),
    /// It is locked and no password was given.
    Encrypted,
    WrongPassphrase,
    /// The other half of a pair.
    Public,
    Certificate,
    /// The reason to show and the original text.
    Broken(&'static str, String),
}

const UNSUPPORTED_PEM: &str = mark!(
    "формат не поддерживается. Пересохрани копию ключа в формате \
     OpenSSH: ssh-keygen -p -f <копия ключа> (команда переписывает файл, поэтому делай это с \
     копией)"
);

/// Line ends become `\n`, a byte order mark, indents, trailing blanks and
/// empty lines around the key go, and the last line ends. Empty lines inside
/// stay: a PEM file needs the one after its headers.
pub(crate) fn normalize(text: &str) -> Zeroizing<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    let mut out = Zeroizing::new(String::with_capacity(text.len() + 1));
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        // The last piece has no `\n` of its own to share with a `\r`.
        let line = match lines.peek() {
            Some(_) => line.strip_suffix('\r').unwrap_or(line),
            None => line,
        };
        // Old Macs ended a line with `\r` alone.
        for line in line.split('\r') {
            let line = line.trim_start();
            // The checksum of a PPK covers its comment to the last blank.
            out.push_str(match line.starts_with("Comment:") {
                true => line,
                false => line.trim_end(),
            });
            out.push('\n');
        }
    }
    out
}

fn is_certificate(text: &str) -> bool {
    text.starts_with("-----BEGIN CERTIFICATE-----")
        || text
            .split_whitespace()
            .next()
            .is_some_and(|first| first.ends_with("-cert-v01@openssh.com"))
}

fn is_public(text: &str) -> bool {
    let begins = [
        "ssh-rsa ",
        "ssh-ed25519 ",
        "ssh-dss ",
        "ecdsa-sha2-",
        "sk-ssh-",
        "sk-ecdsa-",
        "---- BEGIN SSH2 PUBLIC KEY ----",
        "-----BEGIN PUBLIC KEY-----",
        "-----BEGIN RSA PUBLIC KEY-----",
    ];
    begins.iter().any(|start| text.starts_with(start))
}

fn ppk_is_encrypted(text: &str) -> bool {
    text.starts_with("PuTTY-User-Key-File-")
        && text
            .lines()
            .find_map(|line| line.strip_prefix("Encryption:"))
            .is_some_and(|value| value.trim() != "none")
}

/// `text` is as [`normalize`] leaves it.
fn decode_normal(text: &str, passphrase: Option<&str>) -> Decoded {
    if is_certificate(text) {
        return Decoded::Certificate;
    }
    if is_public(text) {
        return Decoded::Public;
    }
    let begin = text.lines().find(|line| line.starts_with("-----BEGIN "));
    // PKCS#1 and SEC1 name their cipher in a header line.
    if let Some(begin) = begin
        && let Some(cipher) = text.lines().find_map(|line| line.strip_prefix("DEK-Info:"))
    {
        return decode_pem(text, begin, cipher.trim(), passphrase);
    }
    let locked = begin == Some("-----BEGIN ENCRYPTED PRIVATE KEY-----") || ppk_is_encrypted(text);
    // Without a password russh reports some of these as damaged.
    if passphrase.is_none() && locked {
        return Decoded::Encrypted;
    }
    match keys::decode_secret_key(text, passphrase) {
        Ok(key) => Decoded::Key(Box::new(key)),
        Err(keys::Error::KeyIsEncrypted) => Decoded::Encrypted,
        // With a passphrase given, a failure to decode means it did not fit.
        Err(_) if passphrase.is_some() => Decoded::WrongPassphrase,
        Err(error) => {
            let reason = match &error {
                keys::Error::CouldNotReadKey => t!("формат не распознан"),
                keys::Error::UnsupportedKeyType { .. } | keys::Error::UnknownAlgorithm(_) => {
                    t!("такой вид ключа не поддерживается")
                }
                _ => t!("файл повреждён или это не закрытый ключ"),
            };
            Decoded::Broken(reason, error.to_string())
        }
    }
}

pub(crate) fn decode(text: &str, passphrase: Option<&SecretText>) -> Decoded {
    decode_normal(&normalize(text), passphrase.map(SecretText::expose))
}

/// Whether Boxfish can sign in with a key of this kind.
pub(crate) fn can_sign(key: &PrivateKey) -> bool {
    matches!(
        key.algorithm(),
        Algorithm::Ed25519 | Algorithm::Rsa { .. } | Algorithm::Ecdsa { .. }
    )
}

#[derive(Clone, Copy)]
enum PemCipher {
    Aes128,
    Aes192,
    Aes256,
    Des3,
}

impl PemCipher {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "AES-128-CBC" => Self::Aes128,
            "AES-192-CBC" => Self::Aes192,
            "AES-256-CBC" => Self::Aes256,
            "DES-EDE3-CBC" => Self::Des3,
            _ => return None,
        })
    }

    fn key_len(self) -> usize {
        match self {
            Self::Aes128 => 16,
            Self::Aes192 | Self::Des3 => 24,
            Self::Aes256 => 32,
        }
    }

    fn block_len(self) -> usize {
        match self {
            Self::Des3 => 8,
            _ => 16,
        }
    }

    /// The length of what was inside, or `None` when the padding is wrong.
    fn decrypt(self, key: &[u8], iv: &[u8], data: &mut [u8]) -> Option<usize> {
        macro_rules! with {
            ($cipher:ty) => {
                cbc::Decryptor::<$cipher>::new_from_slices(key, iv)
                    .ok()?
                    .decrypt_padded::<Pkcs7>(data)
                    .ok()
                    .map(<[u8]>::len)
            };
        }
        match self {
            Self::Aes128 => with!(aes::Aes128),
            Self::Aes192 => with!(aes::Aes192),
            Self::Aes256 => with!(aes::Aes256),
            Self::Des3 => with!(des::TdesEde3),
        }
    }
}

/// The key derivation of OpenSSL's old PEM files: MD5 over the last digest,
/// the password and the first eight bytes of the IV, until there is enough.
fn pem_key(password: &str, iv: &[u8], len: usize) -> Zeroizing<Vec<u8>> {
    let mut key = Zeroizing::new(Vec::with_capacity(len + 16));
    let mut last: Option<[u8; 16]> = None;
    while key.len() < len {
        let mut hash = md5::Context::new();
        if let Some(last) = last {
            hash.consume(last);
        }
        hash.consume(password.as_bytes());
        hash.consume(&iv[..8]);
        let digest = hash.finalize().0;
        key.extend_from_slice(&digest);
        last = Some(digest);
    }
    key.truncate(len);
    key
}

fn decode_pem(text: &str, begin: &str, info: &str, passphrase: Option<&str>) -> Decoded {
    let unsupported = || {
        Decoded::Broken(
            boxfish_lang::get(UNSUPPORTED_PEM),
            "encrypted PEM with an unsupported cipher or key type".into(),
        )
    };
    let damaged =
        |why: &str| Decoded::Broken(t!("файл повреждён или это не закрытый ключ"), why.into());
    let kind = match begin {
        "-----BEGIN RSA PRIVATE KEY-----" => "RSA",
        "-----BEGIN EC PRIVATE KEY-----" => "EC",
        _ => return unsupported(),
    };
    let Some((cipher, iv)) = info.split_once(',') else {
        return damaged("DEK-Info without an IV");
    };
    let Some(cipher) = PemCipher::named(cipher.trim()) else {
        return unsupported();
    };
    let iv = HEXLOWER_PERMISSIVE.decode(iv.trim().as_bytes());
    let Some(iv) = iv.ok().filter(|iv| iv.len() == cipher.block_len()) else {
        return damaged("DEK-Info with a bad IV");
    };
    let body: String = text
        .lines()
        .skip_while(|line| *line != begin)
        .skip(1)
        .take_while(|line| !line.starts_with("-----END "))
        .filter(|line| !line.contains(':'))
        .collect();
    let data = BASE64.decode(body.as_bytes()).ok();
    let Some(data) = data.filter(|d| !d.is_empty() && d.len() % cipher.block_len() == 0) else {
        return damaged("bad body of an encrypted PEM");
    };
    let Some(password) = passphrase else {
        return Decoded::Encrypted;
    };
    let mut data = Zeroizing::new(data);
    let key = pem_key(password, &iv, cipher.key_len());
    let Some(len) = cipher.decrypt(&key, &iv, &mut data) else {
        return Decoded::WrongPassphrase;
    };
    // One wrong password in a few hundred gets past the padding, so only a
    // key that decodes counts.
    let mut plain = Zeroizing::new(format!("-----BEGIN {kind} PRIVATE KEY-----\n"));
    plain.push_str(&Zeroizing::new(BASE64_MIME.encode(&data[..len])));
    plain.push_str(&format!("\n-----END {kind} PRIVATE KEY-----\n"));
    match keys::decode_secret_key(&plain, None) {
        Ok(key) => Decoded::Key(Box::new(key)),
        Err(_) => Decoded::WrongPassphrase,
    }
}
