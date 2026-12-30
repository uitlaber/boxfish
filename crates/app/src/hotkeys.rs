//! The shortcuts: every command with its usual keys, the ones the person chose
//! instead, and the page where they are changed.

use crate::{
    app::{
        Boxfish, CloseTab, FindHost, FindInTerminal, GoToTab, NextTab, PaneDown, PaneLeft,
        PaneRight, PaneUp, PreviousTab, QuickOpen, ShowHosts, SplitDown, SplitRight,
    },
    settings::heading,
};
use boxfish_core::store::Shortcut;
use boxfish_terminal::{CopySelection, KEY_CONTEXT, PasteClipboard, SelectAll, latin_key};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState, Search},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{collections::BTreeMap, rc::Rc, time::Duration};

/// Marks the bindings made here among those of the components.
const OURS: KeyBindingMetaIndex = KeyBindingMetaIndex(0xb0f);

type Shortcuts = BTreeMap<String, Vec<Shortcut>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Anywhere in the window.
    Window,
    /// Only does something on a tab, so in a terminal it may share its keys
    /// with a command that leaves them there.
    Tab,
    /// Only in a terminal.
    Terminal,
}

pub struct Command {
    pub id: &'static str,
    label: &'static str,
    group: &'static str,
    place: Place,
    /// The usual keys; `true` leaves them to the server in a terminal.
    keys: &'static [(&'static str, bool)],
    /// The action for the key at this place in the list.
    action: fn(usize) -> Box<dyn Action>,
}

macro_rules! command {
    ($group:expr, $place:ident, $id:literal, $label:expr, $keys:expr, $action:expr) => {
        Command {
            id: $id,
            label: $label,
            group: $group,
            place: Place::$place,
            keys: $keys,
            action: |_| Box::new($action),
        }
    };
}

const GO_TO_TAB: &str = "go_to_tab";

const MAC: bool = cfg!(target_os = "macos");

/// The usual keys on macOS and on the other systems. On macOS the commands are
/// on Cmd and every Ctrl in a terminal belongs to the server. The modifiers go
/// in the order GPUI writes them: ctrl, alt, cmd, shift.
macro_rules! keys {
    (mac: $mac:expr, other: $other:expr) => {
        if MAC { $mac } else { $other }
    };
}

pub const COMMANDS: &[Command] = &[
    command!(
        mark!("Хосты"),
        Window,
        "quick_open",
        mark!("Быстрый поиск"),
        keys!(mac: &[("cmd-k", false)], other: &[("ctrl-shift-k", false), ("ctrl-k", true)]),
        QuickOpen
    ),
    command!(
        mark!("Хосты"),
        Window,
        "find_host",
        mark!("Найти хост"),
        keys!(mac: &[("cmd-f", true)], other: &[("ctrl-f", true)]),
        FindHost
    ),
    command!(
        mark!("Хосты"),
        Window,
        "show_hosts",
        mark!("Открыть список хостов"),
        keys!(mac: &[("cmd-shift-h", false)], other: &[("ctrl-shift-h", false)]),
        ShowHosts
    ),
    command!(
        mark!("Вкладки"),
        Window,
        "next_tab",
        mark!("Следующая вкладка"),
        &[("ctrl-tab", false)],
        NextTab
    ),
    command!(
        mark!("Вкладки"),
        Window,
        "previous_tab",
        mark!("Предыдущая вкладка"),
        &[("ctrl-shift-tab", false)],
        PreviousTab
    ),
    Command {
        id: GO_TO_TAB,
        label: mark!("Вкладка по номеру"),
        group: mark!("Вкладки"),
        place: Place::Window,
        keys: keys!(
            mac: &[
                ("cmd-1", false),
                ("cmd-2", false),
                ("cmd-3", false),
                ("cmd-4", false),
                ("cmd-5", false),
                ("cmd-6", false),
                ("cmd-7", false),
                ("cmd-8", false),
                ("cmd-9", false),
            ],
            other: &[
                ("ctrl-1", false),
                ("ctrl-2", false),
                ("ctrl-3", false),
                ("ctrl-4", false),
                ("ctrl-5", false),
                ("ctrl-6", false),
                ("ctrl-7", false),
                ("ctrl-8", false),
                ("ctrl-9", false),
            ]
        ),
        action: |at| Box::new(GoToTab(at)),
    },
    command!(
        mark!("Вкладки"),
        Window,
        "close",
        mark!("Закрыть терминал или вкладку"),
        keys!(mac: &[("cmd-w", false)], other: &[("ctrl-shift-w", false), ("ctrl-w", true)]),
        CloseTab
    ),
    command!(
        mark!("Терминал"),
        Terminal,
        "copy",
        mark!("Копировать"),
        keys!(mac: &[("cmd-c", false)], other: &[("ctrl-shift-c", false)]),
        CopySelection
    ),
    command!(
        mark!("Терминал"),
        Terminal,
        "paste",
        mark!("Вставить"),
        keys!(mac: &[("cmd-v", false)], other: &[("ctrl-shift-v", false)]),
        PasteClipboard
    ),
    command!(
        mark!("Терминал"),
        Terminal,
        "select_all",
        mark!("Выделить всё"),
        keys!(mac: &[("cmd-a", false)], other: &[("ctrl-shift-a", false)]),
        SelectAll
    ),
    command!(
        mark!("Терминал"),
        Tab,
        "find",
        mark!("Найти в выводе"),
        keys!(mac: &[("cmd-f", false)], other: &[("ctrl-shift-f", false)]),
        FindInTerminal
    ),
    command!(
        mark!("Несколько терминалов"),
        Tab,
        "split_right",
        mark!("Ещё терминал справа"),
        keys!(mac: &[("cmd-d", false)], other: &[("ctrl-shift-d", false)]),
        SplitRight
    ),
    command!(
        mark!("Несколько терминалов"),
        Tab,
        "split_down",
        mark!("Ещё терминал снизу"),
        keys!(mac: &[("cmd-shift-d", false)], other: &[("ctrl-shift-e", false)]),
        SplitDown
    ),
    command!(
        mark!("Несколько терминалов"),
        Tab,
        "pane_left",
        mark!("Терминал слева"),
        keys!(mac: &[("alt-cmd-left", false)], other: &[("ctrl-alt-left", false)]),
        PaneLeft
    ),
    command!(
        mark!("Несколько терминалов"),
        Tab,
        "pane_right",
        mark!("Терминал справа"),
        keys!(mac: &[("alt-cmd-right", false)], other: &[("ctrl-alt-right", false)]),
        PaneRight
    ),
    command!(
        mark!("Несколько терминалов"),
        Tab,
        "pane_up",
        mark!("Терминал сверху"),
        keys!(mac: &[("alt-cmd-up", false)], other: &[("ctrl-alt-up", false)]),
        PaneUp
    ),
    command!(
        mark!("Несколько терминалов"),
        Tab,
        "pane_down",
        mark!("Терминал снизу"),
        keys!(mac: &[("alt-cmd-down", false)], other: &[("ctrl-alt-down", false)]),
        PaneDown
    ),
];

/// Keys that stay as they are, for reference.
const FIXED: &[(&str, &str)] = keys!(
    mac: &[
        (mark!("Листать вывод"), "Shift+PageUp, Shift+PageDown"),
        (mark!("Открыть ссылку в терминале"), mark!("Cmd+щелчок")),
        (mark!("Подключиться к выбранному хосту"), "Enter"),
        (mark!("Удалить хост или файл"), "Cmd+Backspace, Delete"),
        (mark!("Переименовать файл"), "F2"),
        (mark!("Обновить список файлов"), "F5"),
        (mark!("На папку выше"), "Option+↑"),
        (mark!("Сохранить файл в редакторе"), "Cmd+S"),
        (mark!("Свернуть окно"), "Cmd+M"),
        (mark!("Скрыть Boxfish"), "Cmd+H"),
        (mark!("Завершить Boxfish"), "Cmd+Q"),
    ],
    other: &[
        (mark!("Копировать в терминале"), "Ctrl+Insert"),
        (mark!("Вставить в терминале"), "Shift+Insert"),
        (mark!("Листать вывод"), "Shift+PageUp, Shift+PageDown"),
        (mark!("Подключиться к выбранному хосту"), "Enter"),
        (mark!("Удалить хост или файл"), "Delete"),
        (mark!("Переименовать файл"), "F2"),
        (mark!("Обновить список файлов"), "F5"),
        (mark!("На папку выше"), "Alt+↑"),
        (mark!("Сохранить файл в редакторе"), "Ctrl+S"),
    ]
);

impl Command {
    fn usual(&self) -> Vec<Shortcut> {
        self.keys
            .iter()
            .map(|(keys, outside_terminal)| Shortcut {
                keys: keys.to_string(),
                outside_terminal: *outside_terminal,
            })
            .collect()
    }
}

#[cfg(test)]
pub fn usual_keys() -> impl Iterator<Item = (&'static str, &'static str)> {
    COMMANDS
        .iter()
        .flat_map(|command| command.keys.iter().map(|(keys, _)| (command.id, *keys)))
}

fn command(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.id == id)
}

/// The commands worth finding by name. Those that move between things on the
/// screen or act on a selection make no sense from a list.
pub fn for_palette(on_tab: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
    COMMANDS
        .iter()
        .filter(move |command| match command.place {
            Place::Window => !["quick_open", GO_TO_TAB, "show_hosts"].contains(&command.id),
            Place::Tab => on_tab && !command.id.starts_with("pane_"),
            Place::Terminal => false,
        })
        .filter(move |command| on_tab || command.id != "close")
        .map(|command| (command.id, boxfish_lang::get(command.label)))
}

pub fn action(id: &str) -> Option<Box<dyn Action>> {
    command(id).map(|command| (command.action)(0))
}

/// What the person changed, for the bindings and the hints all over the window.
#[derive(Default)]
struct Changed(Shortcuts);

impl Global for Changed {}

fn parse(keys: &str, cx: &App) -> Option<Keystroke> {
    if keys.contains(char::is_whitespace) {
        return None;
    }
    Keystroke::parse_with_os(keys, cx.platform_info().os).ok()
}

/// The keys of a command as they work now.
fn current(command: &Command, cx: &App) -> Vec<Shortcut> {
    let changed = cx.try_global::<Changed>();
    match changed.and_then(|changed| changed.0.get(command.id)) {
        Some(keys) => keys
            .iter()
            .filter(|shortcut| parse(&shortcut.keys, cx).is_some())
            .cloned()
            .collect(),
        None => command.usual(),
    }
}

/// Binds the keys as `changed` has them. Bindings of the components stay.
pub fn apply(changed: &Shortcuts, cx: &mut App) {
    cx.set_global(Changed(changed.clone()));
    bind(cx);
}

/// Binds the usual keys and follows the keyboard layout. Call once, after the
/// bindings of everything else.
pub fn init(cx: &mut App) {
    apply(&Shortcuts::new(), cx);
    // The digits and the signs are other characters on other layouts.
    cx.on_keyboard_layout_change(bind).detach();
}

fn bind(cx: &mut App) {
    let context = |text: &str| KeyBindingContextPredicate::parse(text).ok().map(Rc::new);
    let terminal = context(KEY_CONTEXT);
    let mut everywhere = Vec::new();
    let mut on_tabs = Vec::new();
    let mut in_terminal = Vec::new();
    {
        let make = |keys: &str, action: Box<dyn Action>, context: Option<_>| {
            let binding = KeyBinding::load(keys, action, context, true, None, cx).ok()?;
            Some(binding.with_meta(OURS))
        };
        for command in COMMANDS {
            for (at, shortcut) in current(command, cx).into_iter().enumerate() {
                let keys = shortcut.keys.as_str();
                let action = (command.action)(at);
                match command.place {
                    Place::Window => everywhere.extend(make(keys, action, None)),
                    Place::Tab => {
                        on_tabs.extend(make(keys, action.boxed_clone(), None));
                        in_terminal.extend(make(keys, action, terminal.clone()));
                    }
                    Place::Terminal => in_terminal.extend(make(keys, action, terminal.clone())),
                }
                if shortcut.outside_terminal {
                    everywhere.extend(make(keys, Box::new(NoAction), terminal.clone()));
                }
            }
        }
        // A binding without a context outranks the editor's own from the depth
        // of its input, so there the key is bound again.
        in_terminal.extend(make(
            keys!(mac: "cmd-w", other: "ctrl-w"),
            Box::new(boxfish_files::CloseFile),
            context("BoxfishEditor > Input"),
        ));
        // Here the search of the terminal has the key of the editor's own.
        if MAC {
            in_terminal.extend(make(
                "cmd-f",
                Box::new(Search),
                context("BoxfishEditor > Input"),
            ));
        }
    }
    let keymap = cx.key_bindings();
    let others: Vec<KeyBinding> = keymap
        .borrow()
        .bindings()
        .filter(|binding| binding.meta() != Some(OURS))
        .cloned()
        .collect();
    keymap.borrow_mut().clear();
    // The later one of two equals wins.
    cx.bind_keys(
        others
            .into_iter()
            .chain(on_tabs)
            .chain(everywhere)
            .chain(in_terminal),
    );
}

/// The keys as people write them: `Ctrl+Shift+K`, on macOS `Cmd+Shift+D`.
fn pretty(keys: &str, cx: &App) -> String {
    let Some(keystroke) = parse(keys, cx) else {
        return keys.to_string();
    };
    let m = keystroke.modifiers;
    let key = match keystroke.key.as_str() {
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "space" => t!("Пробел").into(),
        key => crate::app::capitalized(key),
    };
    let mut text = String::new();
    let names = keys!(
        mac: [
            (m.control, "Ctrl+"),
            (m.platform, "Cmd+"),
            (m.alt, "Option+"),
            (m.shift, "Shift+"),
        ],
        other: [
            (m.control, "Ctrl+"),
            (m.alt, "Alt+"),
            (m.shift, "Shift+"),
            (m.platform, "Win+"),
        ]
    );
    for (on, name) in names {
        if on {
            text.push_str(name);
        }
    }
    text + &key
}

/// The keys of a command to show on the screen, if it has any.
pub fn hint(id: &str, in_terminal: bool, cx: &App) -> Option<String> {
    let keys = current(command(id)?, cx);
    let works = |shortcut: &&Shortcut| !(in_terminal && shortcut.outside_terminal);
    let shown = keys
        .iter()
        .find(|shortcut| shortcut.outside_terminal && !in_terminal)
        .or_else(|| keys.iter().find(works))?;
    Some(pretty(&shown.keys, cx))
}

/// A tooltip with the keys of the command after it.
pub fn with_hint(text: &str, id: &str, in_terminal: bool, cx: &App) -> SharedString {
    match hint(id, in_terminal, cx) {
        Some(keys) => format!("{text}, {keys}").into(),
        None => text.to_string().into(),
    }
}

/// The typed keys named as on a US keyboard, so that they mean the same place
/// on every layout.
fn physical(typed: &Keystroke, cx: &App) -> Keystroke {
    let mapper = cx.keyboard_mapper();
    for key in "`1234567890-=[]\\;',./".chars() {
        for shift in [false, true] {
            let candidate = Keystroke {
                modifiers: Modifiers {
                    shift,
                    ..typed.modifiers
                },
                key: key.to_string(),
                key_char: None,
            };
            let mapped = mapper.map_key_equivalent(candidate.clone(), true);
            let inner = mapped.inner();
            if inner.key == typed.key && inner.modifiers == typed.modifiers {
                return candidate;
            }
        }
    }
    Keystroke {
        modifiers: typed.modifiers,
        key: latin_key(&typed.key),
        key_char: None,
    }
}

/// Why these keys cannot belong to the command.
fn refusal(command: &Command, keystroke: &Keystroke, cx: &App) -> Option<String> {
    let m = keystroke.modifiers;
    let key = keystroke.key.as_str();
    let function = key.len() > 1 && key.starts_with('f') && key[1..].parse::<u8>().is_ok();
    let is =
        |keys: &str| parse(keys, cx).is_some_and(|other| other.key == key && other.modifiers == m);
    if MAC {
        if !(m.platform || m.control || m.alt || function) {
            return Some(t!("Нужно сочетание с Cmd, Ctrl или Option.").into());
        }
        if ["cmd-q", "cmd-h", "alt-cmd-h", "cmd-m"].into_iter().any(is) {
            return Some(t!("Это сочетание занимает система.").into());
        }
    } else {
        if m.platform {
            return Some(t!("Сочетания с клавишей Windows занимает система.").into());
        }
        if !(m.control || m.alt || function) {
            return Some(t!("Нужно сочетание с Ctrl или Alt.").into());
        }
        if m.alt && !m.control && key == "f4" {
            return Some(t!("Alt+F4 закрывает окно.").into());
        }
    }
    if is("ctrl-insert") {
        return Some(t!("Ctrl+Insert всегда копирует в терминале.").into());
    }
    if command.place == Place::Terminal {
        return (is("ctrl-c") && command.id != "copy")
            .then(|| t!("Ctrl+C прерывает программу в терминале.").into());
    }
    // Keys of input fields, lists and files would stop working everywhere.
    let usual = COMMANDS
        .iter()
        // On macOS a terminal copies and pastes by the same keys as they do.
        .filter(|command| !MAC || command.place != Place::Terminal)
        .flat_map(|command| command.keys)
        .any(|(keys, _)| is(keys));
    let keymap = cx.key_bindings();
    let taken = !usual
        && keymap.borrow().bindings().any(|binding| {
            binding.meta() != Some(OURS)
                && matches!(binding.keystrokes(), [only]
                    if only.inner().key == key && only.inner().modifiers == m)
        });
    taken.then(|| t!("Это сочетание нужно полям ввода, спискам или файлам.").into())
}

/// Whether the two would get the same key press.
fn overlap(a: (&Command, &Shortcut), b: (&Command, &Shortcut)) -> bool {
    let apart = |(_, one): (&Command, &Shortcut), (other, _): (&Command, &Shortcut)| {
        one.outside_terminal && other.place != Place::Window
    };
    a.1.keys == b.1.keys && !apart(a, b) && !apart(b, a)
}

/// The other commands that have some of these keys.
fn owners(command: &Command, keys: &[Shortcut], cx: &App) -> Vec<&'static Command> {
    COMMANDS
        .iter()
        .filter(|other| other.id != command.id)
        .filter(|other| {
            let theirs = current(other, cx);
            theirs
                .iter()
                .any(|b| keys.iter().any(|a| overlap((command, a), (other, b))))
        })
        .collect()
}

enum Step {
    /// The next keys pressed become the shortcut.
    Listening,
    /// The keys belong to other commands; the person decides.
    Taken(Vec<Shortcut>, Vec<&'static Command>),
    /// Done, but the keys may still be held down and repeat.
    Settling,
}

/// A shortcut that is being changed.
struct Change {
    command: &'static Command,
    step: Step,
    /// Why the last keys did not do.
    problem: Option<String>,
    _keys: Option<Subscription>,
    _released: Option<Task<()>>,
}

pub struct HotkeysPage {
    search: Entity<InputState>,
    /// Has the keyboard while a shortcut is changed and after that, so that
    /// the new keys work at once.
    focus: FocusHandle,
    change: Option<Change>,
    _search: Subscription,
}

impl HotkeysPage {
    pub fn new(window: &mut Window, cx: &mut Context<Boxfish>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Найти команду")));
        let watch = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Focus) {
                this.stop_key_change();
            }
            cx.notify();
        });
        Self {
            search,
            focus: cx.focus_handle(),
            change: None,
            _search: watch,
        }
    }
}

impl HotkeysPage {
    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Boxfish>) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(t!("Найти команду"), window, cx)
        });
    }
}

impl Boxfish {
    pub fn stop_key_change(&mut self) {
        self.hotkeys.change = None;
    }

    #[cfg(test)]
    pub fn listens_for_keys(&self) -> bool {
        self.hotkeys.change.is_some()
    }

    fn record_keys(
        &mut self,
        command: &'static Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Off the search field: what is typed now is not for it.
        self.hotkeys.focus.focus(window, cx);
        let this = cx.weak_entity();
        let here = window.window_handle();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != here {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.keys_pressed(&event.keystroke, window, cx) {
                    cx.stop_propagation();
                }
            });
        });
        self.hotkeys.change = Some(Change {
            command,
            step: Step::Listening,
            problem: None,
            _keys: Some(keys),
            _released: None,
        });
        cx.notify();
    }

    /// Returns whether the keys were for the change and nobody else.
    fn keys_pressed(
        &mut self,
        typed: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(change) = &mut self.hotkeys.change else {
            return false;
        };
        match &change.step {
            Step::Settling => return false,
            Step::Taken(..) if typed.key != "escape" => return false,
            _ => {}
        }
        let command = change.command;
        if typed.key == "escape" && !typed.modifiers.modified() {
            self.hotkeys.change = None;
            cx.notify();
            return true;
        }
        let keystroke = physical(typed, cx);
        let keys = vec![Shortcut {
            keys: keystroke.unparse(cx.platform_info().os),
            outside_terminal: false,
        }];
        if let Some(problem) = refusal(command, &keystroke, cx) {
            let shown = pretty(&keys[0].keys, cx);
            change.problem = Some(t!(
                "{shown} не подойдёт. {problem}",
                shown = shown,
                problem = problem
            ));
            cx.notify();
            return true;
        }
        self.offer_keys(command, keys, window, cx);
        // The keys are still down: their repeats must not run the command.
        if let Some(change) = &mut self.hotkeys.change
            && matches!(change.step, Step::Taken(..))
        {
            return true;
        }
        let this = cx.weak_entity();
        let here = window.window_handle();
        let done = typed.key.clone();
        self.hotkeys.change = Some(Change {
            command,
            step: Step::Settling,
            problem: None,
            _keys: Some(cx.intercept_keystrokes(move |event, window, cx| {
                if window.window_handle() == here && event.keystroke.key == done {
                    cx.stop_propagation();
                }
            })),
            _released: Some(cx.spawn_in(window, async move |_, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    let held = cx.update(|window, _| window.modifiers().modified());
                    if !held.unwrap_or(false) {
                        break;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    let change = &this.hotkeys.change;
                    if matches!(
                        change,
                        Some(Change {
                            step: Step::Settling,
                            ..
                        })
                    ) {
                        this.hotkeys.change = None;
                        cx.notify();
                    }
                });
            })),
        });
        true
    }

    /// Gives the keys to the command, or asks when others have them.
    fn offer_keys(
        &mut self,
        command: &'static Command,
        keys: Vec<Shortcut>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owners = owners(command, &keys, cx);
        if owners.is_empty() {
            self.hotkeys.change = None;
            return self.set_keys(vec![(command, keys)], window, cx);
        }
        if self.hotkeys.change.is_none() {
            self.record_keys(command, window, cx);
        }
        if let Some(change) = &mut self.hotkeys.change {
            change.command = command;
            change.problem = None;
            change.step = Step::Taken(keys, owners);
        }
        cx.notify();
    }

    fn take_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Change {
            command,
            step: Step::Taken(keys, owners),
            ..
        }) = self.hotkeys.change.take()
        else {
            return;
        };
        let mut new: Vec<_> = owners
            .into_iter()
            .map(|owner| {
                let mut left = current(owner, cx);
                left.retain(|theirs| {
                    !keys
                        .iter()
                        .any(|mine| overlap((command, mine), (owner, theirs)))
                });
                // The numbers of the tabs only make sense together.
                if owner.id == GO_TO_TAB {
                    left.clear();
                }
                (owner, left)
            })
            .collect();
        new.push((command, keys));
        self.set_keys(new, window, cx);
    }

    fn set_keys(
        &mut self,
        new: Vec<(&'static Command, Vec<Shortcut>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button that was clicked may be gone now, and the focus with it.
        self.hotkeys.focus.focus(window, cx);
        let Some(store) = &mut self.store else {
            return;
        };
        let changed = &mut store.settings.shortcuts;
        for (command, keys) in new {
            if keys == command.usual() {
                changed.remove(command.id);
            } else {
                changed.insert(command.id.into(), keys);
            }
        }
        let result = store.save_settings();
        apply(&store.settings.shortcuts, cx);
        self.report(result, cx);
        cx.notify();
    }

    fn reset_all_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hotkeys.change = None;
        self.set_keys(
            COMMANDS.iter().map(|c| (c, c.usual())).collect(),
            window,
            cx,
        );
    }

    pub fn hotkeys_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(store) = &self.store else {
            return div().into_any_element();
        };
        let changed = !store.settings.shortcuts.is_empty();
        let plain = |text: &str| text.to_lowercase().replace(' ', "");
        let query = plain(&self.hotkeys.search.read(cx).value());
        let found =
            |label: &str, keys: &str| plain(label).contains(&query) || plain(keys).contains(&query);
        let dim = cx.theme().muted_foreground;
        let caption = move |text: &'static str| {
            div()
                .mt(px(18.))
                .mb(px(2.))
                .text_size(px(13.))
                .text_color(dim)
                .child(text)
        };
        let mut list = v_flex();
        let mut group = "";
        let mut empty = true;
        for command in COMMANDS {
            let shown = shown_keys(command, cx);
            if !found(boxfish_lang::get(command.label), &shown.join(" ")) {
                continue;
            }
            empty = false;
            if group != command.group {
                group = command.group;
                list = list.child(caption(boxfish_lang::get(group)));
            }
            list = list.child(self.hotkey_row(command, shown, cx));
        }
        let fixed: Vec<_> = FIXED
            .iter()
            .map(|(label, keys)| (boxfish_lang::get(label), boxfish_lang::get(keys)))
            .filter(|(label, keys)| found(label, keys))
            .collect();
        if !fixed.is_empty() {
            empty = false;
            let line = cx.theme().border;
            list = list
                .child(caption(t!("Не меняются")))
                .children(fixed.into_iter().map(|(label, keys)| {
                    h_flex()
                        .min_h(px(40.))
                        .gap_4()
                        .border_b_1()
                        .border_color(line)
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .child(div().flex_none().text_color(dim).child(keys))
                }));
        }
        v_flex()
            .id("keys")
            .track_focus(&self.hotkeys.focus)
            .child(
                h_flex()
                    .gap_2()
                    .mb_3()
                    .child(heading(t!("Клавиши")))
                    .when(changed, |this| {
                        this.child(
                            Button::new("keys-reset-all")
                                .label(t!("Сбросить всё"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reset_all_keys(window, cx)
                                })),
                        )
                    }),
            )
            .child(
                Input::new(&self.hotkeys.search)
                    .id("keys-search")
                    .aria_label(t!("Найти команду"))
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).size(px(16.)).text_color(dim)),
            )
            .child(
                div()
                    .mt_2()
                    .text_size(px(13.))
                    .text_color(dim)
                    .child(t!("Чтобы изменить сочетание, нажми на него.")),
            )
            .child(list)
            .when(empty, |this| {
                this.child(
                    div()
                        .id("keys-empty")
                        .test_support()
                        .mt(px(18.))
                        .text_color(dim)
                        .child(t!("Ничего не нашлось")),
                )
            })
            .into_any_element()
    }

    fn hotkey_row(
        &self,
        command: &'static Command,
        shown: Vec<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (dim, danger, line) = (theme.muted_foreground, theme.danger, theme.border);
        let id = |part: &str| SharedString::from(format!("{part}-{}", command.id));
        let change = self
            .hotkeys
            .change
            .as_ref()
            .filter(|change| std::ptr::eq(change.command, command))
            .filter(|change| !matches!(change.step, Step::Settling));
        let own = self
            .store
            .as_ref()
            .is_some_and(|store| store.settings.shortcuts.contains_key(command.id));
        let numbers = command.id == GO_TO_TAB;
        let none = shown.is_empty();
        let text = if none {
            t!("Нет").to_string()
        } else {
            shown.join("  ")
        };
        let cancel = || {
            Button::new("key-cancel")
                .small()
                .ghost()
                .label(t!("Отмена"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.stop_key_change();
                    this.hotkeys.focus.focus(window, cx);
                    cx.notify();
                }))
        };
        let controls = match change.map(|change| &change.step) {
            Some(Step::Listening) => h_flex()
                .gap_1()
                .child(
                    div()
                        .id("key-listening")
                        .test_support()
                        .text_color(theme.primary)
                        .child(t!("Нажми сочетание…")),
                )
                .child(cancel()),
            Some(Step::Taken(..)) => h_flex()
                .gap_1()
                .child(
                    Button::new("key-take")
                        .small()
                        .label(t!("Занять"))
                        .on_click(cx.listener(|this, _, window, cx| this.take_keys(window, cx))),
                )
                .child(cancel()),
            _ => h_flex()
                .gap_1()
                .when(own, |this| {
                    this.child(
                        Button::new(id("key-reset"))
                            .small()
                            .ghost()
                            .icon(IconName::Undo2)
                            .tooltip(t!("Вернуть обычное"))
                            .accessibility_label(t!("Вернуть обычное"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.stop_key_change();
                                this.offer_keys(command, command.usual(), window, cx)
                            })),
                    )
                })
                .map(|this| {
                    if numbers {
                        return this.child(
                            div()
                                .id(id("key"))
                                .test_support()
                                .aria_label(text.clone())
                                .px(px(10.))
                                .text_color(dim)
                                .child(text.clone()),
                        );
                    }
                    this.child(
                        Button::new(id("key"))
                            .small()
                            .label(text.clone())
                            .accessibility_label(text.clone())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.record_keys(command, window, cx)
                            })),
                    )
                })
                .when(!none, |this| {
                    this.child(
                        Button::new(id("key-off"))
                            .small()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip(t!("Отключить"))
                            .accessibility_label(t!("Отключить"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.stop_key_change();
                                this.set_keys(vec![(command, Vec::new())], window, cx)
                            })),
                    )
                })
                .when(none, |this| this.child(div().size(px(24.)))),
        };
        let note = match change {
            Some(Change {
                step: Step::Taken(keys, owners),
                ..
            }) => {
                let keys: Vec<_> = keys.iter().map(|key| pretty(&key.keys, cx)).collect();
                let owners: Vec<_> = owners
                    .iter()
                    .map(|o| t!("«{}»", boxfish_lang::get(o.label)))
                    .collect();
                Some((
                    t!("{} уже занято: {}", keys.join(", "), owners.join(", ")),
                    danger,
                ))
            }
            Some(change) => change.problem.clone().map(|text| (text, danger)),
            None if own && takes_from_server(command, cx) => Some((
                t!("В терминале это сочетание больше не уходит на сервер").to_string(),
                dim,
            )),
            None => None,
        };
        v_flex()
            .py(px(7.))
            .min_h(px(44.))
            .justify_center()
            .border_b_1()
            .border_color(line)
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(boxfish_lang::get(command.label)),
                    )
                    .child(controls.flex_none()),
            )
            .children(note.map(|(text, color)| {
                div()
                    .id(id("key-note"))
                    .test_support()
                    .aria_label(text.clone())
                    .text_size(px(13.))
                    .text_color(color)
                    .child(text)
            }))
    }
}

fn shown_keys(command: &Command, cx: &App) -> Vec<String> {
    let keys = current(command, cx);
    if command.id == GO_TO_TAB && !keys.is_empty() {
        return vec![keys!(mac: "Cmd+1…9", other: "Ctrl+1…9").into()];
    }
    keys.iter().map(|key| pretty(&key.keys, cx)).collect()
}

/// Whether a program in a terminal would have got these keys.
fn takes_from_server(command: &Command, cx: &App) -> bool {
    let mode = boxfish_terminal::TermMode::empty();
    // Without a selection Ctrl+C still goes there.
    command.id != "copy"
        && current(command, cx)
            .iter()
            .filter(|shortcut| !shortcut.outside_terminal)
            .filter_map(|shortcut| parse(&shortcut.keys, cx))
            .any(|keystroke| boxfish_terminal::encode_key(&keystroke, mode).is_some())
}
