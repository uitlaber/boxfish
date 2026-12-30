//! "Open in" an external editor: a temporary copy is edited there. A save there only
//! marks the file as changed; it goes to the server when the person presses the button,
//! with the same checks as in the built-in editor.

use super::{FilesEvent, FilesPanel};
use crate::dialogs::{Choice, Look, Question};
use crate::diff::{Diff, compare};
use crate::external::{Copy, ExternalEditor};
use crate::paths::file_name;
use crate::remote::{self, Expect, Keep, Saved, Stamp};
use crate::transfers::{TransferKind, TransferState};
use boxfish_core::{ssh::SshError, text::io_text};
use gpui_kit::*;
use std::time::Duration;

/// Larger files are for downloading, not for editing over SSH.
const LIMIT: u64 = 50 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq)]
pub(super) enum CodeStatus {
    Watching,
    /// Saved in the editor, not sent: the person decides when.
    Changed,
    Sending,
    Sent,
    /// Waiting for an answer to a question on screen.
    Asking,
    Failed(String),
}

pub(super) struct Session {
    pub id: u64,
    /// The path as the tree shows it.
    pub remote: String,
    /// The same with links followed: what is read and written.
    real: String,
    copy: Copy,
    /// The editor that has the copy. Every editor gets its own: two of them
    /// on one copy would overwrite each other without anybody noticing.
    pub editor: ExternalEditor,
    stamp: Stamp,
    pub status: CodeStatus,
    _watch: Task<()>,
}

impl Session {
    /// Looks at the copy after the editor has written it.
    fn settle(&mut self) {
        // A copy that cannot be read counts as changed: sending it tells why.
        let same = std::fs::read(&self.copy.file).is_ok_and(|data| data == self.copy.synced);
        self.status = match (same, &self.status) {
            (false, _) => CodeStatus::Changed,
            (true, CodeStatus::Sent) => CodeStatus::Sent,
            (true, _) => CodeStatus::Watching,
        };
    }
}

impl FilesPanel {
    /// Whether an external editor holds changes the server has not received.
    pub fn has_unsent_changes(&self) -> bool {
        self.codes.iter().any(|s| !s.copy.is_synced())
    }

    fn session(&mut self, id: u64) -> Option<&mut Session> {
        self.codes.iter_mut().find(|s| s.id == id)
    }

    pub(super) fn open_in_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.tree.cursor().cloned() else {
            return;
        };
        if entry.opens_as_dir() || self.disconnected.is_some() {
            return;
        }
        let Some(editor) = self.external.clone() else {
            return cx.emit(FilesEvent::ChooseEditor);
        };
        let name = SharedString::from(entry.name.clone());
        if let Some(at) = self
            .codes
            .iter()
            .position(|s| s.remote == entry.path && s.editor.program == editor.program)
        {
            if let Err(message) = (self.launcher)(&editor, &self.codes[at].copy.file) {
                self.fail(TransferKind::Other, name, message, cx);
            }
            return cx.notify();
        }
        let id = self.add_job(TransferKind::Download, name.clone(), 0);
        let sftp = self.sftp.clone();
        let remote_path = entry.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let fetched = async {
                let real = remote::resolve_link(&sftp, &remote_path).await?;
                let data = sftp.read_file(real.path.clone(), LIMIT).await?;
                Ok::<_, SshError>((Stamp::from(&real), real.path, data))
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                // The person may have cancelled while it was downloading.
                if !this.jobs.iter().any(|j| j.id == id && !j.stop.get()) {
                    this.jobs.retain(|j| j.id != id);
                    cx.notify();
                    return;
                }
                let opened = fetched.and_then(|(stamp, real, data)| {
                    let copy = Copy::create(&remote_path, data)?;
                    (this.launcher)(&editor, &copy.file).map_err(SshError::Local)?;
                    Ok((stamp, real, copy))
                });
                match opened {
                    Ok((stamp, real, copy)) => {
                        this.jobs.retain(|j| j.id != id);
                        let watch = Self::watch(id, copy.mark(), cx);
                        this.codes.push(Session {
                            id,
                            remote: remote_path,
                            real,
                            copy,
                            editor,
                            stamp,
                            status: CodeStatus::Watching,
                            _watch: watch,
                        });
                        cx.notify();
                    }
                    Err(error) => {
                        this.note_lost(&error);
                        // The launcher's text stands on its own.
                        let message = match error {
                            SshError::Local(message) => message,
                            other => other.to_string(),
                        };
                        this.set_job_state(id, TransferState::Failed(message), cx);
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn watch(
        id: u64,
        first: Option<(std::time::SystemTime, u64)>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut seen = first;
            let mut pending = false;
            loop {
                cx.background_executor().timer(POLL).await;
                let alive = this.update(cx, |this, cx| {
                    let Some(session) = this.session(id) else {
                        return false;
                    };
                    if matches!(session.status, CodeStatus::Sending | CodeStatus::Asking) {
                        return true;
                    }
                    let now = session.copy.mark();
                    if now.is_some() && now != seen {
                        // Wait until the editor has finished writing.
                        seen = now;
                        pending = true;
                    } else if pending && now.is_some() {
                        pending = false;
                        session.settle();
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
    }

    /// Shows what would change on the server; the person sends it from there.
    pub(super) fn review(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let keeps = self.keeps();
        let Some(session) = self.session(id) else {
            return;
        };
        let data = match std::fs::read(&session.copy.file) {
            Ok(data) => data,
            Err(error) => {
                session.status = CodeStatus::Failed(t!("копия не читается: {}", io_text(&error)));
                return cx.notify();
            }
        };
        if data == session.copy.synced {
            session.status = CodeStatus::Sent;
            return cx.notify();
        }
        if data.len() as u64 > LIMIT {
            session.status = CodeStatus::Failed(t!("файл стал слишком большим").into());
            return cx.notify();
        }
        session.status = CodeStatus::Asking;
        let expect = Expect::Unchanged(session.stamp, remote::print_of(&session.copy.synced));
        let (known, path) = (session.copy.synced.clone(), session.remote.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (diff, data) = cx
                .background_spawn(async move { (compare(&known, &data), data) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.session(id).is_none() {
                    return;
                }
                let weak = cx.entity().downgrade();
                let back = weak.clone();
                let choices = vec![
                    Choice::new("cancel", t!("Отмена"), Look::Plain, move |_, cx| {
                        let _ = back.update(cx, |this, cx| {
                            if let Some(session) = this.session(id) {
                                session.settle();
                                cx.notify();
                            }
                        });
                    }),
                    Choice::new(
                        "send",
                        t!("Отправить"),
                        Look::Primary,
                        move |window, cx| {
                            let data = data.clone();
                            let _ = weak.update(cx, |this, cx| {
                                this.send(id, data, expect, false, window, cx)
                            });
                        },
                    ),
                ];
                let name = file_name(&path);
                Question::new(
                    t!(
                        "Отправить «{name}» на {server}?",
                        name = name,
                        server = server
                    ),
                    choices,
                )
                .text(vec![path.clone().into()])
                .diff(diff)
                .note(match keeps {
                    true => t!("Прежний файл останется в «Прежних версиях»."),
                    false => t!("Прежний файл не сохранится: это выключено в настройках."),
                })
                .escape(0)
                .open(window, cx);
            });
        })
        .detach();
    }

    fn keeps(&self) -> bool {
        self.versions.as_ref().is_some_and(|versions| versions.on)
    }

    /// Sends `data`, the contents the person has seen, to the server.
    fn send(
        &mut self,
        id: u64,
        data: Vec<u8>,
        expect: Expect,
        in_place: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sftp = self.sftp.clone();
        let keep = Keep::new(&self.versions, cx.background_executor());
        let Some(session) = self.session(id) else {
            return;
        };
        session.status = CodeStatus::Sending;
        let real = session.real.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = remote::save(sftp, real, data.clone(), expect, in_place, keep).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Saved::Failed(error) = &outcome {
                    this.note_lost(error);
                }
                let Some(session) = this.session(id) else {
                    return;
                };
                match outcome {
                    Saved::Done(stamp) => {
                        session.stamp = stamp;
                        session.copy.synced = data;
                        // The editor may have saved again meanwhile.
                        session.status = CodeStatus::Sent;
                        session.settle();
                        let path = session.remote.clone();
                        this.refresh(cx);
                        cx.emit(FilesEvent::Written { path });
                    }
                    Saved::Changed => {
                        session.status = CodeStatus::Asking;
                        this.look_at_conflict(id, data, window, cx);
                    }
                    Saved::NeedsInPlace => {
                        session.status = CodeStatus::Asking;
                        this.ask_code_in_place(id, data, expect, window, cx);
                    }
                    Saved::Failed(error) => session.status = CodeStatus::Failed(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn not_sent(&mut self, id: u64, why: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.session(id) {
            session.status = CodeStatus::Failed(why.into());
            cx.notify();
        }
    }

    /// Fetches what is on the server now, to show it against `data`.
    fn look_at_conflict(
        &mut self,
        id: u64,
        data: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sftp = self.sftp.clone();
        let Some(real) = self.session(id).map(|s| s.real.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let theirs = match remote::look(&sftp, &real, LIMIT).await {
                Ok(theirs) => theirs,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.note_lost(&error);
                        this.not_sent(id, &error.to_string(), cx);
                    });
                    return;
                }
            };
            // The same text got there by another way: nothing to ask about.
            if let Some((stamp, _)) = theirs.as_ref().filter(|(_, theirs)| *theirs == data) {
                let stamp = *stamp;
                let _ = this.update(cx, |this, cx| {
                    if let Some(session) = this.session(id) {
                        session.stamp = stamp;
                        session.copy.synced = data;
                        session.status = CodeStatus::Sent;
                        session.settle();
                        cx.notify();
                    }
                });
                return;
            }
            let expect = Expect::shown(&theirs);
            let gone = theirs.is_none();
            let (diff, data) = cx
                .background_spawn(async move {
                    let theirs = theirs.map(|(_, theirs)| theirs).unwrap_or_default();
                    (compare(&theirs, &data), data)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.ask_code_conflict(id, data, expect, gone, diff, window, cx)
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_code_conflict(
        &mut self,
        id: u64,
        data: Vec<u8>,
        expect: Expect,
        gone: bool,
        diff: Diff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((name, editor)) = self
            .session(id)
            .map(|s| (file_name(&s.remote).to_string(), s.editor.name.clone()))
        else {
            return;
        };
        let keeps = self.keeps();
        let this = cx.entity().downgrade();
        let (a, b, c) = (this.clone(), this.clone(), this);
        let mut choices = vec![
            Choice::new("cancel", t!("Отмена"), Look::Plain, move |_, cx| {
                let _ = a.update(cx, |this, cx| {
                    this.not_sent(id, t!("Файл на сервере изменился после открытия"), cx)
                });
            }),
            Choice::new(
                "overwrite",
                t!("Перезаписать"),
                Look::Danger,
                move |window, cx| {
                    let data = data.clone();
                    let _ = c.update(cx, |this, cx| {
                        this.send(id, data, expect, false, window, cx)
                    });
                },
            ),
        ];
        if gone {
            return Question::new(t!("«{name}» удалён на сервере", name = name), choices)
                .text(vec![
                    t!(
                        "После открытия в {editor} файл на сервере удалили.",
                        editor = editor
                    )
                    .into(),
                    t!("«Перезаписать» создаст его заново из твоего файла.").into(),
                ])
                .escape(0)
                .open(window, cx);
        }
        choices.insert(
            1,
            Choice::new(
                "reload",
                t!("Взять с сервера"),
                Look::Plain,
                move |_, cx| {
                    let _ = b.update(cx, |this, cx| this.take_server_copy(id, cx));
                },
            ),
        );
        Question::new(t!("«{name}» изменён на сервере", name = name), choices)
            .text(vec![
                t!(
                    "После открытия в {editor} файл на сервере изменился: его сохранили из \
                     другого редактора или изменил кто-то другой. Ниже видно, что изменится \
                     на сервере, если перезаписать его твоим файлом.",
                    editor = editor
                )
                .into(),
                t!(
                    "«Взять с сервера» заменит твой файл в {editor} нынешним с сервера.",
                    editor = editor
                )
                .into(),
            ])
            .diff(diff)
            .note(match keeps {
                true => t!("Заменённый файл останется в «Прежних версиях»."),
                false => t!("Заменённый файл пропадёт: хранение прежних версий выключено."),
            })
            .escape(0)
            .open(window, cx);
    }

    fn ask_code_in_place(
        &mut self,
        id: u64,
        data: Vec<u8>,
        expect: Expect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.session(id).map(|s| file_name(&s.remote).to_string()) else {
            return;
        };
        let this = cx.entity().downgrade();
        let (a, b) = (this.clone(), this);
        let choices = vec![
            Choice::new("cancel", t!("Отмена"), Look::Plain, move |_, cx| {
                let _ = a.update(cx, |this, cx| {
                    this.not_sent(id, t!("Запись прямо в файл отменена"), cx)
                });
            }),
            Choice::new(
                "in-place",
                t!("Записать напрямую"),
                Look::Danger,
                move |window, cx| {
                    let data = data.clone();
                    let _ = b.update(cx, |this, cx| this.send(id, data, expect, true, window, cx));
                },
            ),
        ];
        Question::new(t!("Записать прямо в файл?"), choices)
            .text(vec![
                t!("«{name}» нельзя заменить безопасно.", name = name).into(),
                t!("Если связь оборвётся во время записи, файл на сервере останется неполным.")
                    .into(),
            ])
            .escape(0)
            .open(window, cx);
    }

    fn take_server_copy(&mut self, id: u64, cx: &mut Context<Self>) {
        let sftp = self.sftp.clone();
        let keep = Keep::new(&self.versions, cx.background_executor());
        let Some((real, file)) = self
            .session(id)
            .map(|s| (s.real.clone(), s.copy.file.clone()))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let fetched = async {
                let entry = remote::resolve_link(&sftp, &real).await?;
                let data = sftp.read_file(entry.path.clone(), LIMIT).await?;
                // The changes given up here can be found among the versions.
                if let Some(keep) = keep {
                    let local = |error: std::io::Error| SshError::Local(io_text(&error));
                    let mine = std::fs::read(&file).map_err(local)?;
                    keep.store(real.clone(), mine).await.map_err(local)?;
                }
                Ok::<_, SshError>((Stamp::from(&entry), data))
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(session) = this.session(id) else {
                    return;
                };
                let written = fetched.and_then(|(stamp, data)| {
                    std::fs::write(&session.copy.file, &data)
                        .map_err(|error| SshError::Local(error.to_string()))?;
                    session.copy.synced = data;
                    session.stamp = stamp;
                    Ok(())
                });
                session.status = match written {
                    Ok(()) => CodeStatus::Watching,
                    Err(error) => CodeStatus::Failed(error.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Stops watching a file, after a warning if something is still unsent.
    pub(super) fn close_code(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else {
            return;
        };
        if session.copy.is_synced() {
            self.codes.retain(|s| s.id != id);
            return cx.notify();
        }
        let kept = session.copy.file.display().to_string();
        let name = file_name(&session.remote).to_string();
        let this = cx.entity().downgrade();
        let stop = Choice::new(
            "stop",
            t!("Не отправлять"),
            Look::Danger,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.codes.retain(|s| s.id != id);
                    cx.notify();
                });
            },
        );
        Question::new(
            t!("Прекратить следить за «{name}»?", name = name),
            vec![Choice::cancel(), stop],
        )
        .text(vec![
            t!("Не все изменения отправлены на сервер. Копия останется на этом компьютере:").into(),
            kept.into(),
        ])
        .open(window, cx);
    }
}
