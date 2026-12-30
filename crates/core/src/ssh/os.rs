//! Recognising the server's system from what one command prints.

use crate::model::OsInfo;

const SYNOLOGY_MARK: &str = "BOXFISH_SYNOLOGY";
const UNAME_MARK: &str = "BOXFISH_UNAME";

/// Prints `/etc/os-release`; on Synology DSM, which has none, its version
/// file; otherwise the kernel name.
pub(crate) const PROBE: &str = "cat /etc/os-release 2>/dev/null \
    || { test -f /etc.defaults/VERSION && echo BOXFISH_SYNOLOGY && cat /etc.defaults/VERSION; } \
    || { echo BOXFISH_UNAME; uname -sr; }";

fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        let value = value.trim();
        let unquoted = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        Some((key.trim(), unquoted))
    })
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    fields(text)
        .find(|(name, value)| *name == key && !value.is_empty())
        .map(|(_, value)| value)
}

/// Parses the output of the probe command. `None` when nothing is recognised.
pub fn parse_os(output: &str) -> Option<OsInfo> {
    let output = output.trim();
    if let Some(version) = output.strip_prefix(SYNOLOGY_MARK) {
        let name = match field(version, "productversion") {
            Some(number) => format!("Synology DSM {number}"),
            None => "Synology DSM".to_string(),
        };
        return Some(OsInfo {
            id: "synology".into(),
            name,
        });
    }
    if let Some(uname) = output.strip_prefix(UNAME_MARK) {
        let name = uname.trim();
        let id = name.split_whitespace().next()?.to_lowercase();
        return Some(OsInfo {
            id,
            name: name.to_string(),
        });
    }
    let id = field(output, "ID")?.to_lowercase();
    let name = field(output, "PRETTY_NAME")
        .or_else(|| field(output, "NAME"))
        .unwrap_or(&id)
        .to_string();
    Some(OsInfo { id, name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(id: &str, name: &str) -> Option<OsInfo> {
        Some(OsInfo {
            id: id.into(),
            name: name.into(),
        })
    }

    #[test]
    fn os_release_is_parsed() {
        let ubuntu =
            "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\nNAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n";
        assert_eq!(parse_os(ubuntu), os("ubuntu", "Ubuntu 24.04 LTS"));
        assert_eq!(
            parse_os("NAME='Alpine Linux'\nID=alpine\n"),
            os("alpine", "Alpine Linux")
        );
        assert_eq!(parse_os("ID=\"Arch\"\r\n"), os("arch", "arch"));
    }

    #[test]
    fn synology_and_missing_file_are_recognised() {
        let dsm =
            "BOXFISH_SYNOLOGY\nmajorversion=\"7\"\nproductversion=\"7.2.1\"\nos_name=\"DSM\"\n";
        assert_eq!(parse_os(dsm), os("synology", "Synology DSM 7.2.1"));
        assert_eq!(
            parse_os("BOXFISH_SYNOLOGY\n"),
            os("synology", "Synology DSM")
        );
        assert_eq!(
            parse_os("BOXFISH_UNAME\nFreeBSD 14.1-RELEASE\n"),
            os("freebsd", "FreeBSD 14.1-RELEASE")
        );
        assert_eq!(parse_os(""), None);
        assert_eq!(parse_os("BOXFISH_UNAME\n"), None);
        assert_eq!(parse_os("sh: cat: not found"), None);
    }
}
