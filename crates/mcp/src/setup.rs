//! Ready-made lines for connecting an agent to Boxfish.

use serde_json::json;
use std::path::Path;

/// What to run or paste so that an agent starts `boxfish mcp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupLines {
    /// Command for Claude Code.
    pub claude: String,
    /// Command for Codex.
    pub codex: String,
    /// `mcpServers` JSON for clients configured by a file.
    pub json: String,
    /// The same for Codex's `config.toml`.
    pub codex_toml: String,
}

/// `exe` is the Boxfish program, normally `std::env::current_exe()`.
pub fn setup_lines(exe: &Path) -> SetupLines {
    let path = exe.to_string_lossy();
    let quoted = format!("\"{}\"", path.replace('"', "\\\""));
    let config = json!({
        "mcpServers": {"boxfish": {"command": path, "args": ["mcp"]}},
    });
    // A TOML literal string takes backslashes as they are, but no apostrophe.
    let toml_path = match path.contains('\'') {
        false => format!("'{path}'"),
        true => serde_json::to_string(&path).unwrap_or_default(),
    };
    SetupLines {
        // For every folder, not only the one the command was run in.
        claude: format!("claude mcp add --scope user boxfish -- {quoted} mcp"),
        codex: format!("codex mcp add boxfish -- {quoted} mcp"),
        json: serde_json::to_string_pretty(&config).unwrap_or_default(),
        codex_toml: format!("[mcp_servers.boxfish]\ncommand = {toml_path}\nargs = [\"mcp\"]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_for_a_windows_path() {
        let lines = setup_lines(Path::new(r"C:\Program Files\Boxfish\boxfish.exe"));
        assert_eq!(
            lines.claude,
            r#"claude mcp add --scope user boxfish -- "C:\Program Files\Boxfish\boxfish.exe" mcp"#
        );
        assert_eq!(
            lines.codex,
            r#"codex mcp add boxfish -- "C:\Program Files\Boxfish\boxfish.exe" mcp"#
        );
        let parsed: serde_json::Value = serde_json::from_str(&lines.json).unwrap();
        let server = &parsed["mcpServers"]["boxfish"];
        assert_eq!(server["command"], r"C:\Program Files\Boxfish\boxfish.exe");
        assert_eq!(server["args"], json!(["mcp"]));
        assert_eq!(
            lines.codex_toml,
            "[mcp_servers.boxfish]\ncommand = 'C:\\Program Files\\Boxfish\\boxfish.exe'\nargs = [\"mcp\"]"
        );
    }
}
