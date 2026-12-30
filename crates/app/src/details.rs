//! The panel with the settings of the selected host. Every change is kept at
//! once; there is no save button.

use crate::{
    app::Boxfish,
    keys_page::{add_key_items, said},
    widgets::{field, os_badge},
};
use boxfish_core::{
    model::{AgentAccess, AuthMethod, Environment, Host, HostId, parse_port},
    secrets::{self, Secret, Store, Wanted},
    ssh::{self, SecretText},
};
use boxfish_tools::SnippetView;
use futures::future::Either;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        switch::Switch,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::time::Duration;

/// A store that takes longer to answer probably asks the person.
pub(crate) const NOTICE: Duration = Duration::from_secs(1);

/// The two faces of the host card.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DetailsTab {
    Settings,
    Snippets,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Address,
    Port,
    User,
    KeyPath,
    Group,
}

impl Field {
    fn id(self) -> &'static str {
        match self {
            Field::Name => "host-name",
            Field::Address => "host-address",
            Field::Port => "host-port",
            Field::User => "host-user",
            Field::KeyPath => "host-key",
            Field::Group => "host-group",
        }
    }
}

const SECRETS: [Secret; 2] = [Secret::Password, Secret::Passphrase];

/// What stands in the empty field of a password.
fn secret_hint(secret: Secret) -> &'static str {
    match secret {
        Secret::Password => t!("Введите и нажмите Enter"),
        Secret::Passphrase => t!("Не обязательно"),
    }
}

const FIELDS: [(Field, &str); 6] = [
    (Field::Name, ""),
    (Field::Address, "example.com"),
    (Field::Port, "22"),
    (Field::User, "root"),
    (Field::KeyPath, mark!("Путь к файлу")),
    (Field::Group, mark!("Без группы")),
];

pub struct HostForm {
    inputs: Vec<(Field, Entity<InputState>)>,
    password: SecretForm,
    passphrase: SecretForm,
    /// «Файл на диске…» was chosen: the path field shows even when empty.
    key_file: bool,
}

/// A secret of the host as the card shows it. The value itself is only ever in
/// the input, and only until it is saved.
struct SecretForm {
    input: Entity<InputState>,
    saved: bool,
    busy: Busy,
    /// Looks what is saved for the host shown now.
    looking: Option<Task<()>>,
    /// The box is open although a value is already saved.
    replacing: bool,
}

/// Whether the store works on a secret of the card.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Busy {
    No,
    Working,
    /// For so long that it probably asks the person.
    Asking,
}

/// What differs between the two secrets of the card.
struct SecretLabels {
    saved_id: &'static str,
    input_id: &'static str,
    save_id: &'static str,
    replace_id: &'static str,
    keep_id: &'static str,
    delete_id: &'static str,
    label: &'static str,
    save: &'static str,
    keep: &'static str,
    delete: &'static str,
}

fn secret_text(secret: Secret) -> SecretLabels {
    match secret {
        Secret::Password => SecretLabels {
            saved_id: "password-saved",
            input_id: "host-password",
            save_id: "save-password",
            replace_id: "replace-password",
            keep_id: "keep-password",
            delete_id: "delete-password",
            label: t!("Пароль"),
            save: t!("Сохранить пароль"),
            keep: t!("Оставить прежний пароль"),
            delete: t!("Удалить сохранённый пароль"),
        },
        Secret::Passphrase => SecretLabels {
            saved_id: "passphrase-saved",
            input_id: "host-passphrase",
            save_id: "save-passphrase",
            replace_id: "replace-passphrase",
            keep_id: "keep-passphrase",
            delete_id: "delete-passphrase",
            label: t!("Пароль ключа"),
            save: t!("Сохранить пароль ключа"),
            keep: t!("Оставить прежний пароль ключа"),
            delete: t!("Удалить сохранённый пароль ключа"),
        },
    }
}

impl SecretForm {
    fn new(
        secret: Secret,
        subscriptions: &mut Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Boxfish>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(secret_hint(secret))
                .masked(true)
        });
        subscriptions.push(cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_secret(secret, window, cx);
                }
            },
        ));
        Self {
            input,
            saved: false,
            busy: Busy::No,
            looking: None,
            replacing: false,
        }
    }

    fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.replacing = false;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }
}

impl HostForm {
    pub fn new(window: &mut Window, cx: &mut Context<Boxfish>) -> (Self, Vec<Subscription>) {
        let mut subscriptions = Vec::new();
        let inputs = FIELDS
            .map(|(field, placeholder)| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx).placeholder(boxfish_lang::get(placeholder))
                });
                subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this, input, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            let value = input.read(cx).value();
                            this.field_changed(field, value.trim(), cx);
                        }
                    },
                ));
                (field, input)
            })
            .to_vec();
        let password = SecretForm::new(Secret::Password, &mut subscriptions, window, cx);
        let passphrase = SecretForm::new(Secret::Passphrase, &mut subscriptions, window, cx);
        let form = Self {
            inputs,
            password,
            passphrase,
            key_file: false,
        };
        (form, subscriptions)
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut App) {
        for ((_, hint), (_, input)) in FIELDS.iter().zip(&self.inputs) {
            let hint = boxfish_lang::get(hint);
            input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        }
        for secret in SECRETS {
            self.secret(secret).input.update(cx, |input, cx| {
                input.set_placeholder(secret_hint(secret), window, cx)
            });
        }
    }

    fn secret(&self, secret: Secret) -> &SecretForm {
        match secret {
            Secret::Password => &self.password,
            Secret::Passphrase => &self.passphrase,
        }
    }

    fn secret_mut(&mut self, secret: Secret) -> &mut SecretForm {
        match secret {
            Secret::Password => &mut self.password,
            Secret::Passphrase => &mut self.passphrase,
        }
    }

    fn input(&self, field: Field) -> &Entity<InputState> {
        &self.inputs.iter().find(|(f, _)| *f == field).unwrap().1
    }

    pub fn focus_address(&self, window: &mut Window, cx: &mut App) {
        self.input(Field::Address)
            .update(cx, |input, cx| input.focus(window, cx));
    }
}

impl Boxfish {
    pub fn selected_host(&self) -> Option<&Host> {
        self.store.as_ref()?.host(self.selected.as_ref()?)
    }

    pub fn select(&mut self, id: Option<HostId>, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == id {
            return;
        }
        self.selected = id;
        self.form.key_file = false;
        // The card names the kept keys: they may have changed meanwhile.
        self.refresh_keys(window, cx);
        if let (Some(snippets), Some(id)) = (&self.host_snippets, &self.selected) {
            let view = SnippetView::HostTab(id.clone());
            snippets.update(cx, |snippets, cx| snippets.set_view(view, cx));
        }
        self.fill_form(window, cx);
        cx.notify();
    }

    fn fill_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.selected_host().cloned() else {
            return;
        };
        self.form.key_file |= !host.key_path.is_empty();
        for (field, input) in &self.form.inputs {
            let value = match field {
                Field::Name => host.name.clone(),
                Field::Address => host.address.clone(),
                Field::Port => host.port.to_string(),
                Field::User => host.user.clone(),
                Field::KeyPath => host.key_path.clone(),
                Field::Group => host.group.clone(),
            };
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        for secret in SECRETS {
            self.form.secret_mut(secret).clear(window, cx);
        }
        self.refresh_secrets(window, cx);
    }

    /// Asks the store what is saved for the host on the card.
    pub fn refresh_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for secret in SECRETS {
            // Another host may have been on the card.
            self.form.secret_mut(secret).saved = false;
            let look =
                move |store: &dyn Store, id: &str, wanted: &Wanted| store.has(id, secret, wanted);
            let looking = self.with_store(secret, look, window, cx, |form, saved, _, _| {
                form.saved = saved;
            });
            // Replaced when another host is shown: nobody waits for this then.
            self.form.secret_mut(secret).looking = looking;
        }
        cx.notify();
    }

    /// Asks again about the host already on the card. Nothing on it changes
    /// until the answer, so a password being typed stays where it is.
    pub fn recheck_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.connect_env.secrets.clone() else {
            return;
        };
        for secret in SECRETS {
            // Whatever is at work on it now tells the news itself.
            if self.form.secret(secret).busy != Busy::No {
                continue;
            }
            let Some(id) = self.secret_account(secret) else {
                continue;
            };
            let store = store.clone();
            let looking = cx.spawn_in(window, async move |this, cx| {
                let account = id.clone();
                let saved = secrets::aside(&store, move |store, wanted| {
                    store.has(&account, secret, wanted)
                })
                .await;
                this.update(cx, |this, cx| {
                    if this.secret_account(secret).as_ref() != Some(&id) {
                        return;
                    }
                    if let Some(saved) = this.report(saved, cx) {
                        let form = this.form.secret_mut(secret);
                        form.saved = saved;
                        // The box with something in it does not close.
                        form.replacing |= saved && !form.input.read(cx).value().is_empty();
                        cx.notify();
                    }
                })
                .ok();
            });
            self.form.secret_mut(secret).looking = Some(looking);
        }
    }

    /// Under what the store keeps a secret of the card: the password of a kept
    /// key is the key's, for every host that uses it.
    fn secret_account(&self, secret: Secret) -> Option<String> {
        let host = self.selected_host()?;
        Some(match (secret, &host.key_id) {
            (Secret::Passphrase, Some(key)) => key.clone(),
            _ => host.id.clone(),
        })
    }

    /// The card shows another way to a key: what it says about it changes.
    pub fn key_choice_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_form(window, cx);
        cx.notify();
    }

    /// Works with the store for the host on the card, which says so meanwhile.
    /// The window never waits: the system may be asking the person. `done` runs
    /// when that went well and the host is still on the card.
    fn with_store<T: Send + 'static>(
        &mut self,
        secret: Secret,
        work: impl FnOnce(&dyn Store, &str, &Wanted) -> anyhow::Result<T> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut SecretForm, T, &mut Window, &mut App) + 'static,
    ) -> Option<Task<()>> {
        // Off in tests: even a read can make the Credential Manager lose a
        // write another test is making.
        let store = self.connect_env.secrets.clone()?;
        let id = self.secret_account(secret)?;
        self.form.secret_mut(secret).busy = Busy::Working;
        cx.notify();
        Some(cx.spawn_in(window, async move |this, cx| {
            let host = id.clone();
            let work = secrets::aside(&store, move |store, wanted| work(store, &host, wanted));
            let mut work = std::pin::pin!(work);
            let notice = cx.background_executor().timer(NOTICE);
            let result = match futures::future::select(&mut work, notice).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => {
                    this.update(cx, |this, cx| {
                        if this.secret_account(secret).as_ref() == Some(&id) {
                            this.form.secret_mut(secret).busy = Busy::Asking;
                            cx.notify();
                        }
                    })
                    .ok();
                    work.await
                }
            };
            this.update_in(cx, |this, window, cx| {
                let result = this.report(result, cx);
                if this.secret_account(secret).as_ref() == Some(&id) {
                    let form = this.form.secret_mut(secret);
                    form.busy = Busy::No;
                    if let Some(value) = result {
                        done(form, value, window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }))
    }

    fn change_host(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Host)) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        #[cfg(target_os = "macos")]
        let guarded = self.is_guarded(&id);
        if let Some(host) = self.store.as_mut().and_then(|store| store.host_mut(&id)) {
            let before = host.clone();
            change(host);
            // Whatever the change was, a click does not take the mark off.
            #[cfg(target_os = "macos")]
            if guarded && host.environment != Environment::Production {
                let environment = host.environment;
                *host = before.clone();
                return self.unmark_confirmed(before, environment, cx);
            }
            // Filling the form also reports a change of every field.
            if *host != before {
                self.hosts_edited(cx);
            }
        }
    }

    /// "Подключаться через": the server in between.
    fn via_field(&self, host: &Host, cx: &mut Context<Self>) -> Div {
        let hosts = self.store.as_ref().map_or(&[][..], |store| &store.hosts);
        // Only those the host can be reached through: no circles.
        let mut others: Vec<(Option<HostId>, SharedString)> = hosts
            .iter()
            .filter(|other| {
                let mut through = host.clone();
                through.via = Some(other.id.clone());
                !ssh::route(&through, hosts).is_empty()
            })
            .map(|other| (Some(other.id.clone()), other.name.clone().into()))
            .collect();
        others.sort_by_key(|(_, name)| name.to_lowercase());
        others.insert(0, (None, t!("Напрямую").into()));
        let chosen = host.via.clone();
        let jump = chosen
            .as_ref()
            .and_then(|id| hosts.iter().find(|other| other.id == *id));
        let label: SharedString = match (&chosen, jump) {
            (None, _) => t!("Напрямую").into(),
            (_, Some(jump)) => jump.name.clone().into(),
            (_, None) => t!("Сервер удалён").into(),
        };
        let broken = chosen.is_some() && ssh::route(host, hosts).is_empty();
        let this = cx.weak_entity();
        let menu = Button::new("host-via")
            .w_full()
            .label(label.clone())
            .accessibility_label(t!("Подключаться через: {label}", label = label))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                others
                    .iter()
                    .fold(menu.max_h(px(320.)).scrollable(true), |menu, (id, name)| {
                        let (this, id) = (this.clone(), id.clone());
                        menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(id == chosen)
                                .on_click(move |_, _, cx| {
                                    let id = id.clone();
                                    let _ = this.update(cx, |this, cx| {
                                        this.change_host(cx, |host| host.via = id)
                                    });
                                }),
                        )
                    })
            });
        let problem = broken.then_some(t!("Так не подключиться: выбери другой сервер."));
        let note = jump.filter(|_| !broken).map(|jump| {
            div()
                .text_size(px(12.))
                .text_color(cx.theme().muted_foreground)
                .child(t!(
                    "Вход на {} берётся из его собственных настроек.",
                    jump.name
                ))
        });
        field(t!("Подключаться через"), menu, problem, cx).children(note)
    }

    fn field_changed(&mut self, field: Field, value: &str, cx: &mut Context<Self>) {
        // An empty name and a wrong port are not kept: the panel says so.
        self.change_host(cx, |host| match field {
            Field::Name if !value.is_empty() => host.name = value.into(),
            Field::Name => {}
            Field::Address => host.address = value.into(),
            Field::Port => {
                if let Some(port) = parse_port(value) {
                    host.port = port;
                }
            }
            Field::User => host.user = value.into(),
            Field::KeyPath => host.key_path = value.into(),
            Field::Group => host.group = value.into(),
        });
    }

    fn save_secret(&mut self, secret: Secret, window: &mut Window, cx: &mut Context<Self>) {
        let form = self.form.secret(secret);
        let value = form.input.read(cx).value();
        if value.is_empty() || form.busy != Busy::No {
            return;
        }
        let keys = self
            .selected_host()
            .filter(|host| matches!(secret, Secret::Passphrase) && host.key_id.is_some())
            .and_then(|_| self.kept_keys());
        let save = move |store: &dyn Store, id: &str, _: &Wanted| match keys {
            // Saved only once it has opened the kept key.
            Some(keys) => Ok(keys.save_password(id, &SecretText::from(value.as_ref()), store)?),
            None => store.set(id, secret, &value),
        };
        // An answer still on its way is older than what is about to happen.
        self.form.secret_mut(secret).looking = None;
        let saving = self.with_store(secret, save, window, cx, |form, (), window, cx| {
            form.saved = true;
            form.clear(window, cx);
        });
        self.then_recheck_key(saving, window, cx);
    }

    fn delete_secret(&mut self, secret: Secret, window: &mut Window, cx: &mut Context<Self>) {
        let delete = move |store: &dyn Store, id: &str, _: &Wanted| store.delete(id, secret);
        self.form.secret_mut(secret).looking = None;
        let deleting = self.with_store(secret, delete, window, cx, |form, (), window, cx| {
            form.saved = false;
            form.clear(window, cx);
        });
        self.then_recheck_key(deleting, window, cx);
    }

    /// Lets the change end, whatever is shown by then, and tells the «Ключи»
    /// page: its card may speak of the same password.
    fn then_recheck_key(
        &mut self,
        change: Option<Task<()>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(change) = change else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            change.await;
            this.update_in(cx, |this, window, cx| this.recheck_key_password(window, cx))
                .ok();
        })
        .detach();
    }

    fn choose_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("Выбрать ключ").into()),
        });
        let id = self.selected.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.first().map(|p| p.to_string_lossy().into_owned()) else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                // The user may have picked another host meanwhile.
                if this.selected != id {
                    return;
                }
                this.change_host(cx, |host| host.key_path = path);
                this.fill_form(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// «Ключ»: a kept one, those of `~/.ssh`, or a file.
    fn key_field(&self, host: &Host, cx: &mut Context<Self>) -> Div {
        let kept: Vec<(String, SharedString, SharedString)> = self
            .keys
            .listing
            .iter()
            .flat_map(|listing| &listing.keys)
            .map(|key| {
                (
                    key.id.clone(),
                    key.name.clone().into(),
                    key.kind_text().into(),
                )
            })
            .collect();
        let chosen = host.key_id.clone();
        let on_file = chosen.is_none() && self.form.key_file;
        let gone = chosen
            .as_ref()
            .is_some_and(|id| self.keys.listing.is_some() && self.keys.key(id).is_none());
        let label: SharedString = match &chosen {
            Some(id) => match self.keys.key(id) {
                Some(key) => key.name.clone().into(),
                None if gone => t!("Ключ удалён из Boxfish").into(),
                None => "…".into(),
            },
            None if on_file => t!("Файл на диске").into(),
            None => t!("Ключи из ~/.ssh").into(),
        };
        let this = cx.weak_entity();
        let host_id = host.id.clone();
        let ssh_dir = !on_file && chosen.is_none();
        let menu = Button::new("host-key-choice")
            .w_full()
            // As a child: an icon of the button's own would centre the name.
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(Icon::new(IconName::Key).size(px(14.)))
                    .child(div().flex_1().min_w_0().truncate().child(label.clone())),
            )
            .accessibility_label(t!("Ключ: {label}", label = label))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, window, cx| {
                for (id, name, kind) in &kept {
                    let (name, kind) = (name.clone(), kind.clone());
                    let (this, id) = (this.clone(), id.clone());
                    let checked = chosen.as_ref() == Some(&id);
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            h_flex()
                                .gap_4()
                                .w_full()
                                .child(div().flex_1().child(name.clone()))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(cx.theme().muted_foreground)
                                        .child(kind.clone()),
                                )
                        })
                        // The mark of the chosen one takes the place of the icon.
                        .icon(Icon::new(match checked {
                            true => IconName::Check,
                            false => IconName::Key,
                        }))
                        .on_click(move |_, window, cx| {
                            let id = id.clone();
                            let _ = this.update(cx, |this, cx| {
                                this.choose_kept_key(Some(id), false, window, cx)
                            });
                        }),
                    );
                }
                if !kept.is_empty() {
                    menu = menu.separator();
                }
                let other = |label: &'static str, on_file: bool, checked: bool| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.choose_kept_key(None, on_file, window, cx)
                            });
                        })
                };
                let (app, host_id) = (this.clone(), host_id.clone());
                menu.item(other(t!("Ключи из ~/.ssh"), false, ssh_dir))
                    .item(other(t!("Файл на диске…"), true, on_file))
                    .submenu(
                        t!("Добавить ключ…"),
                        window,
                        cx,
                        move |menu, _, _| {
                            add_key_items(menu.min_w(px(200.)), &app, Some(host_id.clone()))
                        },
                    )
            });
        let problem = gone.then_some(t!("Этим не войти: выбери другой ключ."));
        field(t!("Ключ"), menu, problem, cx)
    }

    /// Saved passwords of the host stay whatever is chosen.
    fn choose_kept_key(
        &mut self,
        key: Option<String>,
        on_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ssh_dir = key.is_none() && !on_file;
        self.form.key_file = on_file;
        self.change_host(cx, |host| {
            host.key_id = key;
            if ssh_dir {
                host.key_path.clear();
            }
        });
        self.key_choice_changed(window, cx);
    }

    /// The password under «Ключ»: the key's own for a kept one.
    fn passphrase_field(&self, host: &Host, cx: &mut Context<Self>) -> Option<Div> {
        let Some(id) = &host.key_id else {
            let control = self.password_field(Secret::Passphrase, cx);
            return Some(field(t!("Пароль ключа"), control, None, cx));
        };
        // A key that is gone has no password to speak of.
        let key = self.keys.key(id)?;
        if !key.locked {
            let none = h_flex()
                .id("key-unlocked")
                .test_support()
                .h(px(32.))
                .px(px(10.))
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(t!("Без пароля"));
            return Some(field(t!("Пароль ключа"), none, None, cx));
        }
        let control = self.password_field(Secret::Passphrase, cx);
        let shared = said("key-shared", t!("Общий для всех хостов с этим ключом."))
            .text_size(px(12.))
            .text_color(cx.theme().muted_foreground);
        Some(field(t!("Пароль ключа"), control, None, cx).child(shared))
    }

    fn password_field(&self, secret: Secret, cx: &mut Context<Self>) -> AnyElement {
        let form = self.form.secret(secret);
        let text = secret_text(secret);
        if form.busy != Busy::No {
            return h_flex()
                .id("secret-busy")
                .test_support()
                .h(px(32.))
                .px(px(10.))
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .text_color(cx.theme().muted_foreground)
                // Most of the time it is over before anybody could read this.
                .when(form.busy == Busy::Asking, |row| {
                    row.child(secrets::waits_short())
                })
                .into_any_element();
        }
        if form.saved && !form.replacing {
            return h_flex()
                .id(text.saved_id)
                .test_support()
                .h(px(32.))
                .justify_between()
                .pl(px(10.))
                .pr_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .tooltip(|window, cx| {
                    component::tooltip::Tooltip::new(if cfg!(target_os = "macos") {
                        t!("Хранится в Связке ключей")
                    } else {
                        t!("Хранится в диспетчере учётных данных Windows")
                    })
                    .build(window, cx)
                })
                .child(t!("Сохранён"))
                .child(
                    h_flex()
                        .child(
                            Button::new(text.replace_id)
                                .ghost()
                                .small()
                                .label(t!("Заменить"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let form = this.form.secret_mut(secret);
                                    form.replacing = true;
                                    form.input.update(cx, |input, cx| input.focus(window, cx));
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(text.delete_id)
                                .ghost()
                                .small()
                                .icon(IconName::Trash)
                                .tooltip(text.delete)
                                .accessibility_label(text.delete)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.delete_secret(secret, window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        h_flex()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&form.input)
                        .id(text.input_id)
                        .aria_label(text.label)
                        .mask_toggle(),
                ),
            )
            .child(
                Button::new(text.save_id)
                    .icon(IconName::Check)
                    .tooltip(text.save)
                    .accessibility_label(text.save)
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.save_secret(secret, window, cx)
                        }),
                    ),
            )
            .when(form.saved, |this| {
                this.child(
                    Button::new(text.keep_id)
                        .icon(IconName::X)
                        .tooltip(t!("Оставить прежний"))
                        .accessibility_label(text.keep)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.form.secret_mut(secret).clear(window, cx);
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    pub fn details_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let host = self.selected_host()?;
        let value = |field| self.form.input(field).read(cx).value();
        let empty = |field, text| value(field).trim().is_empty().then_some(text);
        let name_problem = empty(Field::Name, t!("Укажите название"));
        let address_problem = empty(Field::Address, t!("Укажите адрес"));
        let port_problem = parse_port(&value(Field::Port))
            .is_none()
            .then_some("1–65535");
        let input = |field: Field, label: &'static str| {
            Input::new(self.form.input(field))
                .id(field.id())
                .aria_label(label)
        };
        let choice = |id: &'static str, labels: &[&'static str], at: usize| {
            TabBar::new(id)
                .segmented()
                .w_full()
                .selected_index(at)
                .children(labels.iter().map(|label| Tab::new().flex_1().label(*label)))
        };
        const AUTH: [AuthMethod; 2] = [AuthMethod::Key, AuthMethod::Password];
        const ENVIRONMENT: [Environment; 3] = [
            Environment::Normal,
            Environment::Test,
            Environment::Production,
        ];
        const ACCESS: [AgentAccess; 3] = [AgentAccess::None, AgentAccess::Ask, AgentAccess::Allow];
        let dim = cx.theme().muted_foreground;
        let production = host.environment == Environment::Production;
        let access = host.agent_access();

        let top = v_flex()
            .flex_none()
            .p_4()
            .pb_0()
            .gap(px(13.))
            .child(
                h_flex()
                    .gap_3()
                    .child(os_badge(host.os.as_ref(), 38., cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(host.name.clone()),
                            )
                            .child(div().truncate().text_size(px(13.)).text_color(dim).child(
                                match &host.os {
                                    Some(os) => os.name.clone(),
                                    None => t!("ОС пока неизвестна").into(),
                                },
                            )),
                    ),
            )
            .child(
                Button::new("connect")
                    .primary()
                    .icon(IconName::Plug)
                    .label(t!("Подключиться"))
                    .disabled(host.address.trim().is_empty())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(id) = this.selected.clone() {
                            this.connect_to(&id, window, cx)
                        }
                    })),
            )
            .child(
                TabBar::new("host-tabs")
                    .segmented()
                    .w_full()
                    .selected_index(match self.details_tab {
                        DetailsTab::Settings => 0,
                        DetailsTab::Snippets => 1,
                    })
                    .child(Tab::new().flex_1().label(t!("Настройки")))
                    .child(Tab::new().flex_1().label(match host.snippets.len() {
                        0 => t!("Сниппеты").to_string(),
                        n => t!("Сниппеты {n}", n = n),
                    }))
                    .on_click(cx.listener(|this, at: &usize, _, cx| {
                        this.details_tab = match at {
                            0 => DetailsTab::Settings,
                            _ => DetailsTab::Snippets,
                        };
                        cx.notify();
                    })),
            );
        let form = v_flex()
            .p_4()
            .gap(px(13.))
            .child(field(
                t!("Название"),
                input(Field::Name, t!("Название")),
                name_problem,
                cx,
            ))
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        field(
                            t!("Адрес"),
                            input(Field::Address, t!("Адрес")),
                            address_problem,
                            cx,
                        )
                        .flex_1(),
                    )
                    .child(
                        field(t!("Порт"), input(Field::Port, t!("Порт")), port_problem, cx)
                            .w(px(74.)),
                    ),
            )
            .child(self.via_field(host, cx))
            .child(field(
                t!("Пользователь"),
                input(Field::User, t!("Пользователь")),
                None,
                cx,
            ))
            .child(field(
                t!("Вход"),
                choice(
                    "auth",
                    &[t!("Ключ"), t!("Пароль")],
                    AUTH.iter().position(|a| *a == host.auth).unwrap_or(0),
                )
                .on_click(cx.listener(|this, at: &usize, _, cx| {
                    let auth = AUTH[*at];
                    this.change_host(cx, |host| host.auth = auth);
                })),
                None,
                cx,
            ))
            .children((host.auth == AuthMethod::Key).then(|| self.key_field(host, cx)))
            .children(
                (host.auth == AuthMethod::Key && host.key_id.is_none() && self.form.key_file).then(
                    || {
                        field(
                            t!("Файл ключа"),
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(input(Field::KeyPath, t!("Файл ключа"))),
                                )
                                .child(
                                    Button::new("choose-key")
                                        .icon(IconName::Folder)
                                        .tooltip(t!("Выбрать файл"))
                                        .accessibility_label(t!("Выбрать файл ключа"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.choose_key(window, cx)
                                        })),
                                ),
                            None,
                            cx,
                        )
                    },
                ),
            )
            .children(match host.auth {
                AuthMethod::Key => self.passphrase_field(host, cx),
                AuthMethod::Password => Some(field(
                    t!("Пароль"),
                    self.password_field(Secret::Password, cx),
                    None,
                    cx,
                )),
            })
            .child(field(
                t!("Среда"),
                choice(
                    "environment",
                    &[t!("Обычный"), t!("Тест"), t!("Боевой")],
                    ENVIRONMENT
                        .iter()
                        .position(|e| *e == host.environment)
                        .unwrap_or(0),
                )
                .on_click(cx.listener(|this, at: &usize, _, cx| {
                    let environment = ENVIRONMENT[*at];
                    this.change_host(cx, |host| host.set_environment(environment));
                })),
                None,
                cx,
            ))
            .child(
                field(
                    t!("Доступ агентов"),
                    TabBar::new("agents")
                        .segmented()
                        .w_full()
                        .selected_index(ACCESS.iter().position(|a| *a == access).unwrap_or(0))
                        .child(Tab::new().flex_1().label(t!("Нет")))
                        .child(Tab::new().flex_1().label(t!("Спрашивать")))
                        .child(
                            Tab::new()
                                .flex_1()
                                .label(t!("Сразу"))
                                .disabled(production)
                                .when(production, |tab| tab.opacity(0.4)),
                        )
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            let access = ACCESS[*at];
                            this.change_host(cx, |host| host.set_agent_access(access));
                        })),
                    None,
                    cx,
                )
                .child(div().text_size(px(12.)).text_color(dim).child(
                    match (access, production) {
                        (AgentAccess::None, _) => t!("Агенты не видят этот хост"),
                        (AgentAccess::Ask, true) => t!("На боевом сервере агент всегда спрашивает"),
                        (AgentAccess::Ask, false) => t!("Каждое действие нужно разрешить"),
                        (AgentAccess::Allow, _) => t!("Выполняет без вопросов"),
                    },
                )),
            )
            .child(field(
                t!("Группа"),
                input(Field::Group, t!("Группа")),
                None,
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(div().flex_1().text_size(px(13.)).child(t!("Блоки команд")))
                            .child(
                                Switch::new("host-blocks")
                                    .checked(host.blocks)
                                    .accessibility_label(t!("Блоки команд"))
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.change_host(cx, |host| host.blocks = on);
                                    })),
                            ),
                    )
                    .child(div().text_size(px(12.)).text_color(dim).child(t!(
                        "Время и ошибка у каждой команды. Работает с bash, начнёт действовать \
                         со следующего подключения."
                    ))),
            );
        let body = match self.details_tab {
            DetailsTab::Settings => div()
                .id("details-form")
                .size_full()
                .child(form)
                .overflow_y_scrollbar()
                .into_any_element(),
            DetailsTab::Snippets => div()
                .id("details-snippets")
                .size_full()
                .pt_2()
                .children(self.host_snippets.clone())
                .into_any_element(),
        };
        Some(
            v_flex()
                .id("details")
                .size_full()
                .child(top)
                .child(div().flex_1().min_h_0().child(body))
                .into_any_element(),
        )
    }
}
