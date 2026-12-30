//! "Права доступа": who may read, write and run one file or folder.

use super::FilesPanel;
use crate::transfers::TransferKind;
use boxfish_core::ssh::{FileAccess, mode_text};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

const CELL: f32 = 64.;

/// `755`, or `4755` when a special bit is set.
fn number(mode: u32) -> String {
    format!("{mode:03o}")
}

fn parse(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text.chars().all(|c| ('0'..='7').contains(&c));
    (digits && (3..=4).contains(&text.len()))
        .then(|| u32::from_str_radix(text, 8).ok())
        .flatten()
}

struct RightsForm {
    panel: WeakEntity<FilesPanel>,
    path: String,
    was: FileAccess,
    mode: u32,
    /// The number typed is not one yet.
    wrong: bool,
    input: Entity<InputState>,
    /// Names of the owner and the group, or their numbers.
    owner: SharedString,
    group: SharedString,
    back: FocusHandle,
    _watch: Subscription,
    _names: Task<()>,
}

impl RightsForm {
    fn can_save(&self) -> bool {
        !self.wrong && self.mode != self.was.mode
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        let mode = parse(&self.input.read(cx).value());
        self.wrong = mode.is_none();
        self.mode = mode.unwrap_or(self.mode);
        cx.notify();
    }

    fn turn(&mut self, bit: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.mode ^= bit;
        self.wrong = false;
        let text = number(self.mode);
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        cx.notify();
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        window.focus(&self.back, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save() {
            return;
        }
        let (path, mode) = (self.path.clone(), self.mode);
        let _ = self
            .panel
            .update(cx, |panel, cx| panel.set_mode(path, mode, cx));
        self.close(window, cx);
    }

    fn footer(form: &Entity<Self>, cx: &App) -> DialogFooter {
        let (cancel, save) = (form.clone(), form.clone());
        DialogFooter::new()
            .gap_2()
            .child(Button::new("rights-cancel").label(t!("Отмена")).on_click(
                move |_, window, cx| cancel.update(cx, |form, cx| form.close(window, cx)),
            ))
            .child(
                Button::new("rights-save")
                    .primary()
                    .label(t!("Сохранить"))
                    .disabled(!form.read(cx).can_save())
                    .on_click(move |_, window, cx| {
                        save.update(cx, |form, cx| form.save(window, cx))
                    }),
            )
    }
}

impl Render for RightsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let who = [
            ("owner", t!("Владелец")),
            ("group", t!("Группа")),
            ("others", t!("Остальные")),
        ];
        let (dim, border) = (cx.theme().muted_foreground, cx.theme().border);
        let small = |text: SharedString| div().text_size(px(13.)).text_color(dim).child(text);
        let cell = || h_flex().flex_none().w(px(CELL)).justify_center();
        // Running a folder means entering it.
        let what = [
            ("read", t!("Чтение")),
            ("write", t!("Запись")),
            (
                "run",
                if self.was.dir {
                    t!("Вход##folder")
                } else {
                    t!("Запуск")
                },
            ),
        ];
        let line = || {
            h_flex()
                .w_full()
                .py(px(8.))
                .border_b_1()
                .border_color(border)
        };
        let head = line()
            .child(div().flex_1())
            .children(what.map(|(_, name)| cell().child(small(name.into()))));
        let rows = who.iter().enumerate().map(|(row, (who_id, who))| {
            let boxes = what.iter().enumerate().map(|(at, (what_id, name))| {
                let bit = 0o400 >> (row * 3 + at);
                cell().child(
                    Checkbox::new(SharedString::from(format!("rights-{who_id}-{what_id}")))
                        .accessibility_label(format!("{who}: {name}"))
                        .checked(self.mode & bit != 0)
                        .on_click(cx.listener(move |this, _: &bool, window, cx| {
                            this.turn(bit, window, cx)
                        })),
                )
            });
            line()
                .child(div().flex_1().min_w_0().child(*who))
                .children(boxes.collect::<Vec<_>>())
        });
        let belongs = |id: &'static str, label: &'static str, name: &SharedString| {
            h_flex()
                .gap_3()
                .child(small(label.into()))
                .child(div().flex_1())
                .child(
                    div()
                        .id(id)
                        .test_support()
                        .aria_label(name.clone())
                        .min_w_0()
                        .truncate()
                        .child(name.clone()),
                )
        };
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .text_size(px(14.))
            .child(
                div()
                    .font_family(mono.clone())
                    .text_size(px(12.5))
                    .text_color(dim)
                    .child(self.path.clone()),
            )
            .child(head)
            .children(rows.collect::<Vec<_>>())
            .child(
                h_flex()
                    .gap_2()
                    .py_3()
                    .border_b_1()
                    .border_color(border)
                    .child(small(t!("Числом").into()))
                    .child(
                        div().w(px(72.)).font_family(mono.clone()).child(
                            Input::new(&self.input)
                                .id("rights-number")
                                .aria_label(t!("Права числом")),
                        ),
                    )
                    .map(|this| match self.wrong {
                        true => this.child(
                            div()
                                .text_size(px(13.))
                                .text_color(cx.theme().danger)
                                .child(t!("Три или четыре цифры от 0 до 7")),
                        ),
                        false => this.child(small(mode_text(self.mode).into()).font_family(mono)),
                    }),
            )
            .child(
                v_flex()
                    .pt_3()
                    .gap_2()
                    .child(belongs("rights-user", t!("Владелец"), &self.owner))
                    .child(belongs("rights-of-group", t!("Группа"), &self.group)),
            )
    }
}

impl FilesPanel {
    pub(super) fn show_rights(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.tree.cursor().cloned() else {
            return;
        };
        if self.disconnected.is_some() {
            return;
        }
        // Asked anew: the list may be old, and it does not tell the owner.
        let path = entry.path.clone();
        let local = self.local;
        if local && !cfg!(target_os = "macos") {
            return;
        }
        let sftp = self.sftp.clone();
        let access = cx.background_spawn(async move {
            #[cfg(target_os = "macos")]
            if local {
                return local_access(&path);
            }
            sftp.access(path).await
        });
        self.rights = Some(cx.spawn_in(window, async move |this, cx| {
            let access = access.await;
            let _ = this.update_in(cx, |this, window, cx| match access {
                Ok(access) => this.ask_rights(entry.path.clone(), access, window, cx),
                Err(error) => {
                    this.note_lost(&error);
                    let name = entry.name.clone();
                    this.fail(TransferKind::Other, name, error.to_string(), cx);
                }
            });
        }));
    }

    fn ask_rights(
        &mut self,
        path: String,
        access: FileAccess,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let number_of = |id: Option<u32>| match id {
            Some(id) => SharedString::from(id.to_string()),
            None => t!("неизвестно").into(),
        };
        let names = (!self.local).then(|| self.sftp.owner_names(&access));
        let panel = cx.weak_entity();
        let back = self.focus.clone();
        let form = cx.new(|cx| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(number(access.mode)));
            let watch = cx.subscribe_in(
                &input,
                window,
                |this: &mut RightsForm, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    InputEvent::Change => this.typed(cx),
                    _ => {}
                },
            );
            // The numbers stay when the server does not know the names.
            let names = cx.spawn(async move |this: WeakEntity<RightsForm>, cx| {
                let Some(names) = names else {
                    return;
                };
                let Ok((owner, group)) = names.await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.owner = owner.map_or(this.owner.clone(), Into::into);
                    this.group = group.map_or(this.group.clone(), Into::into);
                    cx.notify();
                });
            });
            RightsForm {
                panel,
                path,
                mode: access.mode,
                wrong: false,
                input,
                owner: number_of(access.uid),
                group: number_of(access.gid),
                was: access,
                back,
                _watch: watch,
                _names: names,
            }
        });
        let input = form.read(cx).input.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .title(t!("Права доступа"))
                .w(px(440.))
                .close_button(false)
                .child(form.clone())
                .footer(RightsForm::footer(&form, cx))
                // Enter belongs to the field and the buttons.
                .on_ok(|_, _, _| false)
        });
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn set_mode(&mut self, path: String, mode: u32, cx: &mut Context<Self>) {
        let local = self.local;
        if local && !cfg!(target_os = "macos") {
            return;
        }
        let sftp = self.sftp.clone();
        let target = path.clone();
        let work = cx.background_spawn(async move {
            #[cfg(target_os = "macos")]
            if local {
                return local_mode(&target, mode);
            }
            sftp.set_mode(target, mode).await
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.note_lost(&error);
                    let name = crate::paths::file_name(&path).to_string();
                    this.fail(
                        TransferKind::Other,
                        name,
                        t!("Права не изменены: {error}", error = error),
                        cx,
                    );
                }
                // A folder may have become readable, or stopped being so.
                this.reload(&path, cx);
                this.reload(crate::paths::parent(&path), cx);
            });
        })
        .detach();
    }
}

#[cfg(target_os = "macos")]
fn local_access(path: &str) -> Result<FileAccess, super::SshError> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).map_err(super::mutations::failure)?;
    Ok(FileAccess {
        mode: meta.mode() & 0o7777,
        dir: meta.is_dir(),
        uid: Some(meta.uid()),
        gid: Some(meta.gid()),
    })
}

#[cfg(target_os = "macos")]
fn local_mode(path: &str, mode: u32) -> Result<(), super::SshError> {
    let path = std::ffi::CString::new(path).map_err(|_| super::SshError::NotFound(path.into()))?;
    // SAFETY: the string is NUL terminated. lchmod acts on this entry only,
    // even if a symlink has appeared since the dialog opened.
    if unsafe { libc::lchmod(path.as_ptr(), mode as libc::mode_t) } != 0 {
        return Err(super::mutations::failure(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{number, parse};

    #[test]
    fn a_mode_is_three_or_four_octal_digits() {
        assert_eq!(parse("755"), Some(0o755));
        assert_eq!(parse(" 4755 "), Some(0o4755));
        for wrong in ["", "75", "789", "07555", "+75", "rwx"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
        assert_eq!(number(0o44), "044");
        assert_eq!(number(0o1777), "1777");
    }
}
