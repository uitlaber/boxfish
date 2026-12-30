//! The «Ключи» page: the keys Boxfish keeps, and the card of the chosen one.
//!
//! The disk is never read while drawing: the page and the host card show what
//! was read last, see [`Boxfish::refresh_keys`].

use crate::{
    app::{Boxfish, DeleteSelected, HOSTS_CONTEXT, SelectNext, SelectPrevious, View},
    details::{Busy, NOTICE},
    keys_dialogs::{self, KeyForm, Source},
    widgets::{empty_state, environment_label, field, os_badge},
};
use boxfish_core::{
    kept::{self, KeptKey, KeptKeys, Listing},
    model::Host,
    secrets::{self, Store, Wanted},
    ssh::SecretText,
};
use futures::future::Either;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{path::PathBuf, time::Duration};

/// How long a button says that it has copied.
const COPIED: Duration = Duration::from_secs(2);
const CARD_WIDTH: f32 = 272.;

/// A public key that was just copied; forgets itself.
#[derive(Default)]
pub struct Copied(Option<(String, Task<()>)>);

impl Copied {
    pub fn shows(&self, line: &str) -> bool {
        self.0.as_ref().is_some_and(|(was, _)| was == line)
    }

    /// Puts the line on the clipboard and says so for a while.
    pub fn copy<T: 'static>(
        line: String,
        at: fn(&mut T) -> &mut Copied,
        cx: &mut Context<T>,
    ) -> Copied {
        cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
        let timer = cx.background_executor().timer(COPIED);
        // Replacing the task drops the one before it, so its time ends nothing.
        let forget = cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                *at(this) = Copied::default();
                cx.notify();
            })
            .ok();
        });
        cx.notify();
        Copied(Some((line, forget)))
    }
}

/// The public line in a box, and the button that copies it.
pub fn public_box(id: &'static str, line: String, copied: bool, cx: &App) -> (Div, Button) {
    let theme = cx.theme();
    let text = div()
        .id(id)
        .test_support()
        .aria_label(line.clone())
        .p(px(8.))
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .font_family(theme.mono_font_family.clone())
        .text_size(px(11.5))
        .line_height(px(17.))
        .max_h(px(120.))
        .overflow_y_scroll()
        .child(unbroken(&line));
    let text = div().child(text);
    let button = Button::new(SharedString::from(format!("copy-{id}")))
        .w_full()
        .icon(match copied {
            true => IconName::Check,
            false => IconName::Copy,
        })
        .label(match copied {
            true => t!("Скопировано"),
            false => t!("Копировать открытый ключ"),
        });
    (text, button)
}

/// A line with hardly a place to break at, cut where the width ends. Wrapping
/// it as text would leave rows half empty.
fn unbroken(line: &str) -> Div {
    let mut rest = line;
    let pieces = std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        // Short enough to fill a row, long enough not to make an element of
        // every letter.
        let at = rest.char_indices().nth(4).map_or(rest.len(), |(at, _)| at);
        let (piece, after) = rest.split_at(at);
        rest = after;
        Some(div().flex_none().child(piece.to_string()))
    });
    div().flex().flex_wrap().children(pieces)
}

/// What stands under a new key and on its card.
pub fn backup_hint(cx: &App) -> Div {
    let text = t!("Сохрани копию в файл: после переустановки системы ключ из Boxfish не открыть.");
    said("backup-hint", text)
        .text_size(px(12.))
        .text_color(cx.theme().muted_foreground)
}

/// A line of text that tests and screen readers can find.
pub fn said(id: &'static str, text: impl Into<SharedString>) -> Div {
    let text = text.into();
    div().child(
        div()
            .id(id)
            .test_support()
            .aria_label(text.clone())
            .child(text),
    )
}

pub fn key_square(side: f32, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .size(px(side))
        .justify_center()
        .rounded(px(side / 4.))
        .bg(cx.theme().border)
        .child(Icon::new(IconName::Key).size(px(side * 0.58)))
}

pub struct KeysState {
    /// What was read last; `None` before the first reading.
    pub listing: Option<Listing>,
    reading: Option<Task<()>>,
    problem: Option<SharedString>,
    pub selected: Option<String>,
    pub search: Entity<InputState>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    name: Entity<InputState>,
    password: Entity<InputState>,
    /// The box for the password is open.
    replacing: bool,
    /// Whether the password of the selected key is saved.
    saved: Option<bool>,
    busy: Busy,
    looking: Option<Task<()>>,
    copied: Copied,
    /// The dialog that adds or makes a key, while there is one.
    pub form: WeakEntity<KeyForm>,
    /// Waits for the connection a key is to be installed over.
    pub installing: Option<Task<()>>,
}

impl KeysState {
    pub fn new(window: &mut Window, cx: &mut Context<Boxfish>) -> (Self, Vec<Subscription>) {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Найти ключ")));
        let name = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let shown = this.shown_keys(cx);
                        let at = this.keys.selected.as_ref();
                        if !shown.iter().any(|key| Some(&key.id) == at) {
                            this.select_key(shown.first().map(|key| key.id.clone()), window, cx);
                        }
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        this.commit_key_name(window, cx)
                    }
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &password,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.save_key_password(window, cx);
                    }
                },
            ),
        ];
        let state = Self {
            listing: None,
            reading: None,
            problem: None,
            selected: None,
            search,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            name,
            password,
            replacing: false,
            saved: None,
            busy: Busy::No,
            looking: None,
            copied: Copied::default(),
            form: WeakEntity::new_invalid(),
            installing: None,
        };
        (state, subscriptions)
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(t!("Найти ключ"), window, cx)
        });
    }

    pub fn key(&self, id: &str) -> Option<&KeptKey> {
        self.listing.as_ref()?.keys.iter().find(|key| key.id == id)
    }

    fn selected_key(&self) -> Option<&KeptKey> {
        self.key(self.selected.as_deref()?)
    }
}

impl Boxfish {
    pub fn kept_keys(&self) -> Option<KeptKeys> {
        self.connect_env.keys.clone()
    }

    /// Reads the list of keys aside; a later call takes the place of one that
    /// has not ended.
    pub fn refresh_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keys) = self.kept_keys() else {
            return;
        };
        self.keys.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let listing = kept::aside(move || keys.list()).await;
            this.update_in(cx, |this, window, cx| {
                match listing {
                    Ok(Ok(listing)) => this.show_keys(listing, window, cx),
                    Ok(Err(error)) => this.keys.problem = Some(error.to_string().into()),
                    Err(error) => this.keys.problem = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn show_keys(&mut self, listing: Listing, window: &mut Window, cx: &mut Context<Self>) {
        let of_host = self.selected_host().and_then(|host| host.key_id.clone());
        let before = of_host.as_deref().and_then(|id| self.keys.key(id).cloned());
        let shown = self.keys.selected_key().cloned();
        self.keys.problem = None;
        self.keys.listing = Some(listing);
        // The host card may have been waiting to learn about its key.
        if before.as_ref() != of_host.as_deref().and_then(|id| self.keys.key(id)) {
            self.refresh_secrets(window, cx);
        }
        match self.keys.selected_key() {
            Some(key) if Some(key) == shown.as_ref() => {}
            Some(_) => self.fill_key_card(window, cx),
            None => {
                let first = self.shown_keys(cx).first().map(|key| key.id.clone());
                self.keys.selected = None;
                self.select_key(first, window, cx);
            }
        }
    }

    /// The keys the search leaves, in the order they are drawn.
    pub fn shown_keys(&self, cx: &App) -> Vec<KeptKey> {
        let query = self.keys.search.read(cx).value().to_lowercase();
        let all = self.keys.listing.iter().flat_map(|listing| &listing.keys);
        all.filter(|key| {
            let text = format!("{} {}", key.name, key.kind_text()).to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        })
        .cloned()
        .collect()
    }

    pub fn select_key(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.keys.selected == id {
            return;
        }
        self.commit_key_name(window, cx);
        self.keys.selected = id;
        self.fill_key_card(window, cx);
        cx.notify();
    }

    fn fill_key_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.keys.selected_key().map(|key| key.name.clone());
        self.keys.name.update(cx, |input, cx| {
            input.set_value(name.unwrap_or_default(), window, cx)
        });
        self.keys.replacing = false;
        self.keys.busy = Busy::No;
        self.keys
            .password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.keys.saved = None;
        self.keys.looking = None;
        let Some(id) = self
            .keys
            .selected_key()
            .filter(|k| k.locked)
            .map(|k| k.id.clone())
        else {
            return;
        };
        let keys = self.kept_keys();
        let look = move |store: &dyn Store, wanted: &Wanted| match keys {
            Some(keys) => Ok(keys.password_saved(&id, store, wanted)?),
            None => Ok(false),
        };
        self.keys.looking = self.with_key_store(look, window, cx, |this, saved, _, _| {
            this.keys.saved = Some(saved);
        });
    }

    /// Asks again about the key already on the card, leaving the box and what
    /// is typed in it alone.
    pub fn recheck_key_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Whatever is at work on it now tells the news itself.
        if self.keys.busy != Busy::No {
            return;
        }
        let (Some(store), Some(keys)) = (self.connect_env.secrets.clone(), self.kept_keys()) else {
            return;
        };
        let Some(id) = self
            .keys
            .selected_key()
            .filter(|key| key.locked)
            .map(|key| key.id.clone())
        else {
            return;
        };
        self.keys.looking = Some(cx.spawn_in(window, async move |this, cx| {
            let account = id.clone();
            let saved = secrets::aside(&store, move |store, wanted| {
                Ok(keys.password_saved(&account, store, wanted)?)
            })
            .await;
            this.update(cx, |this, cx| {
                if this.keys.selected.as_ref() != Some(&id) {
                    return;
                }
                if let Some(saved) = this.report(saved, cx) {
                    this.keys.saved = Some(saved);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Lets the change end, whatever is shown by then, and tells the host card:
    /// it may speak of the same password.
    fn then_recheck_host(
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
            this.update_in(cx, |this, window, cx| this.recheck_secrets(window, cx))
                .ok();
        })
        .detach();
    }

    /// Works with the store for the key on the card, which says so meanwhile.
    fn with_key_store<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&dyn Store, &Wanted) -> anyhow::Result<T> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Boxfish, T, &mut Window, &mut Context<Boxfish>) + 'static,
    ) -> Option<Task<()>> {
        let store = self.connect_env.secrets.clone()?;
        let id = self.keys.selected.clone();
        self.keys.busy = Busy::Working;
        cx.notify();
        Some(cx.spawn_in(window, async move |this, cx| {
            let work = secrets::aside(&store, work);
            let mut work = std::pin::pin!(work);
            let notice = cx.background_executor().timer(NOTICE);
            let result = match futures::future::select(&mut work, notice).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => {
                    this.update(cx, |this, cx| {
                        if this.keys.selected == id {
                            this.keys.busy = Busy::Asking;
                            cx.notify();
                        }
                    })
                    .ok();
                    work.await
                }
            };
            this.update_in(cx, |this, window, cx| {
                let result = this.report(result, cx);
                if this.keys.selected == id {
                    this.keys.busy = Busy::No;
                    if let Some(value) = result {
                        done(this, value, window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }))
    }

    /// Keeps the name typed on the card, if it is another one and not empty.
    pub fn commit_key_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.keys.name.read(cx).value().trim().to_string();
        let Some(key) = self.keys.selected_key() else {
            return;
        };
        if typed.is_empty() || typed == key.name {
            return;
        }
        let (id, Some(keys)) = (key.id.clone(), self.kept_keys()) else {
            return;
        };
        // Shown at once: leaving the card must not bring the old name back.
        if let Some(listing) = &mut self.keys.listing {
            for key in listing.keys.iter_mut().filter(|key| key.id == id) {
                key.name.clone_from(&typed);
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            let renamed = kept::aside(move || keys.rename(&id, &typed)).await;
            this.update_in(cx, |this, window, cx| {
                let renamed = renamed.and_then(|renamed| Ok(renamed?));
                this.report(renamed, cx);
                this.refresh_keys(window, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn save_key_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.keys.password.read(cx).value();
        let (Some(id), Some(keys)) = (self.keys.selected.clone(), self.kept_keys()) else {
            return;
        };
        if value.is_empty() || self.keys.busy != Busy::No {
            return;
        }
        let password = SecretText::from(value.as_ref());
        let save =
            move |store: &dyn Store, _: &Wanted| Ok(keys.save_password(&id, &password, store)?);
        // An answer still on its way is older than what is about to happen.
        self.keys.looking = None;
        let saving = self.with_key_store(save, window, cx, |this, (), window, cx| {
            this.keys.saved = Some(true);
            this.keys.replacing = false;
            this.keys
                .password
                .update(cx, |input, cx| input.set_value("", window, cx));
        });
        self.then_recheck_host(saving, window, cx);
    }

    fn forget_key_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(id), Some(keys)) = (self.keys.selected.clone(), self.kept_keys()) else {
            return;
        };
        let forget = move |store: &dyn Store, _: &Wanted| Ok(keys.forget_password(&id, store)?);
        self.keys.looking = None;
        let forgetting = self.with_key_store(forget, window, cx, |this, (), _, _| {
            this.keys.saved = Some(false);
            this.keys.replacing = false;
        });
        self.then_recheck_host(forgetting, window, cx);
    }

    fn ask_save_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.keys.selected_key() else {
            return;
        };
        let (id, name) = (key.id.clone(), file_name(&key.name));
        let folder = std::env::home_dir().unwrap_or_default();
        let answer = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = answer.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.save_key_to(&id, path, window, cx)
            })
            .ok();
        })
        .detach();
    }

    pub fn save_key_to(
        &mut self,
        id: &str,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(keys), Some(key)) = (self.kept_keys(), self.keys.key(id)) else {
            return;
        };
        let (id, locked) = (id.to_string(), key.locked);
        cx.spawn_in(window, async move |this, cx| {
            let saved = kept::aside(move || keys.save_to(&id, &path)).await;
            this.update_in(cx, |this, window, cx| {
                let saved = saved.and_then(|saved| Ok(saved?));
                if this.report(saved, cx).is_some() {
                    let note = match locked {
                        true => t!("Ключ сохранён в файл. Файл защищён паролем ключа."),
                        false => t!("Ключ сохранён в файл. Файл не защищён паролем: \
                             кто получит его, сможет войти."),
                    };
                    window.push_notification(note, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn ask_delete_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(key)) = (&self.store, self.keys.selected_key()) else {
            return;
        };
        let title = SharedString::from(t!("Удалить ключ «{}»?", key.name));
        let names: Vec<&str> = kept::hosts_using(&key.id, &store.hosts)
            .iter()
            .map(|host| host.name.as_str())
            .collect();
        let text = match names.is_empty() {
            true => t!("Копия ключа в Boxfish пропадёт. Открытый ключ на серверах останется.")
                .to_string(),
            false => t!(
                "По этому ключу перестанут входить хосты: {}. Открытый ключ на серверах \
                 останется.",
                names.join(", ")
            ),
        };
        let (this, id) = (cx.entity(), key.id.clone());
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, id) = (this.clone(), id.clone());
            dialog
                .title(title.clone())
                .description(text.clone())
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(t!("Удалить"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| this.delete_key(id.clone(), window, cx));
                    true
                })
        });
    }

    fn delete_key(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(keys), Some(store)) = (self.kept_keys(), self.connect_env.secrets.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let deleted =
                secrets::aside(&store, move |store, _| Ok(keys.delete(&id, store)?)).await;
            this.update_in(cx, |this, window, cx| {
                this.report(deleted, cx);
                this.refresh_keys(window, cx);
                this.keys.focus.focus(window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn move_key(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.shown_keys(cx).into_iter().map(|key| key.id).collect();
        if ids.is_empty() {
            return;
        }
        let at = self
            .keys
            .selected
            .as_ref()
            .and_then(|id| ids.iter().position(|other| other == id));
        let next = match at {
            Some(at) => at.saturating_add_signed(by).min(ids.len() - 1),
            None => 0,
        };
        self.select_key(Some(ids[next].clone()), window, cx);
        self.keys.scroll.scroll_to_item(next);
    }

    fn usage(&self, id: &str) -> String {
        let hosts = self.store.as_ref().map_or(&[][..], |store| &store.hosts);
        match kept::hosts_using(id, hosts).len() {
            0 => t!("не используется").into(),
            n => plural!(n, "хост", "хоста", "хостов"),
        }
    }

    fn key_row(&self, key: &KeptKey, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let on = self.keys.selected.as_ref() == Some(&key.id);
        let id = key.id.clone();
        let usage = self.usage(&key.id);
        h_flex()
            .id(SharedString::from(format!("row-{}", key.id)))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(format!("{}, {}, {usage}", key.name, key.kind_text()))
            .aria_selected(on)
            .flex_none()
            .h(px(46.))
            .mx_2()
            .px_2()
            .gap_3()
            .rounded(theme.radius)
            .map(|this| {
                if on {
                    this.bg(theme.list_active)
                } else {
                    this.hover(|this| this.bg(theme.list_hover))
                }
            })
            .child(key_square(28., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(px(19.))
                            .child(key.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(theme.muted_foreground)
                            .child(key.kind_text()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(usage),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.keys.focus.focus(window, cx);
                this.select_key(Some(id.clone()), window, cx);
            }))
            .into_any_element()
    }

    fn add_key_menu(&self, button: Button, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        button.dropdown_menu(move |menu, _, _| add_key_items(menu.min_w(px(220.)), &this, None))
    }

    fn keys_list(&mut self, cx: &mut Context<Self>) -> Div {
        let toolbar = h_flex()
            .flex_none()
            .gap_2()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let by = match event.keystroke.key.as_str() {
                            "down" => 1,
                            "up" => -1,
                            "escape" => {
                                this.keys.focus.focus(window, cx);
                                return cx.stop_propagation();
                            }
                            _ => return,
                        };
                        this.move_key(by, window, cx);
                        cx.stop_propagation();
                    }))
                    .child(
                        Input::new(&self.keys.search)
                            .id("key-search")
                            .aria_label(t!("Найти ключ"))
                            .cleanable(true)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .size(px(16.))
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    ),
            )
            .child(
                self.add_key_menu(
                    Button::new("add-key")
                        .icon(IconName::Plus)
                        .label(t!("Добавить")),
                    cx,
                ),
            );

        let shown = self.shown_keys(cx);
        let empty = self
            .keys
            .listing
            .as_ref()
            .is_some_and(|listing| listing.keys.is_empty());
        let lines: Vec<AnyElement> = match &self.keys.listing {
            None if self.kept_keys().is_none() => {
                vec![empty_state(t!("Ключи недоступны."), cx).into_any_element()]
            }
            None => Vec::new(),
            Some(_) if empty => vec![
                empty_state(t!("Ключей пока нет."), cx)
                    .child(
                        said(
                            "keys-about",
                            t!("Boxfish хранит свою зашифрованную копию ключа: один ключ \
                             подходит многим хостам, а пароль от него вводится один раз."),
                        )
                        .max_w(px(380.))
                        .text_center()
                        .text_size(px(13.)),
                    )
                    .child(
                        self.add_key_menu(
                            Button::new("add-first-key")
                                .primary()
                                .icon(IconName::Plus)
                                .label(t!("Добавить ключ")),
                            cx,
                        ),
                    )
                    .into_any_element(),
            ],
            Some(_) if shown.is_empty() => {
                vec![empty_state(t!("Такого ключа нет в списке."), cx).into_any_element()]
            }
            Some(_) => shown.iter().map(|key| self.key_row(key, cx)).collect(),
        };
        let damaged = self
            .keys
            .listing
            .iter()
            .flat_map(|listing| &listing.damaged);
        let mut problems: Vec<SharedString> = damaged
            .map(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                t!("Повреждённый файл ключа: keys/{}", name).into()
            })
            .collect();
        problems.extend(self.keys.problem.clone());

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(toolbar)
            .child(
                div()
                    .id("key-list")
                    .role(Role::ListBox)
                    .aria_label(t!("Ключи"))
                    .key_context(HOSTS_CONTEXT)
                    .test_support()
                    .track_focus(&self.keys.focus)
                    .on_action(
                        cx.listener(|this, _: &SelectNext, window, cx| {
                            this.move_key(1, window, cx)
                        }),
                    )
                    .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                        this.move_key(-1, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &DeleteSelected, window, cx| {
                        this.ask_delete_key(window, cx)
                    }))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("key-lines")
                            .size_full()
                            .gap(px(2.))
                            .track_scroll(&self.keys.scroll)
                            .overflow_y_scroll()
                            .children(lines),
                    )
                    .vertical_scrollbar(&self.keys.scroll),
            )
            .children((!problems.is_empty()).then(|| {
                v_flex()
                    .id("damaged-keys")
                    .test_support()
                    .aria_label(problems.join("\n"))
                    .flex_none()
                    .gap_1()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_size(px(12.))
                    .text_color(cx.theme().danger)
                    .children(problems.into_iter().map(|line| div().child(line)))
            }))
    }

    fn key_password(&self, key: &KeptKey, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let framed = |id: &'static str| {
            h_flex()
                .id(id)
                .test_support()
                .h(px(32.))
                .justify_between()
                .pl(px(10.))
                .pr_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
        };
        if !key.locked {
            return framed("key-no-password")
                .child(t!("Без пароля"))
                .into_any_element();
        }
        if self.keys.busy != Busy::No {
            return framed("key-busy")
                .text_color(theme.muted_foreground)
                .when(self.keys.busy == Busy::Asking, |row| {
                    row.child(secrets::waits_short())
                })
                .into_any_element();
        }
        let replace = |id: &'static str, label: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .label(label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.keys.replacing = true;
                    this.keys
                        .password
                        .update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                }))
        };
        let saved = self.keys.saved == Some(true);
        if self.keys.replacing {
            return h_flex()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.keys.password)
                            .id("key-password")
                            .aria_label(t!("Пароль ключа"))
                            .mask_toggle(),
                    ),
                )
                .child(
                    Button::new("key-password-save")
                        .icon(IconName::Check)
                        .tooltip(t!("Сохранить пароль ключа"))
                        .accessibility_label(t!("Сохранить пароль ключа"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_key_password(window, cx)),
                        ),
                )
                .child(
                    Button::new("key-password-keep")
                        .icon(IconName::X)
                        .tooltip(t!("Отмена"))
                        .accessibility_label(t!("Отмена"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.fill_key_card(window, cx);
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        if saved {
            return framed("key-password-saved")
                .child(t!("Сохранён"))
                .child(
                    h_flex()
                        .child(replace("key-password-replace", t!("Заменить")))
                        .child(
                            Button::new("key-password-delete")
                                .ghost()
                                .small()
                                .icon(IconName::Trash)
                                .tooltip(t!("Удалить пароль"))
                                .accessibility_label(t!("Удалить пароль"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.forget_key_password(window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        framed("key-password-ask")
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(t!("Спрашивать при входе")),
            )
            .child(replace("key-password-set", t!("Сохранить")))
            .into_any_element()
    }

    fn key_card(&self, key: &KeptKey, cx: &mut Context<Self>) -> Div {
        let dim = cx.theme().muted_foreground;
        let this = cx.weak_entity();
        let more = Button::new("key-more")
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .tooltip(t!("Сохранить в файл, удалить"))
            .accessibility_label(t!("Ещё"))
            .dropdown_menu(move |menu, _, _| {
                let on = |run: fn(&mut Boxfish, &mut Window, &mut Context<Boxfish>)| {
                    let this = this.clone();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| run(this, window, cx));
                    }
                };
                menu.item(
                    PopupMenuItem::new(t!("Сохранить в файл…")).on_click(on(Boxfish::ask_save_key)),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t!("Удалить"))
                        .danger()
                        .on_click(on(Boxfish::ask_delete_key)),
                )
            });
        let line = key.public_line();
        let copied = self.keys.copied.shows(&line);
        let (public, copy) = public_box("public-key", line.clone(), copied, cx);
        let copy = copy.on_click(cx.listener(move |this, _, _, cx| {
            this.keys.copied =
                Copied::copy(line.clone(), |this: &mut Self| &mut this.keys.copied, cx);
        }));
        let id = key.id.clone();
        let hosts: Vec<Host> = self.store.as_ref().map_or_else(Vec::new, |store| {
            kept::hosts_using(&key.id, &store.hosts)
                .into_iter()
                .cloned()
                .collect()
        });
        let caption = |text: &'static str| div().text_size(px(13.)).text_color(dim).child(text);
        let empty_name = self
            .keys
            .name
            .read(cx)
            .value()
            .trim()
            .is_empty()
            .then_some(t!("Укажите название"));
        let used = v_flex()
            .gap_1()
            .child(caption(t!("Где используется")))
            .when(hosts.is_empty(), |this| {
                this.child(
                    said("key-unused", t!("Пока ни на одном хосте"))
                        .text_size(px(13.))
                        .text_color(dim),
                )
            })
            .children(hosts.iter().map(|host| {
                let id = host.id.clone();
                h_flex()
                    .id(SharedString::from(format!("used-{}", host.id)))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(host.name.clone())
                    .tab_index(0)
                    .gap_2()
                    .h(px(30.))
                    .px_1()
                    .rounded(cx.theme().radius)
                    .hover(|this| this.bg(cx.theme().list_hover))
                    .focus_visible(|this| this.border_1().border_color(cx.theme().ring))
                    .child(os_badge(host.os.as_ref(), 20., cx))
                    .child(div().min_w_0().truncate().child(host.name.clone()))
                    .children(environment_label(host, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_host_settings(id.clone(), window, cx)
                    }))
            }));
        let body = v_flex()
            .p_4()
            .gap(px(13.))
            .child(
                h_flex()
                    .gap_3()
                    .child(key_square(38., cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(key.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .text_color(dim)
                                    .child(key.kind_text()),
                            ),
                    )
                    .child(more),
            )
            .child(field(
                t!("Название"),
                Input::new(&self.keys.name)
                    .id("key-name")
                    .aria_label(t!("Название")),
                empty_name,
                cx,
            ))
            .child(field(
                t!("Пароль ключа"),
                self.key_password(key, cx),
                None,
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(caption(t!("Открытый ключ")))
                    .child(public),
            )
            .child(copy)
            .child(
                Button::new("install-key")
                    .w_full()
                    .primary()
                    .icon(IconName::Upload)
                    .label(t!("Установить на хост…"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_install_host(id.clone(), window, cx)
                    })),
            )
            .child(
                v_flex().gap_1().child(caption(t!("Отпечаток"))).child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .child(unbroken(&key.fingerprint)),
                ),
            )
            .child(used)
            .child(backup_hint(cx));
        div().child(
            div()
                .id("key-card")
                .test_support()
                .size_full()
                .child(div().size_full().child(body).overflow_y_scrollbar()),
        )
    }

    pub fn keys_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        debug_assert!(self.view == View::Keys);
        let narrow = Self::is_narrow(window);
        let list = self.keys_list(cx);
        let card = self.keys.selected_key().cloned().map(|key| {
            let card = self.key_card(&key, cx).border_color(cx.theme().border);
            match narrow {
                // Under the list, which keeps a few rows.
                true => card.flex_none().h(relative(0.62)).w_full().border_t_1(),
                false => card.flex_none().w(px(CARD_WIDTH)).h_full().border_l_1(),
            }
        });
        let page = match narrow {
            true => v_flex(),
            false => h_flex().items_stretch(),
        };
        page.flex_1().min_w_0().h_full().child(list).children(card)
    }
}

/// The three ways to add a key; `host` is to sign in with what gets added.
pub fn add_key_items(
    menu: PopupMenu,
    app: &WeakEntity<Boxfish>,
    host: Option<String>,
) -> PopupMenu {
    let item = |label: &'static str, icon: IconName, source: Source| {
        let (app, host) = (app.clone(), host.clone());
        PopupMenuItem::new(label)
            .icon(icon)
            .on_click(move |_, window, cx| {
                let host = host.clone();
                let _ = app.update(cx, |app, cx| {
                    keys_dialogs::add_key(app, source, host, window, cx)
                });
            })
    };
    menu.item(item(t!("Из файла…"), IconName::FileText, Source::File))
        .item(item(
            t!("Вставить текст…"),
            IconName::ClipboardPaste,
            Source::Paste,
        ))
        .item(item(t!("Создать новый…"), IconName::Key, Source::Create))
}

/// A name for the file a key is saved to.
fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || " -_.".contains(c) => c,
            _ => '_',
        })
        .take(60)
        .collect();
    let safe = safe.trim().trim_matches('.').replace(' ', "_");
    match safe.is_empty() {
        true => "id_key".into(),
        false => safe,
    }
}
