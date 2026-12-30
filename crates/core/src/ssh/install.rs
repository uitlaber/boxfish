//! Putting the public half of a kept key into `authorized_keys` on a server,
//! and seeing that it lets in.

use super::connect::connect_by_key_only;
use super::{ConnectEvent, ConnectOptions, ExecOptions, Session, SshError, Task, runtime};
use crate::kept::{KeptKey, KeyError};
use crate::model::{AuthMethod, Host};
use std::time::Duration;

/// How the installing went, once the key is on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The key was there already: nothing was written.
    pub already: bool,
    /// Whether a new connection signs in with this key alone.
    pub sign_in: Result<(), SshError>,
}

/// Says that a POSIX shell reads the script.
const SHELL: &str = "BOXFISH_SH";
const ADDED: &str = "BOXFISH_ADDED";
const THERE: &str = "BOXFISH_THERE";

/// What `sh` reads from its input, so that the login shell, whatever it is,
/// sees only the word `sh`. `line` is as [`KeptKey::public_line`] makes it:
/// nothing in it ends a quoted word or a line. The modes of what is there
/// stay; a symlinked file is written through.
fn script(line: &str) -> String {
    let blob = line.split(' ').nth(1).unwrap_or_default();
    format!(
        r#"echo {SHELL}
umask 077
[ -n "$HOME" ] || exit 3
d="$HOME/.ssh"
f="$d/authorized_keys"
if [ ! -d "$d" ]; then mkdir "$d" && chmod 700 "$d" || exit 4; fi
if [ -e "$f" ]; then
    [ -f "$f" ] && [ -r "$f" ] || exit 5
    awk -v b='{blob}' '/^[ \t]*#/ {{ next }} {{ for (i = 1; i <= NF; i++) if ($i == b) found = 1 }} END {{ exit !found }}' "$f"
    case $? in
        0) echo {THERE}; exit 0 ;;
        1) ;;
        *) exit 5 ;;
    esac
    end=''
    if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then end='\n'; fi
    printf "$end%s\n" '{line}' >> "$f" || exit 6
else
    printf '%s\n' '{line}' > "$f" && chmod 600 "$f" || exit 6
fi
echo {ADDED}
"#
    )
}

/// `true` when the key was there already.
async fn write(session: &Session, key: &KeptKey) -> Result<bool, SshError> {
    let line = key.public_line();
    let options = ExecOptions {
        timeout: Duration::from_secs(30),
        max_output: 64 * 1024,
        stdin: Some(script(&line).into_bytes()),
        end_when_dropped: false,
    };
    let output = session.exec("sh", options).await?;
    let text = output.stdout_text();
    let said = |word: &str| text.lines().any(|line| line.trim() == word);
    if !said(SHELL) {
        return Err(SshError::InstallUnsupported);
    }
    if output.success() && said(THERE) {
        return Ok(true);
    }
    if output.success() && said(ADDED) {
        return Ok(false);
    }
    Err(SshError::InstallFailed(match output.exit_code {
        Some(3) => t!("на сервере не задана домашняя папка").into(),
        Some(4) => t!("не удалось создать папку ~/.ssh").into(),
        Some(5) => t!("файл ~/.ssh/authorized_keys не читается").into(),
        _ => t!("не удалось записать в ~/.ssh/authorized_keys").into(),
    }))
}

/// A new connection that may use this key and nothing else. It asks nothing:
/// a locked key needs its password saved, or given in `options`.
async fn check(host: &Host, key_id: &str, mut options: ConnectOptions) -> Result<(), SshError> {
    let mut host = host.clone();
    host.auth = AuthMethod::Key;
    host.key_id = Some(key_id.to_string());
    host.blocks = false;
    options.use_agent = false;
    options.password = None;
    options.shell = None;
    options.detect_os = false;
    options.keepalive = None;
    let mut connecting = connect_by_key_only(&host, options);
    while let Some(event) = connecting.events.recv().await {
        match event {
            ConnectEvent::HostKey(_) => connecting.control.trust_host_key(false),
            // The hosts on the way may want something of their own.
            ConnectEvent::Secret(_) => connecting.control.send_secret(None),
            ConnectEvent::Prompt(_) => connecting.control.answer_prompt(None),
            ConnectEvent::Connected(connected) => {
                connected.session.disconnect();
                return Ok(());
            }
            ConnectEvent::Failed(error) => return Err(error),
            _ => {}
        }
    }
    Err(SshError::Cancelled)
}

/// Appends the public half of the kept key to `~/.ssh/authorized_keys` over
/// `session`, a connection to `host`, and then signs in anew with that key
/// alone. `options` are what connecting to the host takes, with
/// [`ConnectOptions::keys`] set. The host's own settings stay as they are.
///
/// An error means nothing was written, or, for a lost connection, that nobody
/// knows.
pub fn install_key(
    session: Session,
    host: &Host,
    key_id: &str,
    options: ConnectOptions,
) -> Task<Installed> {
    let (host, key_id) = (host.clone(), key_id.to_string());
    Task::spawn(async move {
        if !session.matches(&host) {
            let other = t!("соединение ведёт уже не на этот хост").into();
            return Err(SshError::InstallFailed(other));
        }
        let keys = options.keys.clone().ok_or(SshError::KeptKeyGone)?;
        let id = key_id.clone();
        let key = runtime()
            .spawn_blocking(move || keys.get(&id))
            .await
            .map_err(|_| SshError::Local(t!("внутренняя ошибка").into()))?
            .map_err(|error| match error {
                KeyError::Gone => SshError::KeptKeyGone,
                error => SshError::Local(error.to_string()),
            })?;
        let already = write(&session, &key).await?;
        let sign_in = check(&host, &key_id, options).await;
        Ok(Installed { already, sign_in })
    })
}
