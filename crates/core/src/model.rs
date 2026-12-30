//! What Boxfish remembers about servers.

use serde::{Deserialize, Serialize};

pub type HostId = String;

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    #[default]
    Normal,
    Test,
    Production,
}

/// What AI agents may do on a host. The default hides the host from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentAccess {
    #[default]
    None,
    Ask,
    Allow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    #[default]
    Key,
    Password,
}

/// Recognised from `/etc/os-release` on the first connection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OsInfo {
    /// The `ID=` value, for example `ubuntu`.
    pub id: String,
    /// The `PRETTY_NAME=` value, for example `Ubuntu 24.04 LTS`.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    pub command: String,
}

/// A saved local port forward through a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub id: String,
    pub name: String,
    pub host_id: HostId,
    pub local_port: u16,
    /// As seen from the server, for example `localhost`.
    pub remote_host: String,
    pub remote_port: u16,
    /// Turned on whenever a connection to the host is made.
    #[serde(default)]
    pub autostart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub id: HostId,
    pub name: String,
    pub address: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub auth: AuthMethod,
    /// Path to a private key; empty means the default keys in `~/.ssh`.
    #[serde(default)]
    pub key_path: String,
    /// The kept key to sign in with, instead of any file or agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub environment: Environment,
    #[serde(default)]
    agent_access: AgentAccess,
    #[serde(default)]
    pub os: Option<OsInfo>,
    /// Unix seconds of the last successful connection.
    #[serde(default)]
    pub last_used: Option<i64>,
    #[serde(default)]
    pub snippets: Vec<Snippet>,
    /// Folders of this server the person marked, in the order of adding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favorite_folders: Vec<String>,
    /// The host this one is reached through; `None` is a direct connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<HostId>,
    /// The terminal shows each command with its time and result.
    #[serde(default)]
    pub blocks: bool,
}

/// The spelling a folder is kept and compared in: `/var/www/` is `/var/www`.
pub fn folder_path(path: &str) -> &str {
    match path.trim_end_matches('/') {
        "" if path.starts_with('/') => "/",
        trimmed => trimmed,
    }
}

pub fn is_favorite(folders: &[String], path: &str) -> bool {
    let path = folder_path(path);
    folders.iter().any(|other| folder_path(other) == path)
}

/// Marks a folder or takes the mark off; returns whether the list changed.
pub fn set_favorite(folders: &mut Vec<String>, path: &str, on: bool) -> bool {
    let path = folder_path(path);
    if path.is_empty() || is_favorite(folders, path) == on {
        return false;
    }
    match on {
        true => folders.push(path.to_string()),
        false => folders.retain(|other| folder_path(other) != path),
    }
    true
}

pub fn default_port() -> u16 {
    22
}

impl Host {
    pub fn new(name: impl Into<String>, address: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            address: address.into(),
            port: 22,
            user: String::new(),
            auth: AuthMethod::default(),
            key_path: String::new(),
            key_id: None,
            group: String::new(),
            environment: Environment::default(),
            agent_access: AgentAccess::default(),
            os: None,
            last_used: None,
            snippets: Vec::new(),
            favorite_folders: Vec::new(),
            via: None,
            blocks: false,
        }
    }

    /// `user@address`, with the port only when it is not 22.
    pub fn target(&self) -> String {
        let mut out = String::new();
        if !self.user.is_empty() {
            out.push_str(&self.user);
            out.push('@');
        }
        let ipv6 = self.address.contains(':');
        if self.port != 22 && ipv6 {
            out.push_str(&format!("[{}]:{}", self.address, self.port));
        } else if self.port != 22 {
            out.push_str(&format!("{}:{}", self.address, self.port));
        } else {
            out.push_str(&self.address);
        }
        out
    }

    /// The effective access: a production host never runs agent commands
    /// unasked, whatever a hand-edited file says.
    pub fn agent_access(&self) -> AgentAccess {
        match (self.environment, self.agent_access) {
            (Environment::Production, AgentAccess::Allow) => AgentAccess::Ask,
            (_, access) => access,
        }
    }

    pub fn set_agent_access(&mut self, access: AgentAccess) {
        self.agent_access = access;
        self.agent_access = self.agent_access();
    }

    /// Going to production lowers "allow" to "ask" for good, so switching back
    /// does not silently restore it.
    pub fn set_environment(&mut self, environment: Environment) {
        self.environment = environment;
        self.agent_access = self.agent_access();
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.name.to_lowercase().contains(&query)
            || self.target().to_lowercase().contains(&query)
            || self.group.to_lowercase().contains(&query)
    }
}

/// Parses `user@address`, `user@address:port` and `user@[ipv6]:port`.
pub fn parse_target(text: &str) -> Option<Host> {
    let text = text.trim();
    let text = text.strip_prefix("ssh ").unwrap_or(text).trim();
    let (user, rest) = text.split_once('@')?;
    if user.is_empty() || rest.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    let (address, port) = if let Some(rest) = rest.strip_prefix('[') {
        let (address, tail) = rest.split_once(']')?;
        let port = match tail {
            "" => 22,
            tail => parse_port(tail.strip_prefix(':')?)?,
        };
        (address, port)
    } else if rest.matches(':').count() == 1 {
        let (address, port) = rest.split_once(':')?;
        (address, parse_port(port)?)
    } else {
        (rest, 22)
    };
    if address.is_empty() {
        return None;
    }
    let mut host = Host::new(address, address);
    host.user = user.to_string();
    host.port = port;
    Some(host)
}

pub fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse().ok().filter(|port| *port != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_round_trips() {
        for text in [
            "root@10.0.0.1",
            "deploy@web.example:2222",
            "a@[fe80::1]:2200",
        ] {
            assert_eq!(parse_target(text).unwrap().target(), text);
        }
        assert_eq!(parse_target("a@fe80::1").unwrap().address, "fe80::1");
        for bad in [
            "web",
            "@web",
            "a@",
            "a@b:0",
            "a@b:99999",
            "a@b c",
            "a@[::1",
            "a@[::1]x",
        ] {
            assert!(parse_target(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn production_never_allows_agents_unasked() {
        let mut host = Host::new("a", "a");
        host.set_agent_access(AgentAccess::Allow);
        assert_eq!(host.agent_access(), AgentAccess::Allow);
        host.set_environment(Environment::Production);
        assert_eq!(host.agent_access(), AgentAccess::Ask);
        host.set_agent_access(AgentAccess::Allow);
        host.set_environment(Environment::Normal);
        assert_eq!(host.agent_access(), AgentAccess::Ask);

        let edited: Host = serde_json::from_str(
            r#"{"id":"1","name":"a","address":"a","environment":"production","agent_access":"allow"}"#,
        )
        .unwrap();
        assert_eq!(edited.agent_access(), AgentAccess::Ask);
    }

    #[test]
    fn a_folder_is_a_favorite_once() {
        let mut folders = Vec::new();
        assert!(set_favorite(&mut folders, "/var/www/", true));
        assert!(!set_favorite(&mut folders, "/var/www", true));
        assert!(set_favorite(&mut folders, "/", true));
        assert!(set_favorite(&mut folders, "/etc", true));
        assert_eq!(folders, ["/var/www", "/", "/etc"]);
        assert!(set_favorite(&mut folders, "/var/www//", false));
        assert!(!set_favorite(&mut folders, "/var/www", false));
        assert!(!set_favorite(&mut folders, "", true));
        assert_eq!(folders, ["/", "/etc"]);
    }

    #[test]
    fn hosts_written_before_favorites_are_read() {
        let old = r#"{"id":"1","name":"a","address":"a","snippets":[]}"#;
        let host: Host = serde_json::from_str(old).unwrap();
        assert!(host.favorite_folders.is_empty());
        assert!(!serde_json::to_string(&host).unwrap().contains("favorite"));
    }

    #[test]
    fn search_ignores_case_including_cyrillic() {
        let mut host = Host::new("Магазин", "shop.example");
        host.user = "deploy".into();
        assert!(host.matches("магаз"));
        assert!(host.matches("DEPLOY@shop"));
        assert!(!host.matches("other"));
    }
}
