//! One list of snippets in three places: beside a session, on a host's tab
//! and on the page with all of them.

use crate::dialogs::{self, CloseForm, FORM_CONTEXT};
use crate::snippets::{Owner, SnippetChange, paste_text};
use boxfish_core::model::{Environment, HostId, Snippet, new_id};
use boxfish_core::store::Store;
use boxfish_core::variables::{self, Part, is_forbidden};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnippetView {
    /// Beside the terminal: a click pastes, ▷ runs.
    Session(HostId),
    /// The "Сниппеты" tab of a host.
    HostTab(HostId),
    /// Every snippet, grouped by host.
    Page,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnippetEvent {
    /// Apply to the store, save the hosts and call [`Snippets::set_data`].
    Change(SnippetChange),
    /// Put the text on the prompt without running it, through
    /// `TerminalView::paste_text`: it uses bracketed paste and asks first
    /// when the program does not support it.
    Paste {
        host_id: HostId,
        text: String,
        multiline: bool,
    },
    /// Run now; the keys are [`crate::run_bytes`] of the command.
    Run { host_id: HostId, command: String },
    /// The fields were closed with nothing sent: the keys go back to the
    /// terminal.
    Dismissed,
}

struct HostData {
    id: HostId,
    name: SharedString,
    production: bool,
    snippets: Vec<Snippet>,
}

struct Form {
    /// The snippet being changed; `None` when adding.
    editing: Option<String>,
    /// The group the form is shown in.
    place: Owner,
    /// The host it belongs to when not shared, when one is known.
    host: Option<HostId>,
    shared: bool,
    name: Entity<InputState>,
    command: Entity<TextareaState>,
    missing: bool,
    _subscriptions: [Subscription; 2],
}

/// The fields of a snippet with variables, open inside its row.
struct Fill {
    id: String,
    /// The command as it was when the fields opened.
    command: String,
    /// What Enter does: run, or only insert.
    run: bool,
    /// By name, in the order shown.
    fields: Vec<(String, Entity<InputState>)>,
    /// A paste with a line break or a control character was turned away.
    refused: bool,
    /// Still to be scrolled into view.
    reveal: Rc<Cell<bool>>,
    _subscriptions: Vec<Subscription>,
}

/// The command with its variables marked. A variable with a value shows it;
/// one without shows its name.
fn marked(command: &str, value: impl Fn(&str) -> Option<String>) -> (String, Vec<Range<usize>>) {
    let (mut text, mut names) = (String::new(), Vec::new());
    for part in variables::parts(command) {
        match part {
            Part::Text(part) => text.push_str(part),
            Part::Variable { name, .. } => match value(name) {
                Some(value) => text.push_str(&value),
                None => {
                    let from = text.len();
                    text.push_str(name);
                    names.push(from..text.len());
                }
            },
        }
    }
    (text, names)
}

fn highlighted(text: String, names: Vec<Range<usize>>, cx: &App) -> StyledText {
    let style = HighlightStyle {
        color: Some(cx.theme().foreground),
        background_color: Some(cx.theme().primary.opacity(0.28)),
        ..HighlightStyle::default()
    };
    StyledText::new(text).with_highlights(names.into_iter().map(|range| (range, style)))
}

/// The first line of a command for a list, its variables marked.
pub fn command_line(command: &str, cx: &App) -> StyledText {
    let (mut text, mut names) = marked(command, |_| None);
    if let Some(end) = text.find('\n') {
        let end = text[..end].trim_end_matches('\r').len();
        text.truncate(end);
        names.retain(|name| name.end <= end);
        text.push_str(" …");
    }
    highlighted(text, names, cx)
}

/// What a menu item does with the snippet it was opened on.
type MenuRun = Box<dyn Fn(&mut Snippets, &str, &mut Window, &mut Context<Snippets>)>;

/// What a row carries while it is dragged.
#[derive(Clone)]
struct Dragged {
    id: String,
    name: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(220.))
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_size(px(13.))
            .truncate()
            .child(self.name.clone())
    }
}

pub struct Snippets {
    view: SnippetView,
    hosts: Vec<HostData>,
    shared: Vec<Snippet>,
    search: Option<Entity<InputState>>,
    form: Option<Form>,
    fill: Option<Fill>,
    /// What was last typed, by snippet and name. These may be secrets: they
    /// live only here, as long as the tab, and are never saved or logged.
    remembered: HashMap<String, BTreeMap<String, String>>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    _search: Option<Subscription>,
}

impl EventEmitter<SnippetEvent> for Snippets {}

impl Focusable for Snippets {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Snippets {
    pub fn new(
        view: SnippetView,
        store: &Store,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = (view == SnippetView::Page)
            .then(|| cx.new(|cx| InputState::new(window, cx).placeholder(t!("Найти сниппет"))));
        let subscription = search.as_ref().map(|search| {
            cx.subscribe(search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
        });
        let mut this = Self {
            view,
            hosts: Vec::new(),
            shared: Vec::new(),
            search,
            form: None,
            fill: None,
            remembered: HashMap::new(),
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            _search: subscription,
        };
        this.set_data(store, cx);
        this
    }

    /// Texts the fields keep, in the language of now.
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &self.search {
            search.update(cx, |input, cx| {
                input.set_placeholder(t!("Найти сниппет"), window, cx)
            });
        }
        if let Some(form) = &self.form {
            form.name.update(cx, |input, cx| {
                input.set_placeholder(t!("Например, Логи"), window, cx)
            });
        }
        cx.notify();
    }

    /// Takes a fresh copy of what the store holds.
    pub fn set_data(&mut self, store: &Store, cx: &mut Context<Self>) {
        self.hosts = store
            .hosts
            .iter()
            .map(|host| HostData {
                id: host.id.clone(),
                name: host.name.clone().into(),
                production: host.environment == Environment::Production,
                snippets: host.snippets.clone(),
            })
            .collect();
        self.shared = store.shared_snippets.clone();
        // A form for something that has gone has nothing to change.
        let gone = self.form.as_ref().is_some_and(|form| {
            let lost = |id: &String| self.find(id).is_none();
            let homeless = match &form.place {
                Owner::Host(id) => self.host(id).is_none(),
                Owner::Shared => false,
            };
            homeless || form.editing.as_ref().is_some_and(lost)
        });
        if gone {
            self.form = None;
        }
        // Nor do fields of a command that is no longer what it was.
        if self.fill.as_ref().is_some_and(|fill| {
            self.find(&fill.id)
                .is_none_or(|(_, snippet)| paste_text(&snippet.command) != fill.command)
        }) {
            self.fill = None;
        }
        cx.notify();
    }

    /// Points a session panel or a host tab at another host.
    pub fn set_view(&mut self, view: SnippetView, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.form = None;
            self.fill = None;
            cx.notify();
        }
    }

    fn host(&self, id: &str) -> Option<&HostData> {
        self.hosts.iter().find(|host| host.id == id)
    }

    fn view_host(&self) -> Option<&HostData> {
        match &self.view {
            SnippetView::Session(id) | SnippetView::HostTab(id) => self.host(id),
            SnippetView::Page => None,
        }
    }

    fn find(&self, id: &str) -> Option<(Owner, &Snippet)> {
        if let Some(snippet) = self.shared.iter().find(|s| s.id == id) {
            return Some((Owner::Shared, snippet));
        }
        self.hosts.iter().find_map(|host| {
            let snippet = host.snippets.iter().find(|s| s.id == id)?;
            Some((Owner::Host(host.id.clone()), snippet))
        })
    }

    fn open_form(
        &mut self,
        place: Owner,
        editing: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = editing
            .as_ref()
            .and_then(|id| self.find(id))
            .map(|f| f.1.clone());
        // The form takes the place of the row, fields and all.
        if self.fill.as_ref().map(|fill| &fill.id) == editing.as_ref() {
            self.fill = None;
        }
        let host = match &place {
            Owner::Host(id) => Some(id.clone()),
            Owner::Shared => self.view_host().map(|host| host.id.clone()),
        };
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Например, Логи"))
                .default_value(old.as_ref().map_or_else(String::new, |s| s.name.clone()))
        });
        let command = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("tail -f app.log")
                .default_value(old.map_or_else(String::new, |s| s.command))
        });
        command.update(cx, |state, cx| state.focus(window, cx));
        let subscriptions = [
            cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            }),
            cx.subscribe(&command, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(form) = &mut this.form
                {
                    form.missing = false;
                    cx.notify();
                }
            }),
        ];
        self.form = Some(Form {
            shared: place == Owner::Shared,
            editing,
            place,
            host,
            name,
            command,
            missing: false,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let command = paste_text(&form.command.read(cx).value());
        if command.trim().is_empty() {
            form.missing = true;
            cx.notify();
            return;
        }
        let mut name = form.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            name = command
                .trim()
                .lines()
                .next()
                .unwrap_or_default()
                .to_string();
        }
        let owner = match &form.host {
            Some(host) if !form.shared => Owner::Host(host.clone()),
            _ => Owner::Shared,
        };
        let id = form.editing.clone().unwrap_or_else(new_id);
        let snippet = Snippet { id, name, command };
        let change = match form.editing {
            Some(_) => SnippetChange::Edit { owner, snippet },
            None => SnippetChange::Add { owner, snippet },
        };
        cx.emit(SnippetEvent::Change(change));
        self.close_form(window, cx);
    }

    /// Opens the fields of a snippet with variables; `false` when it has
    /// none, or this is not a terminal's panel. `run` is what Enter will do.
    pub fn open_fill(
        &mut self,
        id: &str,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.view, SnippetView::Session(_)) {
            return false;
        }
        let Some((_, snippet)) = self.find(id) else {
            return false;
        };
        let command = paste_text(&snippet.command);
        let mut asked = variables::variables(&command);
        if asked.is_empty() {
            return false;
        }
        if let Some(fill) = self.fill.as_mut().filter(|fill| fill.id == id) {
            fill.run = run;
            fill.reveal.set(true);
            let first = fill.fields[0].1.clone();
            first.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return true;
        }
        // What has to be typed comes first.
        asked.sort_by_key(|variable| variable.default.as_ref().is_some_and(|d| !d.is_empty()));
        let remembered = self.remembered.get(id);
        let mut fields = Vec::new();
        let mut subscriptions = Vec::new();
        for variable in asked {
            let value = remembered
                .and_then(|values| values.get(&variable.name))
                .cloned()
                .or(variable.default)
                .unwrap_or_default();
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        if let Some(run) = this.fill.as_ref().map(|fill| fill.run) {
                            this.submit_fill(run, window, cx);
                        }
                    }
                    InputEvent::Change => {
                        if let Some(fill) = &mut this.fill {
                            fill.refused = false;
                            cx.notify();
                        }
                    }
                    _ => {}
                },
            ));
            fields.push((variable.name, input));
        }
        fields[0].1.update(cx, |input, cx| {
            input.focus(window, cx);
            // What is already there gives way to what is typed.
            input.select_all(window, cx);
        });
        self.fill = Some(Fill {
            id: id.to_string(),
            command,
            run,
            fields,
            refused: false,
            reveal: Rc::new(Cell::new(true)),
            _subscriptions: subscriptions,
        });
        cx.notify();
        true
    }

    fn close_fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The field with the focus goes away, and keys would die with it.
        if self.fill.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn typed(fill: &Fill, cx: &App) -> BTreeMap<String, String> {
        fill.fields
            .iter()
            .map(|(name, input)| (name.clone(), input.read(cx).value().to_string()))
            .collect()
    }

    /// The command as it would go to the terminal, once every value will do.
    fn finished(fill: &Fill, cx: &App) -> Option<String> {
        let command = variables::fill(&fill.command, &Self::typed(fill, cx)).ok()?;
        Some(paste_text(&command))
    }

    fn submit_fill(&mut self, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        let SnippetView::Session(host) = &self.view else {
            return;
        };
        let host = host.clone();
        let Some(fill) = &self.fill else {
            return;
        };
        let Some(command) = Self::finished(fill, cx) else {
            return;
        };
        let typed = Self::typed(fill, cx);
        self.remembered.insert(fill.id.clone(), typed);
        if run {
            self.execute(command, window, cx);
        } else {
            self.close_fill(window, cx);
            cx.emit(SnippetEvent::Paste {
                host_id: host,
                multiline: command.contains('\n'),
                text: command,
            });
        }
    }

    fn paste(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_fill(id, false, window, cx) {
            return;
        }
        let SnippetView::Session(host) = &self.view else {
            return;
        };
        let Some((_, snippet)) = self.find(id) else {
            return;
        };
        let text = paste_text(&snippet.command);
        cx.emit(SnippetEvent::Paste {
            host_id: host.clone(),
            multiline: text.contains('\n'),
            text,
        });
    }

    /// Runs at once, except on a production server: there the exact text is
    /// shown first.
    fn run(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_fill(id, true, window, cx) {
            return;
        }
        let Some((_, snippet)) = self.find(id) else {
            return;
        };
        let command = paste_text(&snippet.command);
        self.execute(command, window, cx);
    }

    /// Sends a finished command off. The fields close with it, and stay as
    /// they are while the question is open or refused.
    fn execute(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let SnippetView::Session(host_id) = &self.view else {
            return;
        };
        let Some(host) = self.host(host_id) else {
            return;
        };
        let event = SnippetEvent::Run {
            host_id: host.id.clone(),
            command: command.clone(),
        };
        if !host.production {
            self.close_fill(window, cx);
            cx.emit(event);
            return;
        }
        let command: SharedString = command.into();
        let title = t!("Выполнить на «{}»?", host.name);
        let this = cx.entity().downgrade();
        let body = dialogs::command_body(
            "snippet-confirm-command",
            t!("Это боевой сервер. Будет выполнено:").into(),
            command,
            true,
        );
        dialogs::confirm(
            title,
            body,
            ("snippet-run", t!("Выполнить")),
            std::rc::Rc::new(move |window, cx| {
                let event = event.clone();
                let _ = this.update(cx, |this, cx| {
                    this.close_fill(window, cx);
                    cx.emit(event);
                });
            }),
            window,
            cx,
        );
    }

    fn confirm_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, snippet)) = self.find(id) else {
            return;
        };
        let title = t!("Удалить «{}»?", snippet.name);
        let command: SharedString = snippet.command.clone().into();
        let id = id.to_string();
        let this = cx.entity().downgrade();
        dialogs::confirm(
            title,
            std::rc::Rc::new(move |_, cx| {
                div()
                    .max_h(px(160.))
                    .overflow_hidden()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(13.))
                    .text_color(cx.theme().muted_foreground)
                    .child(command.clone())
                    .into_any_element()
            }),
            ("snippet-delete", t!("Удалить")),
            std::rc::Rc::new(move |_, cx| {
                let id = id.clone();
                let _ = this.update(cx, |_, cx| {
                    cx.emit(SnippetEvent::Change(SnippetChange::Delete { id }))
                });
            }),
            window,
            cx,
        );
    }

    fn move_to(&mut self, id: String, to: Owner, before: Option<String>, cx: &mut Context<Self>) {
        if before.as_deref() != Some(id.as_str()) {
            cx.emit(SnippetEvent::Change(SnippetChange::Move { id, to, before }));
        }
    }

    fn row_menu(
        this: WeakEntity<Self>,
        id: String,
        owner: Owner,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(view) = this.upgrade() else {
            return menu;
        };
        let view = view.read(cx);
        let session = matches!(view.view, SnippetView::Session(_));
        let here = view.view_host().map(|h| (h.id.clone(), h.name.clone()));
        let hosts: Vec<(HostId, SharedString)> = view
            .hosts
            .iter()
            .map(|h| (h.id.clone(), h.name.clone()))
            .collect();
        let item = |label: SharedString, run: MenuRun| {
            let (this, id) = (this.clone(), id.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| run(this, &id, window, cx));
            })
        };
        let move_item = |label: SharedString, to: Owner| {
            item(
                label,
                Box::new(move |this, id, _, cx| this.move_to(id.to_string(), to.clone(), None, cx)),
            )
        };
        let mut menu = menu;
        if session {
            menu = menu
                .item(item(
                    t!("Вставить в терминал").into(),
                    Box::new(|this, id, window, cx| this.paste(id, window, cx)),
                ))
                .item(item(
                    t!("Выполнить сразу").into(),
                    Box::new(|this, id, window, cx| this.run(id, window, cx)),
                ))
                .separator();
        }
        let place = owner.clone();
        menu = menu.item(item(
            t!("Изменить").into(),
            Box::new(move |this, id, window, cx| {
                this.open_form(place.clone(), Some(id.to_string()), window, cx)
            }),
        ));
        menu = match (&owner, here) {
            (Owner::Host(_), _) => {
                menu.item(move_item(t!("Перенести в общие").into(), Owner::Shared))
            }
            (Owner::Shared, Some((host, name))) => menu.item(move_item(
                t!("Перенести в «{name}»", name = name).into(),
                Owner::Host(host),
            )),
            (Owner::Shared, None) if !hosts.is_empty() => {
                let (this, id) = (this.clone(), id.clone());
                menu.submenu(
                    t!("Перенести к хосту"),
                    window,
                    cx,
                    move |mut menu, _, _| {
                        for (host, name) in &hosts {
                            let (this, id, to) =
                                (this.clone(), id.clone(), Owner::Host(host.clone()));
                            menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                move |_, _, cx| {
                                    let (id, to) = (id.clone(), to.clone());
                                    let _ =
                                        this.update(cx, |this, cx| this.move_to(id, to, None, cx));
                                },
                            ));
                        }
                        menu
                    },
                )
            }
            (Owner::Shared, None) => menu,
        };
        menu.separator().item(item(
            t!("Удалить…").into(),
            Box::new(|this, id, window, cx| this.confirm_delete(id, window, cx)),
        ))
    }

    fn row(&self, snippet: &Snippet, owner: &Owner, cx: &mut Context<Self>) -> AnyElement {
        if let Some(form) = &self.form
            && form.editing.as_deref() == Some(snippet.id.as_str())
        {
            return self.form_view(form, cx);
        }
        if let Some(fill) = &self.fill
            && fill.id == snippet.id
        {
            return self.fill_view(fill, snippet, cx);
        }
        let session = matches!(self.view, SnippetView::Session(_));
        let id = snippet.id.clone();
        let name: SharedString = snippet.name.clone().into();
        let first = command_line(&snippet.command, cx);
        let full: SharedString = snippet.command.clone().into();
        let dragged = Dragged {
            id: id.clone(),
            name: name.clone(),
        };
        let small = |button_id: String, icon: IconName, tip: &'static str| {
            Button::new(SharedString::from(button_id))
                .ghost()
                .small()
                .flex_none()
                .icon(Icon::new(icon))
                .tooltip(tip)
        };
        let (play, edit, delete, body_id) = (id.clone(), id.clone(), id.clone(), id.clone());
        let (drop_owner, drop_before) = (owner.clone(), id.clone());
        let place = owner.clone();
        let menu_owner = owner.clone();
        let menu_id = id.clone();
        let this = cx.entity().downgrade();
        h_flex()
            .id(SharedString::from(format!("snippet:{id}")))
            .test_support()
            .aria_label(name.clone())
            .w_full()
            .gap_1()
            .pr_1()
            .rounded(cx.theme().radius)
            .border_t_2()
            .border_color(transparent_black())
            .hover(|style| style.bg(cx.theme().accent))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<Dragged>(|style, _, _, cx| style.border_color(cx.theme().drag_border))
            .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                let before = Some(drop_before.clone());
                this.move_to(dragged.id.clone(), drop_owner.clone(), before, cx);
            }))
            .child(
                v_flex()
                    .id(SharedString::from(format!("snippet-body:{body_id}")))
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py(px(6.))
                    .whitespace_nowrap()
                    .child(div().w_full().truncate().child(name))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.5))
                            .text_color(cx.theme().muted_foreground)
                            .child(first),
                    )
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .when(session, |this| {
                        this.cursor_pointer().on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.paste(&body_id, window, cx)
                            }),
                        )
                    }),
            )
            .when(session, |row| {
                row.child(
                    small(
                        format!("snippet-run:{play}"),
                        IconName::Play,
                        t!("Выполнить сразу"),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.run(&play, window, cx))),
                )
            })
            .when(!session, |row| {
                row.child(
                    small(
                        format!("snippet-edit:{edit}"),
                        IconName::Pencil,
                        t!("Изменить"),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_form(place.clone(), Some(edit.clone()), window, cx)
                    })),
                )
                .child(
                    small(format!("snippet-x:{delete}"), IconName::X, t!("Удалить")).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.confirm_delete(&delete, window, cx)
                        }),
                    ),
                )
            })
            .context_menu(move |menu, window, cx| {
                Self::row_menu(
                    this.clone(),
                    menu_id.clone(),
                    menu_owner.clone(),
                    menu,
                    window,
                    cx,
                )
            })
            .into_any_element()
    }

    fn fill_view(&self, fill: &Fill, snippet: &Snippet, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let caption =
            move |text: SharedString| div().text_size(px(12.)).text_color(muted).child(text);
        let mono = cx.theme().mono_font_family.clone();
        let finished = Self::finished(fill, cx);
        let typed = Self::typed(fill, cx);
        let (text, names) = match &finished {
            Some(command) => (command.clone(), Vec::new()),
            None => marked(&fill.command, |name| {
                typed.get(name).filter(|value| !value.is_empty()).cloned()
            }),
        };
        let background = cx.theme().background;
        let fields = fill.fields.iter().map(|(name, input)| {
            let this = cx.entity().downgrade();
            v_flex().gap_1().child(caption(name.clone().into())).child(
                Input::new(input)
                    .bg(background)
                    .on_paste(move |clipboard, _, cx| {
                        // The field would quietly make spaces of line breaks.
                        let refused = clipboard
                            .text()
                            .is_some_and(|text| text.chars().any(is_forbidden));
                        if refused {
                            let _ = this.update(cx, |this, cx| {
                                if let Some(fill) = &mut this.fill {
                                    fill.refused = true;
                                    cx.notify();
                                }
                            });
                        }
                        refused
                    }),
            )
        });
        let fields: Vec<_> = fields.collect();
        // Opened from the quick picker the row may be out of sight.
        let (reveal, scroll) = (fill.reveal.clone(), self.scroll.clone());
        let reveal = canvas(
            move |bounds, window, cx| {
                if !reveal.replace(false) {
                    return;
                }
                let view = scroll.bounds();
                let below = bounds.bottom() - view.bottom();
                let above = view.top() - bounds.top();
                let by = if above > px(0.) {
                    above
                } else if below > px(0.) {
                    -below.min(-above)
                } else {
                    return;
                };
                let scroll = scroll.clone();
                window.defer(cx, move |window, _| {
                    let offset = scroll.offset();
                    scroll.set_offset(point(offset.x, offset.y + by));
                    window.refresh();
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let button = |id: &'static str, label: &'static str, run: bool| {
            Button::new(id)
                .small()
                .label(label)
                .disabled(finished.is_none())
                .on_click(cx.listener(move |this, _, window, cx| this.submit_fill(run, window, cx)))
        };
        let insert = button("snippet-fill-paste", t!("Вставить"), false).outline();
        let run = button("snippet-fill-run", t!("Выполнить"), true).primary();
        v_flex()
            .id("snippet-fill")
            .test_support()
            .relative()
            .key_context(FORM_CONTEXT)
            .on_action(cx.listener(|this, _: &CloseForm, window, cx| {
                this.close_fill(window, cx);
                cx.emit(SnippetEvent::Dismissed);
            }))
            .w_full()
            .min_w_0()
            .gap_2()
            .my_1()
            .p_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().accent.opacity(0.5))
            .child(reveal)
            .child(
                v_flex()
                    .child(
                        div()
                            .w_full()
                            .child(SharedString::from(snippet.name.clone())),
                    )
                    .child(
                        div()
                            .w_full()
                            .font_family(mono.clone())
                            .text_size(px(12.5))
                            .text_color(muted)
                            .child({
                                let (text, names) = marked(&fill.command, |_| None);
                                highlighted(text, names, cx)
                            }),
                    ),
            )
            .children(fields)
            .child(
                v_flex()
                    .gap_1()
                    .child(caption(t!("Получится").into()))
                    .child(
                        div()
                            .id("snippet-result")
                            .test_support()
                            .aria_label(SharedString::from(text.clone()))
                            .w_full()
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .px_2()
                            .py_1p5()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().background)
                            .font_family(mono)
                            .text_size(px(12.5))
                            .child(highlighted(text, names, cx)),
                    ),
            )
            .children(
                (fill.refused || typed.values().any(|v| v.chars().any(is_forbidden))).then(|| {
                    div()
                        .id("snippet-fill-refused")
                        .test_support()
                        .text_size(px(12.))
                        .text_color(cx.theme().danger)
                        .child(t!("Переносы строк и управляющие символы в значении нельзя"))
                }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(insert)
                    .child(run),
            )
            .into_any_element()
    }

    fn form_view(&self, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let asked: Vec<String> = variables::variables(&paste_text(&form.command.read(cx).value()))
            .into_iter()
            .map(|variable| variable.name)
            .collect();
        let caption = |text: &'static str, cx: &App| {
            div()
                .text_size(px(13.))
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        v_flex()
            .id("snippet-form")
            .test_support()
            .key_context(FORM_CONTEXT)
            .on_action(cx.listener(|this, _: &CloseForm, window, cx| this.close_form(window, cx)))
            .w_full()
            .min_w_0()
            .gap_2()
            .my_1()
            .p_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .child(caption(t!("Название"), cx))
            .child(Input::new(&form.name))
            .child(caption(t!("Команда"), cx))
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(Textarea::new(&form.command)),
            )
            .children((!asked.is_empty()).then(|| {
                let names = asked.join(", ");
                let text: SharedString = t!("Перед запуском Boxfish спросит: {}", names).into();
                div()
                    .id("snippet-form-asks")
                    .test_support()
                    .aria_label(text.clone())
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(text)
            }))
            .children(form.missing.then(|| {
                div()
                    .id("snippet-form-missing")
                    .test_support()
                    .text_size(px(12.))
                    .text_color(cx.theme().danger)
                    .child(t!("Напиши команду"))
            }))
            // Without a known host there is nowhere to move a shared one.
            .children(form.host.is_some().then(|| {
                Checkbox::new("snippet-shared")
                    .label(t!("Показывать у всех хостов"))
                    .checked(form.shared)
                    .on_change(cx.listener(|this, value: &bool, _, cx| {
                        if let Some(form) = &mut this.form {
                            form.shared = *value;
                            cx.notify();
                        }
                    }))
            }))
            .child(
                h_flex()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("snippet-cancel")
                            .small()
                            .label(t!("Отмена"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_form(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("snippet-ok")
                            .small()
                            .primary()
                            .label(if form.editing.is_some() {
                                t!("Сохранить")
                            } else {
                                t!("Добавить")
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// A group: its caption, the form when adding, and its rows.
    fn group(
        &self,
        owner: Owner,
        title: SharedString,
        rows: &[&Snippet],
        total: usize,
        empty: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = match &owner {
            Owner::Shared => "shared".to_string(),
            Owner::Host(id) => id.clone(),
        };
        let page = self.view == SnippetView::Page;
        let adding = self
            .form
            .as_ref()
            .filter(|form| form.editing.is_none() && form.place == owner);
        // Beside a session the shared group has no button of its own.
        let can_add = page || owner != Owner::Shared;
        let (drop_owner, add_owner) = (owner.clone(), owner.clone());
        let header = h_flex()
            .id(SharedString::from(format!("snippet-group:{key}")))
            .test_support()
            .w_full()
            .h(px(34.))
            .px_2()
            .gap_2()
            .whitespace_nowrap()
            .text_size(px(13.))
            .text_color(cx.theme().muted_foreground)
            .border_b_2()
            .border_color(transparent_black())
            .drag_over::<Dragged>(|style, _, _, cx| style.border_color(cx.theme().drag_border))
            .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                this.move_to(dragged.id.clone(), drop_owner.clone(), None, cx);
            }))
            .child(div().min_w_0().truncate().child(title))
            .when(page, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .child(total.to_string()),
                )
            })
            .child(div().flex_1())
            .when(can_add, |this| {
                this.child(
                    Button::new(SharedString::from(format!("snippet-add:{key}")))
                        .link()
                        .small()
                        .flex_none()
                        .label(t!("Добавить"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_form(add_owner.clone(), None, window, cx)
                        })),
                )
            });
        let empty = empty.filter(|_| rows.is_empty() && adding.is_none());
        v_flex()
            .w_full()
            .child(header)
            .children(adding.map(|form| self.form_view(form, cx)))
            .children(rows.iter().map(|snippet| self.row(snippet, &owner, cx)))
            .children(empty.map(|text| {
                div()
                    .id(SharedString::from(format!("snippet-empty:{key}")))
                    .test_support()
                    .px_2()
                    .pb_2()
                    .text_size(px(13.))
                    .text_color(cx.theme().muted_foreground)
                    .child(text)
            }))
    }

    /// The groups beside a session or on a host's tab.
    fn host_list(&self, cx: &mut Context<Self>) -> Div {
        let Some(host) = self.view_host() else {
            return div();
        };
        let owner = Owner::Host(host.id.clone());
        let title = t!("Только {}", host.name);
        let own: Vec<&Snippet> = host.snippets.iter().collect();
        let shared: Vec<&Snippet> = self.shared.iter().collect();
        // Also shown while empty when a row is being added or moved to it.
        let show_shared = !shared.is_empty();
        v_flex()
            .w_full()
            .child(self.group(
                owner,
                title.into(),
                &own,
                own.len(),
                Some(t!("У этого хоста пока нет сниппетов")),
                cx,
            ))
            .children(show_shared.then(|| {
                self.group(
                    Owner::Shared,
                    t!("Для всех хостов").into(),
                    &shared,
                    shared.len(),
                    None,
                    cx,
                )
                .mt_2()
            }))
    }

    fn page_list(&self, cx: &mut Context<Self>) -> Div {
        let query = self
            .search
            .as_ref()
            .map(|s| s.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let matches = |s: &&Snippet| {
            query.is_empty()
                || s.name.to_lowercase().contains(&query)
                || s.command.to_lowercase().contains(&query)
        };
        let form_in = |owner: &Owner| self.form.as_ref().is_some_and(|f| f.place == *owner);
        let mut list = v_flex().w_full().gap_2();
        let mut found = 0;
        for host in &self.hosts {
            let owner = Owner::Host(host.id.clone());
            let rows: Vec<&Snippet> = host.snippets.iter().filter(matches).collect();
            if rows.is_empty() && !form_in(&owner) {
                continue;
            }
            found += rows.len();
            list = list.child(self.group(owner, host.name.clone(), &rows, rows.len(), None, cx));
        }
        let shared: Vec<&Snippet> = self.shared.iter().filter(matches).collect();
        found += shared.len();
        if query.is_empty() || !shared.is_empty() {
            list = list.child(self.group(
                Owner::Shared,
                t!("Для всех хостов").into(),
                &shared,
                shared.len(),
                None,
                cx,
            ));
        }
        let nothing = match (found, query.is_empty()) {
            (0, true) => Some(t!(
                "Сниппетов пока нет. Добавь команду для всех хостов здесь или для одного хоста на его вкладке «Сниппеты»."
            )),
            (0, false) => Some(t!("Ничего не нашлось")),
            _ => None,
        };
        list.children(nothing.filter(|_| self.form.is_none()).map(|text| {
            div()
                .id("snippets-nothing")
                .test_support()
                .w_full()
                .pt(px(48.))
                .px_6()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        }))
    }
}

impl Render for Snippets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.view == SnippetView::Page;
        let list = match page {
            true => self.page_list(cx),
            false => self.host_list(cx),
        };
        let toolbar =
            self.search.clone().map(|search| {
                h_flex()
                    .flex_none()
                    .w_full()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().min_w_0().child(Input::new(&search).prefix(
                        Icon::new(IconName::Search).text_color(cx.theme().muted_foreground),
                    )))
                    .child(
                        Button::new("snippets-new")
                            .flex_none()
                            .icon(Icon::new(IconName::Plus))
                            .label(t!("Добавить"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_form(Owner::Shared, None, window, cx)
                            })),
                    )
            });
        v_flex()
            .id("snippets")
            .track_focus(&self.focus)
            .size_full()
            .text_size(px(14.))
            .text_color(cx.theme().foreground)
            .children(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        div()
                            .id("snippets-scroll")
                            .size_full()
                            .track_scroll(&self.scroll)
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .w_full()
                                    .px_2()
                                    .pb_3()
                                    .when(page, |this| this.pt_1())
                                    .child(list),
                            ),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
