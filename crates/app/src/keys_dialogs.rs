//! The dialog that adds a key from a file or from pasted text, or makes one.
//!
//! The text of a key is shown only while it is being pasted; closing the dialog
//! clears it and the password.

use crate::{
    app::Boxfish,
    keys_page::{Copied, backup_hint, key_square, public_box, said},
    widgets::field,
};
use boxfish_core::{
    kept::{self, Added, KeptKey, KeyError, KeyInfo, NewKind},
    model::HostId,
    secrets,
    ssh::SecretText,
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        spinner::Spinner,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{path::PathBuf, time::Duration};

/// Typing goes on: look at the text once it rests.
const REST: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    File,
    Paste,
    Create,
}

pub struct KeyForm {
    app: WeakEntity<Boxfish>,
    source: Source,
    /// The host that is to sign in with the key.
    host: Option<HostId>,
    name: Entity<InputState>,
    /// The name put there by the form; a typed one is left alone.
    suggested: String,
    text: Entity<TextareaState>,
    /// The chosen file and what it holds; never shown.
    file: Option<(String, SecretText)>,
    password: Entity<InputState>,
    kind: NewKind,
    info: Option<Result<KeyInfo, KeyError>>,
    looking: Option<Task<()>>,
    /// The key is being made or kept.
    busy: bool,
    making: Option<Task<()>>,
    problem: Option<SharedString>,
    /// The key that was just made.
    created: Option<KeptKey>,
    copied: Copied,
    _watch: Vec<Subscription>,
}

/// Opens the dialog; a file is chosen first.
pub fn add_key(
    app: &mut Boxfish,
    source: Source,
    host: Option<HostId>,
    window: &mut Window,
    cx: &mut Context<Boxfish>,
) {
    if app.kept_keys().is_none() {
        return;
    }
    if source != Source::File {
        return open(app, source, host, window, cx);
    }
    let answer = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(t!("Выбрать ключ").into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = answer.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        this.update_in(cx, |this, window, cx| {
            add_key_file(this, path, host, window, cx)
        })
        .ok();
    })
    .detach();
}

/// The dialog for a chosen file, which is read aside.
pub fn add_key_file(
    app: &mut Boxfish,
    path: PathBuf,
    host: Option<HostId>,
    window: &mut Window,
    cx: &mut Context<Boxfish>,
) {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    open(app, Source::File, host, window, cx);
    let Some(form) = app.keys.form.upgrade() else {
        return;
    };
    form.update(cx, |form, cx| {
        form.busy = true;
        form.making = Some(cx.spawn_in(window, async move |this, cx| {
            let read = kept::aside(move || kept::read_file(&path)).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match read {
                    Ok(Ok(text)) => {
                        this.file = Some((name, text));
                        this.look(window, cx);
                    }
                    Ok(Err(error)) => this.problem = Some(error.to_string().into()),
                    Err(error) => this.problem = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
    });
}

fn open(
    app: &mut Boxfish,
    source: Source,
    host: Option<HostId>,
    window: &mut Window,
    cx: &mut Context<Boxfish>,
) {
    let weak = cx.weak_entity();
    let form = cx.new(|cx| KeyForm::new(weak, source, host, window, cx));
    app.keys.form = form.downgrade();
    let focus = match source {
        Source::Paste | Source::Create => Some(form.read(cx).name.clone()),
        Source::File => None,
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = match (form.read(cx).source, form.read(cx).created.is_some()) {
            (_, true) => t!("Ключ создан"),
            (Source::Create, _) => t!("Создать ключ"),
            _ => t!("Новый ключ"),
        };
        let closing = form.clone();
        dialog
            .title(title)
            .w(px(440.))
            // A stray click must not lose what was pasted.
            .overlay_closable(false)
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .on_close(move |_, window, cx| closing.update(cx, |form, cx| form.clear(window, cx)))
    });
    if let Some(focus) = focus {
        focus.update(cx, |input, cx| input.focus(window, cx));
    }
}

impl KeyForm {
    fn new(
        app: WeakEntity<Boxfish>,
        source: Source,
        host: Option<HostId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Например, Рабочий")));
        let password = cx.new(|cx| {
            let input = InputState::new(window, cx).masked(true);
            match source {
                Source::Create => input.placeholder(t!("Не обязательно")),
                _ => input,
            }
        });
        let text = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("-----BEGIN OPENSSH PRIVATE KEY-----")
        });
        let enter =
            |this: &mut Self, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            };
        let watch = vec![
            cx.subscribe_in(
                &name,
                window,
                move |this, _, event: &InputEvent, window, cx| enter(this, event, window, cx),
            ),
            cx.subscribe_in(
                &password,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) && this.source != Source::Create {
                        this.look(window, cx);
                    }
                    enter(this, event, window, cx)
                },
            ),
            cx.subscribe_in(&text, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.look(window, cx);
                }
            }),
        ];
        Self {
            app,
            source,
            host,
            name,
            suggested: String::new(),
            text,
            file: None,
            password,
            kind: NewKind::Ed25519,
            info: None,
            looking: None,
            busy: false,
            making: None,
            problem: None,
            created: None,
            copied: Copied::default(),
            _watch: watch,
        }
    }

    /// Nothing secret stays in the fields, and no key is made from here on.
    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.making = None;
        self.looking = None;
        self.file = None;
        self.info = None;
        self.password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.text
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn key_text(&self, cx: &App) -> Option<SecretText> {
        match self.source {
            Source::File => self.file.as_ref().map(|(_, text)| text.clone()),
            _ => {
                let text = self.text.read(cx).value();
                (!text.trim().is_empty()).then(|| SecretText::from(text.as_ref()))
            }
        }
    }

    fn typed_password(&self, cx: &App) -> Option<SecretText> {
        let value = self.password.read(cx).value();
        (!value.is_empty()).then(|| SecretText::from(value.as_ref()))
    }

    /// Says what the text holds, without keeping it.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        let Some(text) = self.key_text(cx) else {
            self.info = None;
            self.looking = None;
            return cx.notify();
        };
        let password = self.typed_password(cx);
        self.looking = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let info = kept::aside(move || kept::inspect(&text, password.as_ref())).await;
            this.update_in(cx, |this, window, cx| {
                if let Ok(info) = info {
                    this.suggest_name(info.as_ref().ok(), window, cx);
                    this.info = Some(info);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The comment of the key, else the name of its file.
    fn suggest_name(
        &mut self,
        info: Option<&KeyInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.name.read(cx).value() != self.suggested.as_str() {
            return;
        }
        let comment = info.map(|info| info.comment.clone()).unwrap_or_default();
        let name = match (&self.file, comment.is_empty()) {
            (_, false) => comment,
            (Some((file, _)), true) => file.clone(),
            (None, true) => return,
        };
        self.suggested.clone_from(&name);
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.created.is_some() {
            return;
        }
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.problem = Some(KeyError::NoName.to_string().into());
            return cx.notify();
        }
        let password = self.typed_password(cx);
        self.problem = None;
        if self.source == Source::Create {
            self.busy = true;
            let kind = self.kind;
            let made = name.clone();
            let given = password.clone();
            // Held by the form: closing the dialog drops it before anything is
            // kept.
            self.making = Some(cx.spawn_in(window, async move |this, cx| {
                let text = kept::aside(move || kept::new_key(&made, kind, given.as_ref())).await;
                this.update_in(cx, |this, window, cx| match text {
                    Ok(Ok(text)) => this.keep(name, text, password, window, cx),
                    Ok(Err(error)) => this.failed(error.to_string(), cx),
                    Err(error) => this.failed(error.to_string(), cx),
                })
                .ok();
            }));
            return cx.notify();
        }
        let Some(text) = self.key_text(cx) else {
            return;
        };
        self.busy = true;
        self.keep(name, text, password, window, cx);
        cx.notify();
    }

    fn failed(&mut self, problem: String, cx: &mut Context<Self>) {
        self.busy = false;
        self.problem = Some(problem.into());
        cx.notify();
    }

    /// Keeps the key. The window waits for it, not this dialog: the list learns
    /// of the key also when the dialog is closed meanwhile.
    fn keep(
        &mut self,
        name: String,
        text: SecretText,
        password: Option<SecretText>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let env = app.read(cx).connect_env.clone();
        let Some(keys) = env.keys else {
            return;
        };
        let (form, host, app) = (cx.weak_entity(), self.host.clone(), self.app.clone());
        window
            .spawn(cx, async move |cx| {
                let added = match env.secrets {
                    Some(store) => {
                        secrets::aside(&store, move |store, _| {
                            Ok(keys.add(&name, &text, password.as_ref(), Some(store)))
                        })
                        .await
                    }
                    None => {
                        kept::aside(move || keys.add(&name, &text, password.as_ref(), None)).await
                    }
                };
                let added = match added {
                    Ok(added) => added.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                cx.update(|window, cx| {
                    app.update(cx, |app, cx| app.key_added(added, form, host, window, cx))
                })
            })
            .detach();
    }

    fn status(&self, cx: &App) -> Option<Div> {
        let theme = cx.theme();
        let (text, color): (SharedString, Hsla) = if let Some(problem) = &self.problem {
            (problem.clone(), theme.danger)
        } else {
            match self.info.as_ref()? {
                Ok(info) => (
                    match info.locked {
                        true => t!("{}, пароль подошёл", info.kind_text()).into(),
                        false => info.kind_text().into(),
                    },
                    theme.muted_foreground,
                ),
                Err(error @ KeyError::NeedsPassword) => {
                    (error.to_string().into(), theme.muted_foreground)
                }
                Err(error) => (error.to_string().into(), theme.danger),
            }
        };
        Some(
            said("key-status", text)
                .text_size(px(13.))
                .text_color(color),
        )
    }

    fn cancel_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("key-cancel")
            .label(t!("Отмена"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.clear(window, cx);
                window.close_dialog(cx);
            }))
    }

    fn password_input(&self) -> Input {
        Input::new(&self.password)
            .id("new-key-password")
            .aria_label(t!("Пароль ключа"))
            .mask_toggle()
    }

    fn name_field(&self, cx: &App) -> Div {
        field(
            t!("Название"),
            Input::new(&self.name)
                .id("new-key-name")
                .aria_label(t!("Название")),
            None,
            cx,
        )
    }

    fn adding(&self, cx: &mut Context<Self>) -> Div {
        let source = match self.source {
            Source::File => {
                let name = self.file.as_ref().map(|(name, _)| name.clone());
                field(
                    t!("Файл ключа"),
                    said("key-file", name.unwrap_or_default()).truncate(),
                    None,
                    cx,
                )
            }
            _ => field(
                t!("Закрытый ключ"),
                div().id("key-text").test_support().child(
                    Textarea::new(&self.text)
                        .h(px(108.))
                        .aria_label(t!("Закрытый ключ")),
                ),
                None,
                cx,
            ),
        };
        let locked = matches!(
            &self.info,
            Some(Ok(KeyInfo { locked: true, .. }))
                | Some(Err(KeyError::NeedsPassword | KeyError::WrongPassword))
        ) || !self.password.read(cx).value().is_empty();
        v_flex()
            .gap(px(13.))
            .child(self.name_field(cx))
            .child(source)
            .when(self.source == Source::Paste || locked, |this| {
                this.child(field(t!("Пароль ключа"), self.password_input(), None, cx))
            })
            .children(self.status(cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(self.cancel_button(cx))
                    .child(
                        Button::new("key-add")
                            .primary()
                            .label(t!("Добавить"))
                            .disabled(self.busy || self.key_text(cx).is_none())
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }

    fn creating(&self, cx: &mut Context<Self>) -> Div {
        const KINDS: [NewKind; 2] = [NewKind::Ed25519, NewKind::Rsa4096];
        let at = KINDS
            .iter()
            .position(|kind| *kind == self.kind)
            .unwrap_or(0);
        let about = match self.kind {
            NewKind::Ed25519 => t!("Подходит почти для всех серверов, короткий и быстрый."),
            NewKind::Rsa4096 => t!("Для старых серверов, которые не понимают Ed25519."),
        };
        v_flex()
            .gap(px(13.))
            .child(self.name_field(cx))
            .child(
                field(
                    t!("Вид"),
                    TabBar::new("key-kind")
                        .segmented()
                        .w_full()
                        .selected_index(at)
                        .child(Tab::new().flex_1().label("Ed25519"))
                        .child(Tab::new().flex_1().label("RSA 4096"))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            if !this.busy {
                                this.kind = KINDS[*at];
                                cx.notify();
                            }
                        })),
                    None,
                    cx,
                )
                .child(
                    said("key-kind-about", about)
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground),
                ),
            )
            .child(field(t!("Пароль ключа"), self.password_input(), None, cx))
            .children(self.status(cx))
            .when(self.busy, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().small())
                        .child(said("key-making", t!("Создаю ключ…"))),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(self.cancel_button(cx))
                    .child(
                        Button::new("key-create")
                            .primary()
                            .label(t!("Создать"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }

    fn done(&self, key: &KeptKey, cx: &mut Context<Self>) -> Div {
        let line = key.public_line();
        let copied = self.copied.shows(&line);
        let (public, copy) = public_box("new-public-key", line.clone(), copied, cx);
        let copy = copy.on_click(cx.listener(move |this, _, _, cx| {
            this.copied = Copied::copy(line.clone(), |this: &mut Self| &mut this.copied, cx);
        }));
        let (app, id) = (self.app.clone(), key.id.clone());
        let dim = cx.theme().muted_foreground;
        v_flex()
            .gap(px(13.))
            .child(
                h_flex().gap_3().child(key_square(38., cx)).child(
                    v_flex()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(key.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(dim)
                                .child(key.kind_text()),
                        ),
                ),
            )
            .children(self.status(cx).filter(|_| self.problem.is_some()))
            .child(field(t!("Открытый ключ"), public, None, cx))
            .child(copy)
            .child(
                Button::new("created-install")
                    .w_full()
                    .primary()
                    .icon(IconName::Upload)
                    .label(t!("Установить на хост…"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.clear(window, cx);
                        window.close_dialog(cx);
                        let id = id.clone();
                        let _ = app.update(cx, |app, cx| app.choose_install_host(id, window, cx));
                    })),
            )
            .child(div().text_size(px(12.)).text_color(dim).child(t!(
                "Boxfish зайдёт на выбранный хост и допишет открытый ключ в \
                     ~/.ssh/authorized_keys. Прежние ключи останутся."
            )))
            .child(backup_hint(cx))
    }
}

impl Render for KeyForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match (&self.created, self.source) {
            (Some(key), _) => self.done(&key.clone(), cx),
            (None, Source::Create) => self.creating(cx),
            (None, _) => self.adding(cx),
        }
    }
}

impl Boxfish {
    /// A key was kept, or could not be. `form` is the dialog that asked for it,
    /// gone when it was closed meanwhile.
    fn key_added(
        &mut self,
        added: Result<Added, String>,
        form: WeakEntity<KeyForm>,
        host: Option<HostId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let added = match added {
            Ok(added) => added,
            Err(problem) => {
                match form.upgrade() {
                    Some(form) => form.update(cx, |form, cx| form.failed(problem, cx)),
                    None => {
                        self.problem = Some(problem.into());
                        cx.notify();
                    }
                }
                return;
            }
        };
        let key = added.key;
        if added.existing {
            window.push_notification(t!("Этот ключ уже есть: «{}».", key.name), cx);
        }
        if let Some(why) = &added.password_not_saved {
            window.push_notification(t!("Ключ добавлен, но пароль не сохранён: {}", why), cx);
        }
        // Shown before the disk is read again.
        let listing = self.keys.listing.get_or_insert_default();
        if !listing.keys.iter().any(|other| other.id == key.id) {
            listing.keys.push(key.clone());
        }
        self.keys
            .search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.select_key(Some(key.id.clone()), window, cx);
        if let Some(host) = host {
            self.use_key(&host, &key.id, window, cx);
        }
        self.refresh_keys(window, cx);
        let Some(form) = form.upgrade() else {
            return;
        };
        form.update(cx, |form, cx| {
            form.busy = false;
            form.making = None;
            if form.source == Source::Create && !added.existing {
                form.clear(window, cx);
                form.created = Some(key);
                cx.notify();
            } else {
                form.clear(window, cx);
                window.close_dialog(cx);
            }
        });
    }
}
