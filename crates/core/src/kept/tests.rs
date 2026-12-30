use super::*;

fn key_text() -> SecretText {
    new_key_text("test", NewKind::Ed25519, None).unwrap()
}

#[test]
fn without_a_seal_nothing_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let keys = KeptKeys::new(dir.path());
    let refused = |_: &[u8]| Err(io::ErrorKind::PermissionDenied.into());
    let failed = keys.add_sealed("Work", &key_text(), None, None, refused);
    let Err(error @ KeyError::Seal(_)) = failed else {
        panic!("{failed:?}");
    };
    assert!(error.to_string().contains("нет доступа"), "{error}");
    assert!(!dir.path().join("keys").exists());
}

#[test]
fn a_name_can_say_nothing_to_a_shell() {
    assert_eq!(comment("  Рабочий ключ-2 a@b.c "), "Рабочий ключ-2 a@b.c");
    assert_eq!(comment("a\nb\r'$`\"\\;=,"), "a_b_________");
    assert_eq!(comment(&"x".repeat(500)).len(), 100);
}

/// The line goes into a shell script on a server, and the file may be edited.
#[test]
fn a_public_key_edited_by_hand_is_not_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let keys = KeptKeys::new(dir.path());
    let good = info_of(&open(key_text().expose(), None).unwrap().0, false).unwrap();
    let other = info_of(&open(key_text().expose(), None).unwrap().0, false).unwrap();
    let store = |id: &str, public_key: String| {
        let key = KeptKey {
            id: id.to_string(),
            name: id.to_string(),
            algorithm: good.algorithm.clone(),
            bits: good.bits,
            public_key,
            fingerprint: good.fingerprint.clone(),
            locked: false,
        };
        keys.write(&key, b"sealed").unwrap();
    };
    let line = &good.public_key;
    store("key-good", format!("{line} a'; rm -rf / #\nsecond"));
    store("key-quote", format!("{line}' >/tmp/x '"));
    store(
        "key-newline",
        format!("{}\nrm -rf /", &line[..line.len() / 2]),
    );
    store("key-swapped", other.public_key.clone());

    let listing = keys.list().unwrap();
    // A comment of any kind is dropped by writing the line anew.
    assert!(listing.keys.iter().all(|key| key.public_key == *line));
    for bad in ["key-quote", "key-newline", "key-swapped"] {
        assert!(listing.keys.iter().all(|key| key.id != bad), "{bad}");
        assert_eq!(keys.get(bad), Err(KeyError::Damaged), "{bad}");
    }
    assert_eq!(listing.damaged.len() + listing.keys.len(), 4);
}
