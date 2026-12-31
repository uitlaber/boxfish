//! `cargo run -p licenses` writes THIRD-PARTY-LICENSES.txt, `-- --check` fails
//! when a licence is not allowed or the file is out of date.
//!
//! cargo-about guards the list of allowed licences. The texts are gathered here
//! because it leaves some licence files of a package out (NOTICE, COPYRIGHT,
//! those of bundled code) and knows nothing of icons or the standard library.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const OUTPUT: &str = "THIRD-PARTY-LICENSES.txt";
const TARGETS: [&str; 2] = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin"];
/// Folders of a package whose files never reach the program.
const SKIPPED: [&str; 6] = [
    "tests",
    "test",
    "examples",
    "benches",
    "testing-tools",
    "target",
];

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    let check = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => {
            eprintln!("usage: cargo run -p licenses [-- --check]");
            return ExitCode::FAILURE;
        }
    };
    match run(check) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(check: bool) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    allowed(&root)?;
    let text = document(&root)?;
    let path = root.join(OUTPUT);
    if !check {
        fs::write(&path, text)?;
        println!("{OUTPUT} written");
        return Ok(());
    }
    let committed = fs::read_to_string(&path).map_err(|e| format!("{OUTPUT}: {e}"))?;
    // A checkout on Windows may have turned the line ends.
    if committed.replace("\r\n", "\n") != text {
        return Err(format!("{OUTPUT} is out of date: run `cargo run -p licenses`").into());
    }
    println!("licences are allowed and {OUTPUT} is up to date");
    Ok(())
}

fn output(command: &mut Command) -> Result<String> {
    let out = command.output()?;
    if !out.status.success() {
        return Err(format!(
            "{command:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn cargo(root: &Path) -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into()));
    command.current_dir(root);
    command
}

/// Every dependency of the program is under a licence of licenses/about.toml.
fn allowed(root: &Path) -> Result<()> {
    let mut command = cargo(root);
    command.args([
        "about", "generate", "--locked", "--fail", "--format", "json",
    ]);
    command.args(["-c", "licenses/about.toml", "-m", "crates/app/Cargo.toml"]);
    output(&mut command).map_err(|e| {
        format!(
            "{e}\ncargo-about checks the licences; to install it: \
             cargo install cargo-about --locked --features cli"
        )
    })?;
    Ok(())
}

/// Name and version of every third-party crate linked into the program.
fn linked(root: &Path) -> Result<BTreeSet<(String, String)>> {
    let mut crates = BTreeSet::new();
    for target in TARGETS {
        let mut command = cargo(root);
        command.args(["tree", "--locked", "-p", "boxfish", "--target", target]);
        command.args([
            "-e",
            "normal,no-proc-macro",
            "--prefix",
            "none",
            "-f",
            "{p}",
        ]);
        for line in output(&mut command)?.lines() {
            let mut words = line.split_whitespace();
            if let (Some(name), Some(version)) = (words.next(), words.next()) {
                crates.insert((name.to_owned(), version.trim_start_matches('v').to_owned()));
            }
        }
    }
    Ok(crates)
}

fn is_licence_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let start = ["licen", "unlicen", "copying", "copyright", "notice"];
    start.iter().any(|s| name.starts_with(s))
        && ![".rs", ".svg", ".json"].iter().any(|s| name.ends_with(s))
}

/// The licence files of a package, those of the code it carries inside included.
fn licence_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() {
                if !SKIPPED.contains(&name.as_str()) && !name.ends_with("-tests") {
                    dirs.push(entry.path());
                }
            } else if is_licence_file(&name) {
                found.push(entry.path());
            }
        }
    }
    found.sort_by_key(|p| p.to_string_lossy().replace('\\', "/"));
    Ok(found)
}

fn read(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(clean(&String::from_utf8_lossy(&bytes)))
}

fn clean(text: &str) -> String {
    let lines: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim_end)
        .collect();
    lines.join("\n").trim_matches('\n').to_owned()
}

/// Equal texts are printed once. Texts that differ only in how the lines are
/// wrapped are equal.
#[derive(Default)]
struct Texts {
    by_words: HashMap<String, usize>,
    texts: Vec<(String, BTreeSet<String>)>,
}

impl Texts {
    fn add(&mut self, text: String, user: &str) {
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let index = *self.by_words.entry(words).or_insert_with(|| {
            self.texts.push((text, BTreeSet::new()));
            self.texts.len() - 1
        });
        self.texts[index].1.insert(user.to_owned());
    }
}

/// `licenses/missing.txt`: crate and version, then files under `licenses/texts/`.
fn parse_missing(list: &str) -> BTreeMap<(String, String), Vec<String>> {
    let lines = list.lines().filter(|l| !l.starts_with('#'));
    lines
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let key = (words.next()?.to_owned(), words.next()?.to_owned());
            Some((key, words.map(str::to_owned).collect()))
        })
        .collect()
}

fn document(root: &Path) -> Result<String> {
    let mut command = cargo(root);
    command.args(["metadata", "--locked", "--format-version", "1"]);
    let metadata: serde_json::Value = serde_json::from_str(&output(&mut command)?)?;
    let packages: HashMap<(&str, &str), &serde_json::Value> = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata without packages")?
        .iter()
        .filter_map(|p| Some(((p["name"].as_str()?, p["version"].as_str()?), p)))
        .collect();

    let mut missing = parse_missing(&read(&root.join("licenses/missing.txt"))?);
    let mut texts = Texts::default();
    let mut list = String::new();
    let mut mpl = String::new();

    for key in linked(root)? {
        let (name, version) = (key.0.as_str(), key.1.as_str());
        let package = packages
            .get(&(name, version))
            .ok_or_else(|| format!("{name} {version} is not in cargo metadata"))?;
        // Boxfish's own crates have no registry they come from.
        if package["source"].is_null() {
            continue;
        }
        let user = format!("{name} {version}");
        let manifest = package["manifest_path"]
            .as_str()
            .ok_or("no manifest path")?;
        let dir = Path::new(manifest).parent().ok_or("no package folder")?;
        let mut files = licence_files(dir)?;
        if let Some(file) = package["license_file"].as_str() {
            let file = dir.join(file);
            if !files.contains(&file) {
                files.push(file);
            }
        }
        if let Some(extra) = missing.remove(&key) {
            files.extend(extra.iter().map(|f| root.join("licenses/texts").join(f)));
        }
        if files.is_empty() {
            return Err(format!(
                "{user} ships no licence file: put the text from its author's repository \
                 into licenses/texts/ and name it in licenses/missing.txt"
            )
            .into());
        }
        for file in files {
            texts.add(read(&file)?, &user);
        }

        let licence = package["license"].as_str().unwrap_or("see the text");
        let registry = format!("https://crates.io/crates/{name}/{version}");
        let source = package["repository"].as_str().unwrap_or(&registry);
        list += &format!("{user} | {licence} | {source}\n");
        if licence.contains("MPL-2.0") {
            mpl += &format!(
                "  {user}: {source}\n    this exact version: \
                 https://crates.io/api/v1/crates/{name}/{version}/download\n"
            );
        }
    }
    if let Some((name, version)) = missing.keys().next() {
        return Err(format!(
            "licenses/missing.txt names {name} {version}, which the program no longer uses: \
             take the line out, or fetch the text of the new version"
        )
        .into());
    }

    standard_library(root, &mut texts)?;
    other_material(root, &mut texts)?;
    Ok(render(&list, &mpl, texts))
}

fn standard_library(root: &Path, texts: &mut Texts) -> Result<()> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root.join("licenses/rust-std"))? {
        dirs.push(entry?.path());
    }
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let user = format!("Rust standard library: {name}");
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir)? {
            files.push(entry?.path());
        }
        files.sort();
        for file in files {
            texts.add(read(&file)?, &user);
        }
    }
    Ok(())
}

/// What is built into the program and is not a crate.
fn other_material(root: &Path, texts: &mut Texts) -> Result<()> {
    texts.add(
        read(&root.join("crates/files/assets/LICENSE-material-icon-theme"))?,
        "Material Icon Theme (file and folder icons, the Docker whale)",
    );
    texts.add(
        read(&root.join("licenses/texts/standard/CC0-1.0.txt"))?,
        "Simple Icons (operating system logos)",
    );
    for licence in two_face::acknowledgement::listing().for_syntaxes() {
        let path = licence.rel_path.to_string_lossy().replace('\\', "/");
        texts.add(
            clean(&licence.text),
            &format!("syntax highlighting: {path}"),
        );
    }
    Ok(())
}

fn render(list: &str, mpl: &str, texts: Texts) -> String {
    let rule = "=".repeat(78);
    let mut out = format!(
        "THIRD-PARTY LICENSES\n\n\
         Boxfish itself is under the MIT licence, see the file LICENSE. The program\n\
         contains other people's work, listed here with the licences it comes under.\n\
         This file is written by `cargo run -p licenses`; do not edit it by hand.\n\
         It covers the Windows and the macOS builds together, so a part of it may\n\
         not be in the one you have.\n\n\
         {rule}\nMATERIAL THAT IS NOT A CRATE\n{rule}\n\n\
         Icons: Lucide (ISC) and Feather (MIT), shipped by gpui-kit-assets; Material\n\
         Icon Theme (MIT); Simple Icons (CC0 1.0). The logos are trademarks of their\n\
         owners and only mark the system a server runs.\n\
         Syntax definitions for highlighting, collected by the bat project and shipped\n\
         by two-face.\n\
         Time zone data: IANA Time Zone Database, public domain, shipped by jiff-tzdb.\n\
         The Rust standard library and the crates it is built with (MIT or Apache-2.0).\n\
         C, assembly and Unicode tables carried inside crates (ring, regex-syntax and\n\
         others) are listed below under the crate that carries them.\n"
    );
    if !mpl.is_empty() {
        out += &format!(
            "\n{rule}\nMOZILLA PUBLIC LICENSE 2.0\n{rule}\n\n\
             These are used unchanged; their source code is here:\n\n{mpl}"
        );
    }
    out += &format!(
        "\n{rule}\nCRATES: name and version | licence | source\n{rule}\n\n\
         The source of each exact version is also at\n\
         https://crates.io/crates/NAME/VERSION\n\n{list}\n\
         {rule}\nLICENCE TEXTS, each with everything it belongs to\n{rule}\n"
    );
    let mut texts: Vec<_> = texts
        .texts
        .into_iter()
        .map(|(text, users)| (users, text))
        .collect();
    texts.sort();
    for (users, text) in texts {
        out += &format!("\n{}\nUsed by:\n", "-".repeat(78));
        for user in users {
            out += &format!("  {user}\n");
        }
        out += &format!("\n{text}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licence_files_are_known_by_name() {
        for name in [
            "LICENSE-MIT",
            "license-apache-2.0",
            "Licence.md",
            "NOTICE",
            "COPYRIGHT",
            "UNLICENSE",
        ] {
            assert!(is_licence_file(name), "{name}");
        }
        for name in ["license.rs", "copyright.svg", "README.md"] {
            assert!(!is_licence_file(name), "{name}");
        }
    }

    #[test]
    fn equal_texts_are_listed_once() {
        let mut texts = Texts::default();
        texts.add(clean("\u{feff}Copyright A\r\nfree  \r\n\r\n"), "a 1.0.0");
        texts.add(clean("Copyright A free"), "b 2.0.0");
        texts.add(clean("Copyright B free"), "c 3.0.0");
        assert_eq!(texts.texts.len(), 2);
        assert_eq!(texts.texts[0].0, "Copyright A\nfree");
        assert_eq!(texts.texts[0].1.len(), 2);
    }

    #[test]
    fn missing_list_skips_comments() {
        let missing = parse_missing("# note\nfoo 1.2.3 a/LICENSE standard/MIT.txt\n");
        let files = &missing[&("foo".to_owned(), "1.2.3".to_owned())];
        assert_eq!(files, &["a/LICENSE", "standard/MIT.txt"]);
        assert_eq!(missing.len(), 1);
    }
}
