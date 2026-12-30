//! Reads hosts from an OpenSSH client config. The file is never written.

use crate::model::{Host, parse_port};
use std::path::{Path, PathBuf};

pub fn default_path() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".ssh").join("config"))
}

/// Splits `Keyword value`, `Keyword=value` and `Keyword "quoted value"`.
fn split_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let value = line[end..].trim_start();
    let value = value.strip_prefix('=').unwrap_or(value).trim();
    Some((line[..end].to_ascii_lowercase(), value.to_string()))
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

/// OpenSSH pattern matching: `*`, `?`, and `!` to exclude.
fn pattern_list_matches(patterns: &str, name: &str) -> bool {
    let mut matched = false;
    for pattern in patterns.split_whitespace().map(unquote) {
        if let Some(negated) = pattern.strip_prefix('!') {
            if glob(negated.as_bytes(), name.as_bytes()) {
                return false;
            }
        } else if glob(pattern.as_bytes(), name.as_bytes()) {
            matched = true;
        }
    }
    matched
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|skip| glob(rest, &text[skip..])),
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((c, rest)) => {
            text.first().is_some_and(|t| t.eq_ignore_ascii_case(c)) && glob(rest, &text[1..])
        }
    }
}

enum Block {
    Global,
    Host(String),
    /// `Match` depends on the running connection, so it is not applied.
    Skipped,
}

pub fn parse(text: &str, home: &Path) -> Vec<Host> {
    let mut blocks: Vec<(Block, Vec<(String, String)>)> = vec![(Block::Global, Vec::new())];
    for (key, value) in text.lines().filter_map(split_line) {
        match key.as_str() {
            "host" => blocks.push((Block::Host(value), Vec::new())),
            "match" => blocks.push((Block::Skipped, Vec::new())),
            _ => blocks.last_mut().unwrap().1.push((key, value)),
        }
    }

    let mut names: Vec<&str> = Vec::new();
    for (block, _) in &blocks {
        if let Block::Host(patterns) = block {
            for name in patterns.split_whitespace().map(unquote) {
                let is_pattern = name.contains(['*', '?']) || name.starts_with('!');
                if !is_pattern && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }

    names
        .into_iter()
        .map(|name| {
            // OpenSSH uses the first value it finds for each keyword.
            let first = |wanted: &str| {
                blocks
                    .iter()
                    .filter(|(block, _)| match block {
                        Block::Global => true,
                        Block::Host(patterns) => pattern_list_matches(patterns, name),
                        Block::Skipped => false,
                    })
                    .flat_map(|(_, options)| options)
                    .find(|(key, _)| key == wanted)
                    .map(|(_, value)| unquote(value).to_string())
            };
            let address = first("hostname")
                .map(|value| value.replace("%h", name))
                .unwrap_or_else(|| name.to_string());
            let mut host = Host::new(name, address);
            host.user = first("user").unwrap_or_default();
            host.port = first("port").and_then(|p| parse_port(&p)).unwrap_or(22);
            host.key_path = first("identityfile")
                .map(|path| expand_home(&path, home))
                .unwrap_or_default();
            host
        })
        .collect()
}

pub fn expand_home(path: &str, home: &Path) -> String {
    match path
        .strip_prefix("~/")
        .or_else(|| path.strip_prefix("~\\"))
        .or_else(|| path.strip_prefix("%d/"))
    {
        Some(rest) => rest
            .split(['/', '\\'])
            .fold(home.to_path_buf(), |path, part| path.join(part))
            .to_string_lossy()
            .into_owned(),
        None => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_hosts_with_openssh_precedence() {
        let text = r#"
# comment
Host web db
  HostName %h.example
  User deploy
Host db
  User ignored
  Port 2222
host=quoted
  HostName = "10.0.0.5"
  IdentityFile "~/.ssh/my key"
Match host web
  Port 9
Host * !quoted
  User root
  Port 2200
"#;
        let home = Path::new("home");
        let hosts = parse(text, home);
        let short: Vec<_> = hosts
            .iter()
            .map(|h| (h.name.as_str(), h.target()))
            .collect();
        assert_eq!(
            short,
            [
                ("web", "deploy@web.example:2200".to_string()),
                ("db", "deploy@db.example:2222".to_string()),
                ("quoted", "10.0.0.5".to_string()),
            ]
        );
        assert_eq!(
            hosts[2].key_path,
            home.join(".ssh").join("my key").to_string_lossy()
        );
        assert_eq!(hosts[0].key_path, "");
    }

    #[test]
    fn empty_and_broken_files_give_no_hosts() {
        assert!(parse("", Path::new("")).is_empty());
        assert!(parse("garbage\n\u{0}\nHost\n", Path::new("")).is_empty());
    }
}
