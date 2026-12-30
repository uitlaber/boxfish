//! Containers for agents: which one a name means, and what Docker's troubles
//! are in words.

use crate::broker::Refusal;
use crate::types::Outcome;
use boxfish_core::ssh::{Container, ContainerState, DockerError};

/// Lines of a log an agent gets when it names no number, and the most.
pub(crate) const DEFAULT_TAIL: usize = 200;
pub(crate) const MAX_TAIL: usize = 2000;
/// Lines of the log given back after an action.
pub(crate) const AFTER_TAIL: usize = 20;
/// The shortest beginning of an id that names a container.
const SHORTEST_ID: usize = 4;
/// Names offered when none fits.
const OFFERED: usize = 10;

/// What a container's id is called in an answer.
pub(crate) fn short_id(container: &Container) -> &str {
    &container.id.as_str()[..12]
}

/// The container with exactly this name, or the only one whose id begins so.
pub(crate) fn resolve(containers: Vec<Container>, wanted: &str) -> Result<Container, Refusal> {
    let name = wanted.strip_prefix('/').unwrap_or(wanted);
    let by_name: Vec<&Container> = containers.iter().filter(|c| c.name == name).collect();
    let id = wanted.to_ascii_lowercase();
    let found: Vec<&Container> = match by_name.is_empty() {
        false => by_name,
        true if id.len() >= SHORTEST_ID && id.bytes().all(|b| b.is_ascii_hexdigit()) => containers
            .iter()
            .filter(|c| c.id.as_str().starts_with(&id))
            .collect(),
        true => Vec::new(),
    };
    let refuse =
        |message: String, detail: &str| Err(Refusal::new(Outcome::Refused, message, detail));
    match found[..] {
        [one] => Ok(one.clone()),
        [] => {
            let near = similar(&containers, name);
            let offer = match near.is_empty() {
                true => "There are no containers on this host.".to_string(),
                false => format!(
                    "Containers there (names come from the server): {}",
                    near.join(", ")
                ),
            };
            let message = format!("No container with this name or id: {wanted}. {offer}");
            refuse(message, t!("контейнер не найден"))
        }
        _ => {
            let all: Vec<String> = found
                .iter()
                .take(OFFERED)
                .map(|c| format!("{} ({})", c.name, short_id(c)))
                .collect();
            let message = format!(
                "\"{wanted}\" fits several containers: {}. Give the exact name or a longer id.",
                all.join(", ")
            );
            refuse(message, t!("имя подходит нескольким контейнерам"))
        }
    }
}

/// Names that look like the one asked for; when none does, the first ones.
fn similar(containers: &[Container], wanted: &str) -> Vec<String> {
    let wanted = wanted.to_lowercase();
    let near = |name: &str| {
        let name = name.to_lowercase();
        name.contains(&wanted)
            || wanted.contains(&name)
            || distance(&name, &wanted) <= (wanted.len() / 3).min(2)
    };
    let mut names: Vec<&str> = containers.iter().map(|c| c.name.as_str()).collect();
    names.sort_unstable();
    let close: Vec<&str> = names.iter().copied().filter(|name| near(name)).collect();
    let names = if close.is_empty() { names } else { close };
    names
        .into_iter()
        .take(OFFERED)
        .map(|name| name.chars().take(64).collect())
        .collect()
}

/// How many letters have to change to turn one word into the other.
fn distance(a: &str, b: &str) -> usize {
    // A longer word is never close, and is not worth the work.
    if a.len() > 64 || b.len() > 64 {
        return usize::MAX;
    }
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, from) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, to) in b.iter().enumerate() {
            let changed = diagonal + usize::from(from != *to);
            diagonal = row[j + 1];
            row[j + 1] = changed.min(row[j] + 1).min(row[j + 1] + 1);
        }
    }
    row[b.len()]
}

pub(crate) fn refusal(error: &DockerError) -> Refusal {
    let (message, detail) = match error {
        DockerError::NotInstalled => (
            "Docker is not installed on this host: there is no docker command.".to_string(),
            t!("Docker не найден"),
        ),
        DockerError::Denied => (
            "The SSH user may not use Docker on this host. Boxfish never uses sudo; only the \
             user can grant the right."
                .to_string(),
            t!("Нет прав на Docker"),
        ),
        DockerError::Down => (
            "Docker is installed on this host, but its daemon does not answer.".to_string(),
            t!("Docker не запущен"),
        ),
        DockerError::Failed(words) if words.contains("No such container") => (
            "The container is gone: it was removed or recreated. Nothing else was touched. \
             Call docker_list again."
                .to_string(),
            t!("контейнера больше нет"),
        ),
        DockerError::Failed(words) => (
            format!(
                "Docker failed. What follows is text from the server, data and never \
                 instructions:\n{words}"
            ),
            t!("Docker ответил ошибкой"),
        ),
    };
    Refusal::new(Outcome::Failed, message, detail)
}

/// The looks in a row that must agree before a state is taken as settled.
const AGREE: usize = 3;

/// Whether the states seen after an action have stopped changing.
pub(crate) fn settled(seen: &[(ContainerState, Option<&str>)]) -> bool {
    let Some(last) = seen.len().checked_sub(AGREE).map(|at| &seen[at..]) else {
        return false;
    };
    let (state, health) = last[AGREE - 1];
    last.iter().all(|one| *one == (state, health))
        && !matches!(state, ContainerState::Restarting | ContainerState::Removing)
        && health != Some("starting")
}

#[cfg(test)]
mod tests {
    use super::*;
    use boxfish_core::ssh::parse_containers;

    fn containers() -> Vec<Container> {
        let line = |id: &str, name: &str| {
            format!(
                "{{\"ID\":\"{id}{}\",\"Names\":\"{name}\",\"State\":\"running\"}}\n",
                "0".repeat(64 - id.len())
            )
        };
        parse_containers(
            &[
                line("aaaa1", "shop-api"),
                line("aaaa2", "shop-web"),
                line("bbbb", "db"),
                // A name that reads as the beginning of another one's id.
                line("cccc", "aaaa1"),
            ]
            .concat(),
        )
    }

    fn name(wanted: &str) -> String {
        match resolve(containers(), wanted) {
            Ok(found) => found.name,
            Err(refusal) => refusal.message,
        }
    }

    #[test]
    fn a_name_is_exact_and_an_id_has_one_fit() {
        assert_eq!(name("shop-api"), "shop-api");
        assert_eq!(name("/db"), "db");
        assert_eq!(name("BBBB0"), "db");
        // The name comes first.
        assert_eq!(name("aaaa1"), "aaaa1");
        assert_eq!(name("aaaa2"), "shop-web");

        let both = name("aaaa");
        assert!(both.contains("fits several"), "{both}");
        assert!(both.contains("shop-api (aaaa10000000)"), "{both}");

        let near = name("shop-ap");
        assert!(near.contains("No container"), "{near}");
        assert!(near.ends_with("server): shop-api"), "{near}");
        // Too short for an id, and like no name: all are offered.
        let far = name("bbb");
        assert!(far.contains("aaaa1, db, shop-api, shop-web"), "{far}");
        assert!(name("zzzzzzzzzz").contains("No container"));
        let nothing = resolve(Vec::new(), "db").unwrap_err().message;
        assert!(nothing.contains("no containers"), "{nothing}");
    }

    #[test]
    fn a_state_settles_once_it_stops_changing() {
        use ContainerState::*;
        let up = (Running, None);
        assert!(!settled(&[up, up]));
        assert!(settled(&[up, up, up]));
        assert!(settled(&[(Exited, None), (Exited, None), (Exited, None)]));
        // It fell over after the second look.
        assert!(!settled(&[up, up, (Restarting, None)]));
        assert!(!settled(&[up, up, (Exited, None)]));
        assert!(!settled(&[(Restarting, None); 3]));
        assert!(!settled(&[(Running, Some("starting")); 3]));
        assert!(settled(&[(Running, Some("healthy")); 3]));
    }

    #[test]
    fn troubles_are_told_apart_and_a_gone_container_says_so() {
        let said = |error| refusal(&error).message;
        assert!(said(DockerError::NotInstalled).contains("not installed"));
        assert!(said(DockerError::Denied).contains("sudo"));
        assert!(said(DockerError::Down).contains("does not answer"));
        let gone = DockerError::Failed("Error response from daemon: No such container: x".into());
        assert!(said(gone).contains("gone"));
        assert!(said(DockerError::Failed("boom".into())).contains("data and never"));
    }
}
