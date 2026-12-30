//! Finds what looks like a password, a token or a key in a piece of terminal
//! output. It is a guess: something may be missed, so the person still sees the
//! text before it goes anywhere.

use regex::{Captures, Regex};
use std::{ops::Range, sync::LazyLock};

/// Stands where a secret was.
pub const HIDDEN: &str = mark!("скрыто");

/// A value, in quotes or up to the next space.
const VALUE: &str = r#"(?:"(?P<a>(?:\\.|[^"\\\n])+)"|'(?P<b>[^'\n]+)'|(?P<c>\S+))"#;

/// The named groups are what gets hidden, everything around stays.
static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let name = not_text!(
        "password|passwd|passphrase|pwd|secret|token|api[_-]?key|access[_-]?key|\
                private[_-]?key|credential|[_-]pass|пароль"
    );
    [
        // Private keys, also with one end outside the text.
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?P<a>.+?)(?:-----END |\z)".into(),
        r"\A(?P<a>[A-Za-z0-9+/=\s]+)-----END [A-Z0-9 ]*PRIVATE KEY".into(),
        r"(?i)\b(?:authorization|cookie|x-api-key)[ \t]*:[ \t]*(?P<a>[^\n'\x22]+)".into(),
        format!(r#"(?i)(?P<name>[\w.-]*(?:{name})[\w.-]*)["']?[ \t]*(?:=>|:=|=|:)[ \t]*{VALUE}"#),
        format!(r"(?i)(?:^|\s)--?[\w-]*(?:{name})[\w-]*[ \t]+{VALUE}"),
        format!(r"(?i)\b(?:requirepass|masterauth|identified[ \t]+by)[ \t]+{VALUE}"),
        format!(r"(?i)\blogin\s+\S+\s+password\s+{VALUE}"),
        // Programs that take a password in a short option.
        format!(r"\b(?:mysql\w*|mariadb[\w-]*)[ \t](?:[^\n|;]*?[ \t])?-p{VALUE}"),
        format!(r"\bsshpass[ \t]+-p[ \t]*{VALUE}"),
        format!(r"\bredis-cli[ \t](?:[^\n|;]*?[ \t])?-a[ \t]*{VALUE}"),
        r#"\bcurl[ \t](?:[^\n|;]*?[ \t])?(?:-u|--user)[ \t=]*["']?[^\s:"']+:(?P<a>[^\s"']+)"#
            .into(),
        r#"\becho[ \t]+["']?[^\s:"']+:(?P<a>[^\n|]+?)["']?[ \t]*\|[^\n]*\bchpasswd"#.into(),
        // Addresses with a password or a token inside.
        r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/:@]*:(?P<a>[^\s/]+)@".into(),
        r"(?i)\b[a-z][a-z0-9+.-]*://(?P<a>[^\s/:@]{20,})@".into(),
        r"(?i)\bbearer[ \t]+(?P<a>[\w.~+/=-]{16,})".into(),
        // Tokens known by their look.
        r"\b(?P<a>gh[a-z]_[A-Za-z0-9]{20,}|github_pat_\w{20,}|glpat-[\w-]{16,}|sk-[\w-]{16,}|[sr]k_(?:live|test)_\w{16,}|xox[a-z]-[\w-]{10,}|(?:AKIA|ASIA)[A-Z0-9]{16}|AIza[\w-]{30,}|npm_[A-Za-z0-9]{30,}|eyJ[\w-]{8,}\.[\w-]+(?:\.[\w-]*)?|\d{8,10}:[A-Za-z0-9_-]{35})".into(),
        // Hashes of passwords.
        r"(?P<a>\$(?:1|2[abxy]?|5|6|y|argon2\w*)\$[^\s:]{8,})".into(),
    ]
    .iter()
    .map(|rule: &String| Regex::new(rule).expect("a rule is a valid expression"))
    .collect()
});

/// Values after a telling name that give nothing away.
fn harmless(found: &Captures, value: &str) -> bool {
    const WORDS: [&str; 10] = [
        "yes",
        "no",
        "true",
        "false",
        "null",
        "none",
        "on",
        "off",
        "nil",
        "undefined",
    ];
    let name = found.name("name").map_or("", |name| name.as_str());
    let bare = value.trim_matches(|c: char| c.is_ascii_punctuation());
    let reference = value.strip_prefix("${").and_then(|v| v.strip_suffix('}'));
    // The current folder of a shell.
    matches!(name, "PWD" | "OLDPWD")
        // Nothing but signs may well be a password, except a mask.
        || value.chars().all(|c| c == '*')
        || WORDS.iter().any(|word| bare.eq_ignore_ascii_case(word))
        || reference.is_some_and(|v| v.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// The text with every secret replaced, and where the replacements are.
pub fn hide(text: &str) -> (String, Vec<Range<usize>>) {
    let mut found: Vec<Range<usize>> = Vec::new();
    for rule in RULES.iter() {
        for captures in rule.captures_iter(text) {
            let value = ["a", "b", "c"].iter().find_map(|name| captures.name(name));
            if let Some(value) = value.filter(|value| !harmless(&captures, value.as_str())) {
                found.push(value.range());
            }
        }
    }
    found.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(text.len());
    let mut places: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    for range in found {
        if range.start >= at {
            out.push_str(&text[at..range.start]);
            let start = out.len();
            out.push_str(boxfish_lang::get(HIDDEN));
            places.push(start..out.len());
        }
        // One that begins inside another only makes it longer.
        at = at.max(range.end);
    }
    out.push_str(&text[at..]);
    (out, places)
}

#[cfg(test)]
mod tests {
    use super::{HIDDEN, hide};

    #[test]
    fn secrets_do_not_stay() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";
        for (text, secret) in [
            ("DB_PASSWORD=hun;ter2,x", "hun;ter2,x"),
            ("export DB_PASS='hun ter2'", "hun ter2"),
            (r#"{"apiKey": "hun\"ter2", "a": 1}"#, r#"hun\"ter2"#),
            ("'password' => 'hunter2',", "hunter2"),
            ("Пароль: hunter2", "hunter2"),
            ("password=\"hunter2", "hunter2"),
            ("tool --token hunter2 run", "hunter2"),
            ("tool --password=hunter2 run", "hunter2"),
            ("mysql -u root -phunter2 shop", "hunter2"),
            ("mysqldump -phunter2 shop", "hunter2"),
            ("sshpass -p hunter2 ssh x", "hunter2"),
            ("redis-cli -h db -a hunter2 ping", "hunter2"),
            ("requirepass hunter2", "hunter2"),
            ("CREATE USER a IDENTIFIED BY 'hunter2';", "hunter2"),
            ("curl -s -u admin:hunter2 http://a", "hunter2"),
            ("echo 'bob:hunter2' | sudo chpasswd", "hunter2"),
            ("postgres://app:hun@ter2@db:5432/shop", "hun@ter2"),
            ("redis://:hunter2@cache", "hunter2"),
            ("Authorization: Basic aHVudGVyMg==", "aHVudGVyMg=="),
            ("machine a login b password hunter2", "hunter2"),
            (&format!("see {token}."), &token),
            (&format!("got {jwt}"), jwt),
            ("bob:$6$salt$0123456789abcdef:19000:0", "0123456789abcdef"),
        ] {
            let (shown, places) = hide(text);
            assert!(!shown.contains(secret), "{text} -> {shown}");
            assert_eq!(places.len(), 1, "{text} -> {shown}");
            assert_eq!(&shown[places[0].clone()], HIDDEN);
        }
    }

    #[test]
    fn a_private_key_goes_whole_even_when_cut() {
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3Bl\nbnNz\n-----END OPENSSH PRIVATE KEY-----\nok";
        let (shown, places) = hide(key);
        assert_eq!(places.len(), 1);
        assert!(!shown.contains("b3Bl") && !shown.contains("bnNz") && shown.ends_with("\nok"));
        assert!(!hide(&key[..45]).0.contains("b3Bl"));
        assert!(!hide(&key[41..]).0.contains("bnNz"));
    }

    #[test]
    fn ordinary_output_stays_as_it_is() {
        for text in [
            "Access denied for user 'app'@'localhost' (using password: YES)",
            "Failed password for root from 10.0.0.1 port 22 ssh2",
            "PWD=/var/www",
            "PasswordAuthentication: no",
            "password: ${DB_PASSWORD}",
            "password: ********",
            "mysql -P 3306 -u root -p",
            "https://example.com:8443/a?mail=a@b.c",
            "password:\nnext line",
            "drwxr-xr-x 2 root root 4096 Jan  1 10:00 etc",
        ] {
            assert_eq!(hide(text), (text.to_string(), vec![]));
        }
    }

    #[test]
    fn places_follow_the_new_text() {
        let (shown, places) = hide("a: я\ntoken=one x\nsecret=two");
        assert_eq!(shown, "a: я\ntoken=скрыто x\nsecret=скрыто");
        assert_eq!(places.len(), 2);
        assert!(places.iter().all(|place| &shown[place.clone()] == HIDDEN));
    }
}
