//! «Установить на хост…»: the choice of the host, the connection through the
//! usual screen, and what came of it.

use crate::{
    app::{Boxfish, View},
    keys_page::said,
    session::ConnectEnv,
    tools::Lookup,
    widgets::{environment_label, field, os_badge},
};
use boxfish_core::{
    kept::KeptKey,
    model::{AuthMethod, Environment, Host, HostId},
    secrets,
    ssh::{self, ConnectOptions, Installed, Jump, Saved, SecretText, Session, SshError},
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        spinner::Spinner,
        v_flex,
    },
    *,
};

enum Step {
    /// Looks whether the password of the key is saved.
    Looking,
    AskPassword,
    Working,
    Done(Installed),
    Failed(SharedString),
}

pub struct InstallForm {
    app: WeakEntity<Boxfish>,
    key: KeptKey,
    host: Host,
    /// The connection to write over; let go once there is nothing to write.
    session: Option<Session>,
    env: ConnectEnv,
    /// The hosts on the way to it.
    route: Vec<Host>,
    password: Entity<InputState>,
    step: Step,
    /// What the first write said; a second one finds the key there.
    already: Option<bool>,
    wrong_password: bool,
    /// The host signs in with the key now.
    used: bool,
    looking: Option<Task<()>>,
    _watch: Subscription,
}

impl Boxfish {
    /// Makes the host sign in with a kept key. Its saved passwords stay.
    pub fn use_key(&mut self, host: &str, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.store.as_mut().and_then(|store| store.host_mut(host)) else {
            return;
        };
        host.auth = AuthMethod::Key;
        host.key_id = Some(key.to_string());
        let id = host.id.clone();
        self.hosts_edited(cx);
        if self.selected.as_ref() == Some(&id) {
            self.key_choice_changed(window, cx);
        }
    }

    pub fn choose_install_host(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = &self.store else {
            return;
        };
        let hosts: Vec<Host> = store
            .grouped("")
            .into_iter()
            .flat_map(|(_, hosts)| hosts.into_iter().cloned())
            .filter(|host| !host.address.trim().is_empty())
            .collect();
        let app = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let rows = hosts.iter().map(|host| {
                let (app, key, id) = (app.clone(), key.clone(), host.id.clone());
                h_flex()
                    .id(SharedString::from(format!("install-on-{}", host.id)))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(host.name.clone())
                    .tab_index(0)
                    .flex_none()
                    .h(px(40.))
                    .px_2()
                    .gap_3()
                    .rounded(cx.theme().radius)
                    .hover(|this| this.bg(cx.theme().list_hover))
                    .focus_visible(|this| this.border_1().border_color(cx.theme().ring))
                    .child(os_badge(host.os.as_ref(), 24., cx))
                    .child(div().min_w_0().truncate().child(host.name.clone()))
                    .children(environment_label(host, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.5))
                            .text_color(cx.theme().muted_foreground)
                            .child(host.target()),
                    )
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let (key, id) = (key.clone(), id.clone());
                        let _ = app.update(cx, |app, cx| app.confirm_install(key, id, window, cx));
                    })
            });
            let list = match hosts.is_empty() {
                true => div().child(said(
                    "install-no-hosts",
                    t!("Нет хоста с адресом: сначала добавь его."),
                )),
                false => div().child(
                    v_flex()
                        .id("install-hosts")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .gap(px(2.))
                        .children(rows),
                ),
            };
            dialog
                .title(t!("На какой хост установить"))
                .w(px(460.))
                .child(list)
        });
    }

    /// A production server is named and confirmed first.
    fn confirm_install(
        &mut self,
        key: String,
        host: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chosen) = self.store.as_ref().and_then(|store| store.host(&host)) else {
            return;
        };
        if chosen.environment != Environment::Production {
            return self.install_on(key, host, window, cx);
        }
        let title = SharedString::from(t!("Боевой сервер «{}»", chosen.name));
        let text = SharedString::from(t!(
            "Дописать открытый ключ в ~/.ssh/authorized_keys на «{}»?",
            chosen.name
        ));
        let this = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, key, host) = (this.clone(), key.clone(), host.clone());
            dialog
                .title(title.clone())
                .description(text.clone())
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(t!("Установить"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    let (this, key, host) = (this.clone(), key.clone(), host.clone());
                    // After this dialog is gone, or it would close the next one.
                    window.defer(cx, move |window, cx| {
                        this.update(cx, |this, cx| this.install_on(key, host, window, cx));
                    });
                    true
                })
        });
    }

    /// Over the live connection, or after connecting through the usual screen.
    fn install_on(
        &mut self,
        key: String,
        host: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.keys.installing = None;
        match self.session_for(&host, window, cx) {
            None => {}
            Some(Lookup::Live(session)) => self.open_install(&key, &host, session, window, cx),
            Some(Lookup::Wait { answer, opened }) => {
                self.keys.installing = Some(cx.spawn_in(window, async move |this, cx| {
                    // A failure stays on the connection screen, which says why.
                    let Ok(Ok(session)) = answer.await else {
                        return;
                    };
                    this.update_in(cx, |this, window, cx| {
                        if opened.is_some_and(|tab| {
                            this.current_tab().map(Entity::downgrade) == Some(tab)
                        }) {
                            this.show_tab(None, window, cx);
                            this.show_view(View::Keys, window, cx);
                        }
                        this.open_install(&key, &host, session, window, cx);
                    })
                    .ok();
                }));
            }
        }
    }

    fn open_install(
        &mut self,
        key: &str,
        host: &str,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(key), Some(host)) = (
            self.keys.key(key).cloned(),
            self.store
                .as_ref()
                .and_then(|store| store.host(host))
                .cloned(),
        ) else {
            return;
        };
        let app = cx.weak_entity();
        let title = SharedString::from(t!("Установка на «{}»", host.name));
        let env = self.connect_env.clone();
        let route = self
            .store
            .as_ref()
            .map_or_else(Vec::new, |store| ssh::route(&host, &store.hosts));
        let form = cx.new(|cx| InstallForm::new(app, key, host, session, (env, route), window, cx));
        form.update(cx, |form, cx| form.start(window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(title.clone())
                .w(px(460.))
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .child(form.clone())
        });
    }
}

impl InstallForm {
    fn new(
        app: WeakEntity<Boxfish>,
        key: KeptKey,
        host: Host,
        session: Session,
        (env, route): (ConnectEnv, Vec<Host>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let watch = cx.subscribe_in(
            &password,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.send_password(window, cx);
                }
            },
        );
        Self {
            app,
            key,
            host,
            session: Some(session),
            env,
            route,
            password,
            step: Step::Looking,
            already: None,
            wrong_password: false,
            used: false,
            looking: None,
            _watch: watch,
        }
    }

    /// A locked key without a saved password is asked for, not failed on.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.key.locked {
            return self.run(None, window, cx);
        }
        let (Some(store), Some(keys)) = (self.env.secrets.clone(), self.env.keys.clone()) else {
            return self.ask(window, cx);
        };
        let id = self.key.id.clone();
        self.looking = Some(cx.spawn_in(window, async move |this, cx| {
            let saved = secrets::aside(&store, move |store, wanted| {
                Ok(keys.password_saved(&id, store, wanted)?)
            })
            .await;
            this.update_in(cx, |this, window, cx| match saved {
                Ok(true) => this.run(None, window, cx),
                _ => this.ask(window, cx),
            })
            .ok();
        }));
    }

    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::AskPassword;
        self.password
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn send_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.password.read(cx).value();
        if value.is_empty() || !matches!(self.step, Step::AskPassword) {
            return;
        }
        let password = SecretText::from(value.as_ref());
        self.password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run(Some(password), window, cx);
    }

    /// Closing the dialog does not call the writing off halfway.
    fn run(&mut self, password: Option<SecretText>, window: &mut Window, cx: &mut Context<Self>) {
        let env = self.env.clone();
        let options = ConnectOptions {
            known_hosts: env.known_hosts,
            ssh_dir: env.ssh_dir,
            keys: env.keys,
            passphrase: password,
            saved: env.secrets.map(|store| Saved {
                store,
                skip: None,
                patience: None,
            }),
            via: self
                .route
                .iter()
                .cloned()
                .map(|host| Jump {
                    host,
                    password: None,
                    passphrase: None,
                })
                .collect(),
            ..ConnectOptions::default()
        };
        let Some(session) = self.session.clone() else {
            return;
        };
        self.step = Step::Working;
        let installing = ssh::install_key(session, &self.host, &self.key.id, options);
        let form = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = installing.await;
                form.update(cx, |form, cx| form.finished(result, cx)).ok();
            })
            .detach();
        cx.notify();
    }

    fn finished(&mut self, result: Result<Installed, SshError>, cx: &mut Context<Self>) {
        match result {
            Ok(installed) => {
                let already = *self.already.get_or_insert(installed.already);
                let refused = matches!(
                    installed.sign_in,
                    Err(SshError::WrongPassphrase(_) | SshError::KeyEncrypted(_))
                );
                if refused && self.key.locked {
                    self.wrong_password =
                        matches!(installed.sign_in, Err(SshError::WrongPassphrase(_)));
                    self.step = Step::AskPassword;
                } else {
                    self.step = Step::Done(Installed {
                        already,
                        ..installed
                    });
                }
            }
            Err(error) => self.step = Step::Failed(error.to_string().into()),
        }
        if !matches!(self.step, Step::AskPassword) {
            self.session = None;
        }
        cx.notify();
    }

    fn use_for_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (host, key) = (self.host.id.clone(), self.key.id.clone());
        let _ = self
            .app
            .update(cx, |app, cx| app.use_key(&host, &key, window, cx));
        self.used = true;
        cx.notify();
    }
}

fn line(id: &'static str, good: bool, text: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    let (icon, color) = match good {
        true => (IconName::Check, theme.success),
        false => (IconName::CircleAlert, theme.danger),
    };
    h_flex()
        .items_start()
        .gap_2()
        .child(
            Icon::new(icon)
                .size(px(16.))
                .mt(px(2.))
                .flex_none()
                .text_color(color),
        )
        .child(said(id, text).flex_1().min_w_0())
}

impl Render for InstallForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let close = Button::new("install-close")
            .label(t!("Закрыть"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.password
                    .update(cx, |input, cx| input.set_value("", window, cx));
                window.close_dialog(cx);
            }));
        let buttons = h_flex().justify_end().gap_2();
        let body = v_flex().gap_3();
        match &self.step {
            Step::Looking | Step::Working => body
                .child(
                    h_flex()
                        .gap_2()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().small())
                        .child(said("install-working", t!("Устанавливаю и проверяю вход…"))),
                )
                .child(buttons.child(close)),
            Step::AskPassword => body
                .child(said(
                    "install-password-about",
                    t!(
                        "Ключ «{}» защищён паролем: он нужен, чтобы проверить вход.",
                        self.key.name
                    ),
                ))
                .child(field(
                    t!("Пароль ключа"),
                    Input::new(&self.password)
                        .id("install-password")
                        .aria_label(t!("Пароль ключа"))
                        .mask_toggle(),
                    self.wrong_password
                        .then_some(t!("Пароль не подошёл к этому ключу")),
                    cx,
                ))
                .child(
                    buttons.child(close).child(
                        Button::new("install-continue")
                            .primary()
                            .label(t!("Продолжить"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.send_password(window, cx)),
                            ),
                    ),
                ),
            Step::Failed(problem) => body
                .child(line("install-problem", false, problem.clone(), cx))
                .child(buttons.child(close)),
            Step::Done(installed) => {
                let written = match installed.already {
                    true => t!("Открытый ключ на сервере уже был"),
                    false => t!("Открытый ключ записан на сервер"),
                };
                let checked = match &installed.sign_in {
                    Ok(()) => line(
                        "install-checked",
                        true,
                        t!("Вход по этому ключу проверен"),
                        cx,
                    ),
                    Err(error) => line(
                        "install-checked",
                        false,
                        t!("Вход по этому ключу не проверен: {}", error.to_string()),
                        cx,
                    ),
                };
                let in_use = self.used
                    || self.app.upgrade().is_some_and(|app| {
                        app.read(cx)
                            .store
                            .as_ref()
                            .and_then(|store| store.host(&self.host.id))
                            .is_some_and(|host| {
                                host.auth == AuthMethod::Key
                                    && host.key_id.as_ref() == Some(&self.key.id)
                            })
                    });
                let offer = installed.sign_in.is_ok() && !in_use;
                let done = installed.sign_in.is_ok() && in_use;
                let mut body = body
                    .child(line("install-written", true, written, cx))
                    .child(checked);
                if done {
                    body = body.child(line(
                        "install-used",
                        true,
                        t!("«{}» входит этим ключом", self.host.name),
                        cx,
                    ));
                }
                let mut buttons = buttons.flex_wrap().child(close);
                if offer {
                    buttons = buttons.child(
                        Button::new("use-key")
                            .primary()
                            .label(t!("Использовать этот ключ для входа"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.use_for_sign_in(window, cx)),
                            ),
                    );
                }
                body.child(buttons)
            }
        }
    }
}
