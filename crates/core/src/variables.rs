//! Variables of a saved command: `{{name}}` and `{{name:default}}`.
//!
//! A name starts with a letter of any alphabet and goes on with letters,
//! digits, `_` and `-`. Everything else is text: `${VAR}`, `{a,b}`,
//! `{{.Names}}`, `{{ x }}`. Values go in as they are, without quoting, so the
//! finished command has to be shown before it runs.
//!
//! In a command that holds a Go template (`docker ... --format`), `{{end}}`
//! and `{{else}}` belong to it.

use std::collections::BTreeMap;

/// A piece of a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    Variable {
        name: &'a str,
        default: Option<&'a str>,
    },
}

/// What is asked for, once for each name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    /// The first one the command gives.
    pub default: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadValue {
    Empty,
    /// A line break, a control character or one that changes how text is shown.
    Control,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FillError {
    /// Neither a value nor a default.
    Missing(String),
    /// A value for a name the command does not have.
    Unknown(String),
    Bad(String, BadValue),
}

/// The command cut into text and variables; joined again it is the command.
pub fn parts(command: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    // Openers of a template have a space, so they are never variables.
    let template = ["if", "range", "with", "block", "define"]
        .iter()
        .any(|word| command.contains(&format!("{{{{{word} ")));
    let (mut from, mut at) = (0, 0);
    while let Some(found) = command[at..].find("{{") {
        let start = at + found;
        let found = variable(&command[start + 2..]).filter(|(name, default, _)| {
            !(template && default.is_none() && matches!(*name, "end" | "else"))
        });
        match found {
            Some((name, default, length)) => {
                if from < start {
                    parts.push(Part::Text(&command[from..start]));
                }
                parts.push(Part::Variable { name, default });
                from = start + 2 + length;
                at = from;
            }
            // The next brace may open one: `{{{name}}`.
            None => at = start + 1,
        }
    }
    if from < command.len() {
        parts.push(Part::Text(&command[from..]));
    }
    parts
}

/// What follows `{{`: the name, the default and how many bytes it all took.
fn variable(rest: &str) -> Option<(&str, Option<&str>, usize)> {
    if !rest.chars().next()?.is_alphabetic() {
        return None;
    }
    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))?;
    let (name, rest) = rest.split_at(end);
    if rest.starts_with("}}") {
        return Some((name, None, end + 2));
    }
    let default = rest.strip_prefix(':')?;
    // Braces of the default itself are counted: `{{dir:${HOME}}}`.
    let mut depth = 0usize;
    for (at, c) in default.char_indices() {
        match c {
            '\n' | '\r' => return None,
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            '}' if default[at..].starts_with("}}") => {
                return Some((name, Some(&default[..at]), end + 1 + at + 2));
            }
            _ => {}
        }
    }
    None
}

/// The names of a command in the order they first appear.
pub fn variables(command: &str) -> Vec<Variable> {
    let mut found: Vec<Variable> = Vec::new();
    for part in parts(command) {
        let Part::Variable { name, default } = part else {
            continue;
        };
        match found.iter_mut().find(|variable| variable.name == name) {
            Some(variable) => {
                if variable.default.is_none() {
                    variable.default = default.map(Into::into);
                }
            }
            None => found.push(Variable {
                name: name.into(),
                default: default.map(Into::into),
            }),
        }
    }
    found
}

/// Whether the character may not be in a value: it would end the line, act on
/// the terminal or make the command on screen differ from the one that runs.
pub fn is_forbidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

pub fn check_value(value: &str) -> Result<(), BadValue> {
    if value.is_empty() {
        Err(BadValue::Empty)
    } else if value.chars().any(is_forbidden) {
        Err(BadValue::Control)
    } else {
        Ok(())
    }
}

/// The finished command. A name without a value takes its default; a command
/// without variables comes back as it is.
pub fn fill(command: &str, values: &BTreeMap<String, String>) -> Result<String, FillError> {
    let variables = variables(command);
    let known = |name: &String| variables.iter().any(|variable| variable.name == *name);
    if let Some(name) = values.keys().find(|name| !known(name)) {
        return Err(FillError::Unknown(name.clone()));
    }
    let mut chosen = BTreeMap::new();
    for variable in &variables {
        let value = values
            .get(&variable.name)
            .or(variable.default.as_ref())
            .ok_or_else(|| FillError::Missing(variable.name.clone()))?;
        check_value(value).map_err(|bad| FillError::Bad(variable.name.clone(), bad))?;
        chosen.insert(variable.name.as_str(), value.as_str());
    }
    Ok(parts(command)
        .into_iter()
        .map(|part| match part {
            Part::Text(text) => text,
            Part::Variable { name, .. } => chosen[name],
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(command: &str) -> Vec<(String, Option<String>)> {
        variables(command)
            .into_iter()
            .map(|v| (v.name, v.default))
            .collect()
    }

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn one(name: &str, default: Option<&str>) -> Vec<(String, Option<String>)> {
        vec![(name.into(), default.map(Into::into))]
    }

    #[test]
    fn braces_of_shells_and_templates_stay_text() {
        for command in [
            "echo ${VAR} ${VAR:-x}",
            "cp a.{txt,md} b",
            "echo {1..5} {{a,b},c}",
            "awk '{print $1}'",
            "docker ps --format '{{.Names}}'",
            "docker inspect -f '{{json .}}' x",
            "docker ps --format '{{.Names}}\t{{.Status}}'",
            "echo {{ x }} {{x }} {{ x}}",
            "echo {{}} {{1}} {{_a}} {{-a}}",
            "echo {{a.b}} {{a b}} {{a|b}}",
            "echo {{a} {{a {{a:b} {{a:${x}",
            "echo {{a:one\ntwo}}",
            "{{range .Items}}{{.}}{{end}}",
            "docker inspect -f '{{if .State}}up{{else}}down{{end}}' x",
        ] {
            assert_eq!(named(command), [], "{command:?}");
            assert_eq!(
                fill(command, &BTreeMap::new()).as_deref(),
                Ok(command),
                "{command:?}"
            );
        }
    }

    #[test]
    fn names_and_defaults_are_found() {
        assert_eq!(
            named("docker logs --tail {{строк:200}} {{контейнер}}"),
            [
                ("строк".into(), Some("200".into())),
                ("контейнер".into(), None)
            ]
        );
        assert_eq!(named("{{a_1-b}}"), one("a_1-b", None));
        // Without a template around, these are names like any other.
        assert_eq!(named("journalctl --until {{end}}"), one("end", None));
        assert_eq!(named("{{名前:x y: z}}"), one("名前", Some("x y: z")));
        assert_eq!(named("{{a:}}"), one("a", Some("")));
        // Braces around and inside.
        assert_eq!(named("cd {{dir:${HOME}}}"), one("dir", Some("${HOME}")));
        assert_eq!(named("awk '{print ${{col:1}}}'"), one("col", Some("1")));
        assert_eq!(named("{{f:{{.Names}}}}"), one("f", Some("{{.Names}}")));
        assert_eq!(named("{{{a}}}"), one("a", None));
        // A broken one does not hide the next.
        assert_eq!(named("{{a:{x}} {{b}}"), one("b", None));
    }

    #[test]
    fn one_name_is_asked_once_and_the_first_default_counts() {
        let command = "{{a}} {{a:1}} {{a:2}} {{a}}";
        assert_eq!(named(command), one("a", Some("1")));
        assert_eq!(fill(command, &BTreeMap::new()).as_deref(), Ok("1 1 1 1"));
        assert_eq!(
            fill(command, &values(&[("a", "z")])).as_deref(),
            Ok("z z z z")
        );
    }

    #[test]
    fn values_go_in_as_typed() {
        let command = "docker logs --tail {{n:200}} {{c}} | awk '{print $1}'";
        let filled = fill(command, &values(&[("c", "a b; echo '{{n}}' $x")])).unwrap();
        assert_eq!(
            filled,
            "docker logs --tail 200 a b; echo '{{n}}' $x | awk '{print $1}'"
        );
    }

    #[test]
    fn missing_unknown_and_bad_values_are_told_apart() {
        let command = "{{a}} {{b:2}}";
        let of = |pairs: &[(&str, &str)]| fill(command, &values(pairs));
        assert_eq!(of(&[]), Err(FillError::Missing("a".into())));
        assert_eq!(
            of(&[("a", "1"), ("c", "3")]),
            Err(FillError::Unknown("c".into()))
        );
        assert_eq!(
            of(&[("a", "")]),
            Err(FillError::Bad("a".into(), BadValue::Empty))
        );
        for bad in [
            "x\ny",
            "x\r",
            "\tx",
            "\x1b[201~",
            "\x03",
            "a\u{2028}b",
            "\u{202e}",
            "\u{85}",
        ] {
            assert_eq!(
                of(&[("a", bad)]),
                Err(FillError::Bad("a".into(), BadValue::Control)),
                "{bad:?}"
            );
        }
        // A default is a value too.
        assert_eq!(
            fill("{{a:\tx}}", &BTreeMap::new()),
            Err(FillError::Bad("a".into(), BadValue::Control))
        );
        assert_eq!(
            fill("ls", &values(&[("a", "1")])),
            Err(FillError::Unknown("a".into()))
        );
    }
}
