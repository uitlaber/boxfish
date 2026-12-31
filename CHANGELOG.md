# Changelog

What changes for a person who uses Boxfish. The form is that of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), the versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1] - 2026-12-31

### Added

- The licences of other people's code come with the program: `LICENSE` and
  `THIRD-PARTY-LICENSES.txt`. The Windows installer puts them into the program
  folder.
- Download links in the README, so that Boxfish no longer has to be built to be
  tried.
- A disk image for the Mac, `Boxfish-0.1.1-macos-arm64.dmg`. It is for Apple
  Silicon only, is not signed with a developer certificate and not notarized,
  and was tested on macOS 26 only; Intel is not tested. macOS blocks the first
  start: allow it in System Settings, Privacy & Security. Details are in
  [docs/macos.md](docs/macos.md) (in Russian). Others can build from source.

## [0.1.0] - 2026-12-31

The first release: an installer for Windows; on macOS, build from source.

### Added

- Keep your servers in one list with groups and search, import them from
  `~/.ssh/config`, and mark the production ones.
- Work in terminals: tabs, up to four on a screen, search, reconnection.
- Browse, transfer and edit the files of a server, save commands, forward ports,
  and look after Docker containers and their logs.
- Keep private keys, make new ones and install them on a host.
- Let an agent (Claude Code, Codex or another with MCP) work on your servers
  without giving it passwords or keys: allow or deny each command, also from
  Telegram.
- Use Boxfish in English or Russian, in six themes or your own.

[Unreleased]: https://github.com/uitlaber/boxfish/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/uitlaber/boxfish/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/uitlaber/boxfish/releases/tag/v0.1.0
