//! Server keys the user already trusts, in the OpenSSH `known_hosts` format.

use super::SshError;
use crate::text::io_text;
use data_encoding::BASE64;
use russh::keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Known,
    /// No key is recorded for this host.
    Unknown,
    /// Only keys of other algorithms are recorded, so nothing can be compared.
    OtherAlgorithm {
        known: Vec<String>,
    },
    /// A key of the same algorithm is recorded and it differs.
    Changed {
        line: usize,
    },
    /// The key is marked `@revoked`. It must never be trusted.
    Revoked {
        line: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Plain,
    Revoked,
    CertAuthority,
}

struct Entry {
    /// 1-based, counting every line of the file.
    line: usize,
    marker: Marker,
    hosts: String,
    key: PublicKey,
}

pub fn default_path() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".ssh").join("known_hosts"))
}

fn unreadable(path: &Path, error: &std::io::Error) -> SshError {
    SshError::KnownHosts(format!("{}: {}", path.display(), io_text(error)))
}

/// A missing file is empty. A file that cannot be read is an error: treating
/// it as empty would present every server as new. Broken lines are skipped.
fn read(path: &Path) -> Result<Vec<Entry>, SshError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unreadable(path, &error)),
    };
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        .enumerate()
        .filter_map(|(at, line)| parse_line(at + 1, line))
        .collect())
}

fn parse_line(line: usize, text: &str) -> Option<Entry> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('#') {
        return None;
    }
    let mut words = text.split_whitespace();
    let mut first = words.next()?;
    let marker = match first {
        "@revoked" => Marker::Revoked,
        "@cert-authority" => Marker::CertAuthority,
        other if other.starts_with('@') => return None,
        _ => Marker::Plain,
    };
    if marker != Marker::Plain {
        first = words.next()?;
    }
    let (algorithm, blob) = (words.next()?, words.next()?);
    let key = PublicKey::from_openssh(&format!("{algorithm} {blob}")).ok()?;
    Some(Entry {
        line,
        marker,
        hosts: first.to_string(),
        key,
    })
}

/// `*` matches any run of characters and `?` exactly one.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|skip| glob(rest, &text[skip..])),
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((byte, rest)) => text.first() == Some(byte) && glob(rest, &text[1..]),
    }
}

/// `|1|salt|hash`, where the hash is HMAC-SHA1 of the host name under the salt.
fn hashed_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('|').skip(2);
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (
        BASE64.decode(salt.as_bytes()),
        BASE64.decode(hash.as_bytes()),
    ) else {
        return false;
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
    ring::hmac::verify(&key, name.as_bytes(), &hash).is_ok()
}

/// A comma-separated list of patterns. A pattern starting with `!` that
/// matches rules the whole line out. `name` must be in lower case.
fn hosts_match(patterns: &str, name: &str) -> bool {
    let mut matched = false;
    for pattern in patterns.split(',') {
        if pattern.starts_with("|1|") {
            matched |= hashed_matches(pattern, name);
        } else if let Some(negated) = pattern.strip_prefix('!') {
            if glob(negated.to_lowercase().as_bytes(), name.as_bytes()) {
                return false;
            }
        } else {
            matched |= glob(pattern.to_lowercase().as_bytes(), name.as_bytes());
        }
    }
    matched
}

/// The name a host is recorded under: `host`, or `[host]:port` off port 22.
fn recorded_name(host: &str, port: u16) -> String {
    let host = host.to_lowercase();
    match port {
        22 => host,
        port => format!("[{host}]:{port}"),
    }
}

pub fn check(
    path: &Path,
    host: &str,
    port: u16,
    key: &PublicKey,
) -> Result<HostKeyStatus, SshError> {
    let entries = read(path)?;
    // A revoked key is refused whatever host it is listed for, and even when
    // another line records it as trusted.
    let revoked = entries
        .iter()
        .find(|entry| entry.marker == Marker::Revoked && entry.key.key_data() == key.key_data());
    if let Some(entry) = revoked {
        return Ok(HostKeyStatus::Revoked { line: entry.line });
    }

    let name = recorded_name(host, port);
    let recorded = |name: &str| -> Vec<&Entry> {
        entries
            .iter()
            .filter(|entry| entry.marker == Marker::Plain && hosts_match(&entry.hosts, name))
            .collect()
    };
    let exact = recorded(&name);
    let same_key = |entries: &[&Entry]| {
        entries
            .iter()
            .any(|entry| entry.key.key_data() == key.key_data())
    };
    if same_key(&exact) {
        return Ok(HostKeyStatus::Known);
    }
    if let Some(entry) = exact
        .iter()
        .find(|entry| entry.key.algorithm() == key.algorithm())
    {
        return Ok(HostKeyStatus::Changed { line: entry.line });
    }
    if !exact.is_empty() {
        let known = exact
            .iter()
            .map(|entry| entry.key.algorithm().as_str().to_string())
            .collect();
        return Ok(HostKeyStatus::OtherAlgorithm { known });
    }
    // Like OpenSSH: a host on an unusual port with nothing recorded for that
    // port is known if this very key is recorded for the bare host name.
    if port != 22 && same_key(&recorded(&host.to_lowercase())) {
        return Ok(HostKeyStatus::Known);
    }
    Ok(HostKeyStatus::Unknown)
}

/// What the server presented, checked. Certificates are refused: accepting
/// one needs its authority, validity and principals verified, which is not
/// done here, and trusting it blindly would defeat the whole check.
pub(crate) fn check_presented(
    path: &Path,
    host: &str,
    port: u16,
    presented: &PublicKeyOrCertificate,
) -> Result<(PublicKey, HostKeyStatus), SshError> {
    if presented.certificate().is_some() {
        return Err(SshError::HostCertificateUnsupported);
    }
    let key = presented.public_key();
    let status = check(path, host, port, &key)?;
    Ok((key, status))
}

/// Algorithms recorded for the host. Asking the server for these first makes
/// it present the key that can actually be compared.
pub fn known_algorithms(path: &Path, host: &str, port: u16) -> Vec<Algorithm> {
    let name = recorded_name(host, port);
    read(path)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry.marker == Marker::Plain && hosts_match(&entry.hosts, &name))
        .map(|entry| entry.key.algorithm())
        .collect()
}

/// Appends the key, creating the file and its folder when needed.
pub fn learn(path: &Path, host: &str, port: u16, key: &PublicKey) -> Result<(), SshError> {
    let failed = |error: std::io::Error| unreadable(path, &error);
    let key = key
        .to_openssh()
        .map_err(|_| SshError::KnownHosts(t!("ключ сервера не удалось записать").into()))?;
    let name = recorded_name(host, port);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let existing = std::fs::read(path).unwrap_or_default();
    let gap = match existing.last() {
        Some(b'\n') | None => "",
        Some(_) => "\n",
    };
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .map_err(failed)?;
    file.write_all(format!("{gap}{name} {key}\n").as_bytes())
        .map_err(failed)
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::certificate::{Builder, CertType};

    fn new_key() -> PublicKey {
        let key =
            PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).unwrap();
        key.public_key().clone()
    }

    fn line(key: &PublicKey) -> String {
        key.to_openssh().unwrap()
    }

    /// Writes a known_hosts file and returns its folder (to keep it alive) and path.
    fn file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn patterns_lists_ports_and_case() {
        let (key, other) = (new_key(), new_key());
        let text = format!(
            "# a comment\n\n*.example.com,!bad.example.com {k}\nweb-?.lan,10.0.0.5 {k}\n[Gate.Example.org]:2222 {k}\n",
            k = line(&key)
        );
        let (_dir, path) = file(&text);
        let status = |host: &str, port: u16| check(&path, host, port, &key).unwrap();

        assert_eq!(status("db.example.com", 22), HostKeyStatus::Known);
        assert_eq!(status("DB.Example.COM", 22), HostKeyStatus::Known);
        assert_eq!(status("bad.example.com", 22), HostKeyStatus::Unknown);
        assert_eq!(status("example.com", 22), HostKeyStatus::Unknown);
        assert_eq!(status("web-1.lan", 22), HostKeyStatus::Known);
        assert_eq!(status("web-10.lan", 22), HostKeyStatus::Unknown);
        assert_eq!(status("10.0.0.5", 22), HostKeyStatus::Known);
        assert_eq!(status("gate.example.org", 2222), HostKeyStatus::Known);
        assert_eq!(status("gate.example.org", 22), HostKeyStatus::Unknown);
        assert_eq!(status("gate.example.org", 2200), HostKeyStatus::Unknown);
        // Nothing recorded for the port: the bare name's key counts, as in OpenSSH.
        assert_eq!(status("10.0.0.5", 2222), HostKeyStatus::Known);

        // Another key for a recorded name is a change, reported with its real line.
        assert_eq!(
            check(&path, "web-1.lan", 22, &other).unwrap(),
            HostKeyStatus::Changed { line: 4 }
        );
        assert_eq!(
            check(&path, "10.0.0.5", 2222, &other).unwrap(),
            HostKeyStatus::Unknown
        );
        assert_eq!(
            known_algorithms(&path, "DB.example.com", 22),
            [Algorithm::Ed25519]
        );
        assert!(known_algorithms(&path, "bad.example.com", 22).is_empty());
    }

    #[test]
    fn hashed_names_match() {
        let key = new_key();
        let salt = b"0123456789abcdefghij";
        let hmac_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, salt);
        let hash =
            |name: &str| BASE64.encode(ring::hmac::sign(&hmac_key, name.as_bytes()).as_ref());
        let salt = BASE64.encode(salt);
        let text = format!(
            "|1|{salt}|{} {k}\n|1|{salt}|{} {k}\n",
            hash("example.com"),
            hash("[example.net]:2200"),
            k = line(&key)
        );
        let (_dir, path) = file(&text);
        assert_eq!(
            check(&path, "Example.com", 22, &key).unwrap(),
            HostKeyStatus::Known
        );
        assert_eq!(
            check(&path, "example.org", 22, &key).unwrap(),
            HostKeyStatus::Unknown
        );
        assert_eq!(
            check(&path, "example.net", 2200, &key).unwrap(),
            HostKeyStatus::Known
        );
        assert_eq!(
            check(&path, "example.net", 22, &key).unwrap(),
            HostKeyStatus::Unknown
        );
        assert_eq!(
            check(&path, "example.com", 22, &new_key()).unwrap(),
            HostKeyStatus::Changed { line: 1 }
        );
    }

    #[test]
    fn hashed_name_from_openssh_matches() {
        // The line from russh's own test, produced by OpenSSH for example.com.
        let text = "|1|O33ESRMWPVkMYIwJ1Uw+n877jTo=|nuuC5vEqXlEZ/8BXQR7m619W6Ak= ssh-ed25519 \
                    AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF\n";
        let (_dir, path) = file(text);
        let key = PublicKey::from_openssh(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF",
        )
        .unwrap();
        assert_eq!(
            check(&path, "example.com", 22, &key).unwrap(),
            HostKeyStatus::Known
        );
    }

    #[test]
    fn revoked_key_is_never_known_or_new() {
        let (key, other) = (new_key(), new_key());
        // Revoked for another name, and also recorded as trusted for this host.
        let text = format!("web.lan {k}\n@revoked old.lan {k}\n", k = line(&key));
        let (_dir, path) = file(&text);
        assert_eq!(
            check(&path, "web.lan", 22, &key).unwrap(),
            HostKeyStatus::Revoked { line: 2 }
        );
        assert_eq!(
            check(&path, "new.lan", 22, &key).unwrap(),
            HostKeyStatus::Revoked { line: 2 }
        );
        assert_eq!(
            check(&path, "new.lan", 22, &other).unwrap(),
            HostKeyStatus::Unknown
        );
        // A revoked line is not a recorded key to compare with.
        let (_dir, path) = file(&format!("@revoked * {}\n", line(&key)));
        assert_eq!(
            check(&path, "web.lan", 22, &other).unwrap(),
            HostKeyStatus::Unknown
        );
        assert!(known_algorithms(&path, "web.lan", 22).is_empty());
    }

    #[test]
    fn authority_line_is_not_a_host_key() {
        let authority = new_key();
        let (_dir, path) = file(&format!("@cert-authority * {}\n", line(&authority)));
        // A server showing the authority's key as its own is simply unknown.
        assert_eq!(
            check(&path, "web.lan", 22, &authority).unwrap(),
            HostKeyStatus::Unknown
        );
        assert_eq!(
            check(&path, "web.lan", 22, &new_key()).unwrap(),
            HostKeyStatus::Unknown
        );
    }

    #[test]
    fn server_certificate_is_refused_not_trusted() {
        let rng = &mut russh::keys::key::safe_rng();
        let authority = PrivateKey::random(rng, Algorithm::Ed25519).unwrap();
        let host_key = new_key();
        let mut builder =
            Builder::new_with_random_nonce(rng, host_key.key_data().clone(), 0, u64::MAX - 1)
                .unwrap();
        builder.cert_type(CertType::Host).unwrap();
        builder.valid_principal("web.lan").unwrap();
        let certificate = builder.sign(&authority).unwrap();

        // Even with the authority recorded and the host's own key trusted.
        let text = format!(
            "@cert-authority * {}\nweb.lan {}\n",
            line(authority.public_key()),
            line(&host_key)
        );
        let (_dir, path) = file(&text);
        let refused = check_presented(&path, "web.lan", 22, &certificate.into());
        assert_eq!(refused.unwrap_err(), SshError::HostCertificateUnsupported);
        let plain = check_presented(&path, "web.lan", 22, &host_key.clone().into()).unwrap();
        assert_eq!(plain, (host_key, HostKeyStatus::Known));
    }

    #[test]
    fn unreadable_file_is_an_error_and_broken_lines_are_skipped() {
        let key = new_key();
        // A folder in place of the file: it exists and cannot be read.
        let dir = tempfile::tempdir().unwrap();
        let error = check(dir.path(), "web.lan", 22, &key).unwrap_err();
        assert!(matches!(error, SshError::KnownHosts(_)), "{error:?}");
        assert!(error.to_string().contains("known_hosts"), "{error}");
        // A missing file just means nothing is recorded.
        let missing = dir.path().join("absent");
        assert_eq!(
            check(&missing, "web.lan", 22, &key).unwrap(),
            HostKeyStatus::Unknown
        );

        let text = format!(
            "web.lan ssh-ed25519 not-base64!\nweb.lan\n@unknown web.lan {k}\n\u{feff}junk\nweb.lan {k} a comment\n",
            k = line(&key)
        );
        let (_dir, path) = file(&text);
        assert_eq!(
            check(&path, "web.lan", 22, &key).unwrap(),
            HostKeyStatus::Known
        );
        assert_eq!(
            check(&path, "web.lan", 22, &new_key()).unwrap(),
            HostKeyStatus::Changed { line: 5 }
        );
    }

    #[test]
    fn learn_appends_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("known_hosts");
        let (first, second) = (new_key(), new_key());
        learn(&path, "Web.lan", 22, &first).unwrap();
        std::fs::write(&path, std::fs::read_to_string(&path).unwrap().trim_end()).unwrap();
        learn(&path, "web.lan", 2222, &second).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!(
                "web.lan {}\n[web.lan]:2222 {}\n",
                line(&first),
                line(&second)
            )
        );
        assert_eq!(
            check(&path, "web.lan", 2222, &second).unwrap(),
            HostKeyStatus::Known
        );
    }
}
