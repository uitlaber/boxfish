//! "Earlier versions": what a file held before it was changed from here, and
//! the way back to it.

use super::{FilesEvent, FilesPanel};
use crate::dialogs::{Choice, Look, Question};
use crate::diff::{Diff, compare};
use crate::paths::{file_name, size_text};
use crate::remote::{self, Expect, Keep, Saved};
use crate::transfers::{TransferKind, TransferState};
use crate::version_view::{Changes, VersionView, Whole};
use boxfish_core::{ssh::SshError, text::io_text, versions::Version};
use gpui_kit::{
    component::{ActiveTheme as _, Sizable as _, WindowExt as _, button::Button, h_flex, v_flex},
    *,
};
use jiff::{Timestamp, tz::TimeZone};

/// What is on the server now may have grown.
const LIMIT: u64 = 50 * 1024 * 1024;
/// Rows in the list; older versions are rarely what is looked for.
const SHOWN: usize = 100;

/// The file whose versions are on screen.
#[derive(Clone)]
struct Target {
    /// As the tree shows it.
    path: String,
    /// The same with links followed: what is written.
    real: String,
}

fn time_text(time_ms: u64) -> String {
    let Ok(time) = Timestamp::from_millisecond(time_ms as i64) else {
        return String::new();
    };
    let time = time.to_zoned_datetime(TimeZone::system());
    time.strftime(t!("%d.%m.%Y %H:%M:%S")).to_string()
}

impl FilesPanel {
    pub(super) fn show_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.tree.cursor().filter(|entry| !entry.opens_as_dir());
        if let Some(path) = file.map(|entry| entry.path.clone()) {
            self.versions_of(path, window, cx);
        }
    }

    pub(super) fn versions_of(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(versions) = self.versions.clone() else {
            return;
        };
        if self.disconnected.is_some() {
            return;
        }
        let sftp = self.sftp.clone();
        cx.spawn_in(window, async move |this, cx| {
            let real = remote::resolve_link(&sftp, &path).await;
            let found = match real {
                Ok(entry) => {
                    let real = entry.path;
                    let target = Target {
                        path: path.clone(),
                        real: real.clone(),
                    };
                    let list = cx.background_spawn(async move { versions.list(&real) });
                    Ok((target, list.await))
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| match found {
                Ok((target, list)) => this.list_versions(target, list, window, cx),
                Err(error) => {
                    this.note_lost(&error);
                    let name = SharedString::from(file_name(&path).to_string());
                    this.fail(TransferKind::Other, name, error.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn list_versions(
        &mut self,
        target: Target,
        mut list: Vec<Version>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = t!("Прежние версии «{}»", file_name(&target.path));
        let close = Choice::new("close", t!("Закрыть"), Look::Plain, |_, _| {});
        let question = Question::new(title, vec![close]);
        if list.is_empty() {
            let text = t!(
                "Пока ни одной. Прежний файл сохраняется здесь на 30 дней, когда ты \
                        меняешь его в редакторе Boxfish или отправляешь из внешнего."
            );
            return question.text(vec![text.into()]).open(window, cx);
        }
        list.truncate(SHOWN);
        let this = cx.entity().downgrade();
        let all = list.clone();
        question
            .body(move |_, cx| {
                let rows = list.iter().enumerate().map(|(at, version)| {
                    let (this, target, version) = (this.clone(), target.clone(), version.clone());
                    let view = {
                        let (this, target) = (this.clone(), target.clone());
                        let (version, all) = (version.clone(), all.clone());
                        Button::new(SharedString::from(format!("view-{at}")))
                            .small()
                            .label(t!("Посмотреть"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let (this, target) = (this.clone(), target.clone());
                                let (version, all) = (version.clone(), all.clone());
                                window.defer(cx, move |window, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        this.view_version(target, version, all, window, cx)
                                    });
                                });
                            })
                    };
                    h_flex()
                        // In a narrow window the buttons go to a second line.
                        .flex_wrap()
                        .gap_x_3()
                        .gap_y_1()
                        .py_1()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w(px(200.))
                                .justify_between()
                                .gap_3()
                                .child(time_text(version.time_ms))
                                .child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(size_text(version.size)),
                                ),
                        )
                        .child(
                            h_flex().gap_2().child(view).child(
                                Button::new(SharedString::from(format!("version-{at}")))
                                    .small()
                                    .label(t!("Вернуть…"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let (this, target) = (this.clone(), target.clone());
                                        let version = version.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.look_at_version(target, version, window, cx)
                                            });
                                        });
                                    }),
                            ),
                        )
                });
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("Время, когда эту версию заменила следующая.")),
                    )
                    .child(
                        v_flex()
                            .id("versions")
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .into_any_element()
            })
            .open(window, cx);
    }

    /// Opens a version to read; nothing is written anywhere.
    fn view_version(
        &mut self,
        target: Target,
        version: Version,
        list: Vec<Version>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let stored = version.clone();
            let read = cx.background_spawn(async move {
                let old = stored.read()?;
                let whole = Whole::new(&old);
                Ok::<_, std::io::Error>((old, whole))
            });
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok((old, whole)) => {
                    this.show_version(target, version, list, old, whole, window, cx)
                }
                Err(error) => {
                    let name = SharedString::from(file_name(&target.path).to_string());
                    let text = t!("прежняя версия не читается: {}", io_text(&error));
                    this.fail(
                        TransferKind::Other,
                        name,
                        SshError::Local(text).to_string(),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn show_version(
        &mut self,
        target: Target,
        version: Version,
        list: Vec<Version>,
        old: Vec<u8>,
        whole: Whole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = t!(
            "Версия «{name}» до {time}",
            name = file_name(&target.path),
            time = time_text(version.time_ms)
        );
        let exact = whole.exact.clone();
        let view = cx.new(|cx| VersionView::new(whole, window, cx));

        let shown = view.downgrade();
        let copyable = exact.is_some();
        let copy = Choice::new(
            "copy",
            t!("Скопировать"),
            Look::Plain,
            move |_, cx| {
                if let Some(text) = &exact {
                    let _ = shown.update(cx, |view, cx| view.copy(text, cx));
                }
            },
        )
        .stays()
        .disabled(!copyable);
        let this = cx.entity().downgrade();
        let restore = {
            let (this, target) = (this.clone(), target.clone());
            Choice::new(
                "version-restore",
                t!("Вернуть…"),
                Look::Plain,
                move |window, cx| {
                    let (target, version) = (target.clone(), version.clone());
                    let _ = this.update(cx, |this, cx| {
                        this.look_at_version(target, version, window, cx)
                    });
                },
            )
        };
        let back = {
            let target = target.clone();
            Choice::new("back", t!("Назад"), Look::Plain, move |window, cx| {
                let (target, list) = (target.clone(), list.clone());
                let _ = this.update(cx, |this, cx| this.list_versions(target, list, window, cx));
            })
        };
        let close = Choice::new("close", t!("Закрыть"), Look::Plain, |_, _| {});
        let body = view.clone();
        Question::new(title, vec![copy, restore, back, close])
            .body(move |_, _| body.clone().into_any_element())
            .wide()
            .open(window, cx);
        self.compare_with_server(target.real, old, view.downgrade(), cx);
    }

    /// Reads the server's file for the open version; the version is on screen
    /// already and stays there if this fails.
    fn compare_with_server(
        &mut self,
        real: String,
        old: Vec<u8>,
        view: WeakEntity<VersionView>,
        cx: &mut Context<Self>,
    ) {
        let sftp = self.sftp.clone();
        cx.spawn(async move |this, cx| {
            let changes = match remote::look(&sftp, &real, LIMIT).await {
                Ok(Some((_, now))) => {
                    cx.background_spawn(async move { Changes::between(&now, &old) })
                        .await
                }
                Ok(None) => Changes::Unknown(t!("файла на сервере сейчас нет").into()),
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.note_lost(&error);
                        cx.notify();
                    });
                    Changes::Unknown(error.to_string().into())
                }
            };
            let _ = view.update(cx, |view, cx| view.set_changes(changes, cx));
        })
        .detach();
    }

    /// Reads the version and the file as it is, to show what would change.
    fn look_at_version(
        &mut self,
        target: Target,
        version: Version,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sftp = self.sftp.clone();
        cx.spawn_in(window, async move |this, cx| {
            let stored = version.clone();
            let old = cx.background_spawn(async move { stored.read() }).await;
            let seen = async {
                let old = old.map_err(|error| {
                    SshError::Local(t!("прежняя версия не читается: {}", io_text(&error)))
                })?;
                Ok::<_, SshError>((old, remote::look(&sftp, &target.real, LIMIT).await?))
            };
            let seen = match seen.await {
                Ok((old, now)) => {
                    let expect = Expect::shown(&now);
                    let diff = cx.background_spawn(async move {
                        let now = now.map(|(_, now)| now).unwrap_or_default();
                        compare(&now, &old)
                    });
                    Ok((expect, diff.await))
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| match seen {
                Ok((expect, diff)) => this.ask_restore(target, version, expect, diff, window, cx),
                Err(error) => {
                    this.note_lost(&error);
                    let name = SharedString::from(file_name(&target.path).to_string());
                    this.fail(TransferKind::Other, name, error.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn ask_restore(
        &mut self,
        target: Target,
        version: Version,
        expect: Expect,
        diff: Diff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = file_name(&target.path).to_string();
        let now = match self.versions.as_ref().is_some_and(|versions| versions.on) {
            true => t!("То, что в файле сейчас, тоже сохранится в прежних версиях."),
            false => {
                t!(
                    "То, что в файле сейчас, пропадёт: хранение прежних версий выключено в настройках."
                )
            }
        };
        let text = t!(
            "Файл на сервере {} станет таким, каким был до {}.",
            self.server,
            time_text(version.time_ms)
        );
        let this = cx.entity().downgrade();
        let restore = Choice::new(
            "restore",
            t!("Вернуть"),
            Look::Danger,
            move |window, cx| {
                let (target, version) = (target.clone(), version.clone());
                let _ = this.update(cx, |this, cx| {
                    this.restore(target, version, expect, false, window, cx)
                });
            },
        );
        Question::new(
            t!("Вернуть прежний «{name}»?", name = name),
            vec![Choice::cancel(), restore],
        )
        .text(vec![text.into()])
        .diff(diff)
        .note(now)
        .open(window, cx);
    }

    fn restore(
        &mut self,
        target: Target,
        version: Version,
        expect: Expect,
        in_place: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = SharedString::from(file_name(&target.path).to_string());
        let id = self.add_job(TransferKind::Upload, name, version.size);
        let sftp = self.sftp.clone();
        let keep = Keep::new(&self.versions, cx.background_executor());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let stored = version.clone();
            let data = cx.background_spawn(async move { stored.read() }).await;
            let outcome = match data {
                Ok(data) => {
                    let real = target.real.clone();
                    remote::save(sftp, real, data, expect, in_place, keep).await
                }
                Err(error) => Saved::Failed(SshError::Local(t!(
                    "прежняя версия не читается: {}",
                    io_text(&error)
                ))),
            };
            let _ = this.update_in(cx, |this, window, cx| match outcome {
                Saved::Done(_) => {
                    this.set_job_state(id, TransferState::Done, cx);
                    this.refresh(cx);
                    cx.emit(FilesEvent::Written { path: target.path });
                }
                Saved::NeedsInPlace => {
                    this.dismiss_job(id, cx);
                    this.ask_restore_in_place(target, version, expect, window, cx);
                }
                Saved::Changed => {
                    let text =
                        t!("файл на сервере только что изменился, посмотри ещё раз").to_string();
                    this.set_job_state(id, TransferState::Failed(text), cx);
                }
                Saved::Failed(error) => {
                    this.note_lost(&error);
                    this.set_job_state(id, TransferState::Failed(error.to_string()), cx);
                }
            });
        })
        .detach();
    }

    fn dismiss_job(&mut self, id: u64, cx: &mut Context<Self>) {
        self.jobs.retain(|job| job.id != id);
        cx.notify();
    }

    fn ask_restore_in_place(
        &mut self,
        target: Target,
        version: Version,
        expect: Expect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = file_name(&target.path).to_string();
        let this = cx.entity().downgrade();
        let write = Choice::new(
            "in-place",
            t!("Записать напрямую"),
            Look::Danger,
            move |window, cx| {
                let (target, version) = (target.clone(), version.clone());
                let _ = this.update(cx, |this, cx| {
                    this.restore(target, version, expect, true, window, cx)
                });
            },
        );
        Question::new(t!("Записать прямо в файл?"), vec![Choice::cancel(), write])
            .text(vec![
                t!("«{name}» нельзя заменить безопасно.", name = name).into(),
                t!("Если связь оборвётся во время записи, файл на сервере останется неполным.")
                    .into(),
            ])
            .open(window, cx);
    }
}
