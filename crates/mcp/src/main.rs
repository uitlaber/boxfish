//! `boxfish-mcp`: the same relay as `boxfish.exe mcp`.

fn main() -> std::process::ExitCode {
    boxfish_mcp::shim::run()
}
