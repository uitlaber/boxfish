//! Settings by sections: themes with an editor, import and export, then the
//! terminal. The shortcuts are in `hotkeys`.

use crate::{app::Boxfish, look, widgets::logo};
use boxfish_core::{
    store::{Cursor, FONT_SIZES, RightClick, SCROLLBACK, Settings, Store},
    text::io_text,
    theme::{Color, MIN_CONTRAST, Slot, Theme},
    versions::{self, Moved},
};
use boxfish_files::{ExternalEditor, installed_editors};
use boxfish_lang::Language;
use boxfish_mcp::REPLIES_SAVED;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant},
        color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        switch::Switch,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

const MAX_THEME_FILE: u64 = 256 * 1024;

const FOLLOW_SYSTEM: &str = if cfg!(target_os = "macos") {
    mark!("Менять вместе с macOS")
} else {
    mark!("Менять вместе с Windows")
};

/// The list of sections on the left.
const SECTIONS_WIDTH: f32 = 150.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Look,
    Terminal,
    Files,
    Keys,
    Agents,
    About,
}

impl Section {
    pub const ALL: [(Self, &'static str, &'static str); 6] = [
        (Self::Look, "section-look", mark!("Внешний вид")),
        (Self::Terminal, "section-terminal", mark!("Терминал")),
        (Self::Files, "section-files", mark!("Файлы")),
        (Self::Keys, "section-keys", mark!("Клавиши")),
        (Self::Agents, "section-agents", mark!("Агенты")),
        (Self::About, "section-about", mark!("О программе")),
    ];
}

/// The title of a section.
pub fn heading(text: &'static str) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// A line of the settings: what it is, a word about it and the control.
fn option(
    label: impl IntoElement,
    about: &'static str,
    control: impl IntoElement,
    cx: &App,
) -> AnyElement {
    h_flex()
        .min_h(px(48.))
        .py(px(10.))
        .justify_between()
        .gap_4()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(label)
                .when(!about.is_empty(), |this| {
                    this.child(
                        div()
                            .text_size(px(13.))
                            .text_color(cx.theme().muted_foreground)
                            .child(about),
                    )
                }),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

pub struct ThemeEditor {
    pub theme: Theme,
    changed: bool,
    name: Entity<InputState>,
    slots: Vec<(Slot, Entity<ColorPickerState>, Entity<InputState>)>,
    _subscriptions: Vec<Subscription>,
}

impl ThemeEditor {
    fn new(theme: Theme, window: &mut Window, cx: &mut Context<Boxfish>) -> Self {
        let mut subscriptions = Vec::new();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(theme.name.clone()));
        subscriptions.push(cx.subscribe_in(
            &name,
            window,
            |this, name, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = name
                        .read(cx)
                        .value()
                        .trim()
                        .chars()
                        .take(40)
                        .collect::<String>();
                    if let Some(editor) = this.editor.as_mut().filter(|_| !value.is_empty()) {
                        editor.theme.name = value;
                        editor.changed = true;
                        this.save_soon(cx);
                    }
                }
            },
        ));
        let slots = Slot::ALL
            .iter()
            .map(|&slot| {
                let color = theme.colors.get(slot);
                let picker =
                    cx.new(|cx| ColorPickerState::new(window, cx).default_value(look::hsla(color)));
                let code =
                    cx.new(|cx| InputState::new(window, cx).default_value(color.to_string()));
                subscriptions.push(cx.subscribe_in(
                    &picker,
                    window,
                    move |this, _, event: &ColorPickerEvent, window, cx| {
                        let ColorPickerEvent::Change(Some(color)) = event else {
                            return;
                        };
                        let color = look::from_hsla(*color);
                        if let Some(code) = this.editor.as_ref().map(|e| e.code(slot)) {
                            code.update(cx, |code, cx| {
                                code.set_value(color.to_string(), window, cx)
                            });
                        }
                        this.set_color(slot, color, cx);
                    },
                ));
                subscriptions.push(cx.subscribe_in(
                    &code,
                    window,
                    move |this, code, event: &InputEvent, window, cx| {
                        if !matches!(event, InputEvent::Change) {
                            return;
                        }
                        let Some(color) = Color::parse(&code.read(cx).value()) else {
                            return cx.notify();
                        };
                        if let Some(picker) = this.editor.as_ref().map(|e| e.picker(slot)) {
                            picker.update(cx, |picker, cx| {
                                picker.set_value(look::hsla(color), window, cx)
                            });
                        }
                        this.set_color(slot, color, cx);
                    },
                ));
                (slot, picker, code)
            })
            .collect();
        Self {
            theme,
            changed: false,
            name,
            slots,
            _subscriptions: subscriptions,
        }
    }

    fn picker(&self, slot: Slot) -> Entity<ColorPickerState> {
        self.slots.iter().find(|s| s.0 == slot).unwrap().1.clone()
    }

    fn code(&self, slot: Slot) -> Entity<InputState> {
        self.slots.iter().find(|s| s.0 == slot).unwrap().2.clone()
    }

    pub fn save(&mut self, store: &mut Store) -> Result<()> {
        if self.changed {
            store.put_theme(self.theme.clone())?;
            self.changed = false;
        }
        Ok(())
    }
}

impl Boxfish {
    fn set_color(&mut self, slot: Slot, color: Color, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.theme.colors.set(slot, color);
        editor.changed = true;
        look::apply(&editor.theme.colors, cx);
        self.save_soon(cx);
    }

    fn choose_theme(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(store) = &mut self.store {
            let result = store.select_theme(theme);
            self.report(result, cx);
        }
        self.show_theme(window, cx);
    }

    /// Adds a theme, shows it and, when asked, opens the editor.
    fn add_theme(&mut self, theme: Theme, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = &mut self.store else {
            return;
        };
        let added = store.put_theme(theme);
        if let Some(theme) = self.report(added, cx) {
            self.choose_theme(&theme, window, cx);
            if edit {
                self.edit_theme(theme, window, cx);
            }
        }
        cx.notify();
    }

    fn new_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut theme = self.active_theme(window);
        theme.id = boxfish_core::model::new_id();
        theme.name = t!("{} (копия)", theme.name);
        self.add_theme(theme, true, window, cx);
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_now(cx);
        self.editor = None;
        self.show_theme(window, cx);
    }

    fn import_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("Импортировать").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.import_theme_file(&path, window, cx)
            })
            .ok();
        })
        .detach();
    }

    pub fn import_theme_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match read_theme(path) {
            Ok(theme) => {
                window.push_notification(
                    Notification::success(t!("Тема «{}» добавлена.", theme.name)),
                    cx,
                );
                self.add_theme(theme, false, window, cx);
            }
            Err(text) => window.push_notification(Notification::error(text), cx),
        }
    }

    fn export_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_now(cx);
        let theme = self.active_theme(window);
        let name: String = theme
            .name
            .chars()
            .map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
            .collect();
        let folder = std::env::home_dir()
            .map(|home| home.join("Documents"))
            .filter(|path| path.is_dir())
            .unwrap_or_default();
        let answer = cx.prompt_for_new_path(&folder, Some(&format!("{name}.json")));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = answer.await else {
                return;
            };
            let result = std::fs::write(&path, theme.export());
            cx.update(|window, cx| {
                window.push_notification(
                    match result {
                        Ok(()) => Notification::success(t!("Тема сохранена: {}", path.display())),
                        Err(error) => Notification::error(t!(
                            "Не удалось сохранить тему: {}",
                            io_text(&error)
                        )),
                    },
                    cx,
                )
            })
            .ok();
        })
        .detach();
    }

    fn edit_theme(&mut self, theme: Theme, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = Some(ThemeEditor::new(theme, window, cx));
        cx.notify();
    }

    fn ask_delete_theme(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) {
        let title = SharedString::from(t!("Удалить тему «{}»?", theme.name));
        let id = theme.id.clone();
        let this = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, id) = (this.clone(), id.clone());
            dialog
                .title(title.clone())
                .description(t!(
                    "Вернуть её можно будет только из экспортированного файла."
                ))
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(t!("Удалить"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| this.delete_theme(&id, window, cx));
                    true
                })
        });
    }

    pub fn delete_theme(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        if let Some(store) = &mut self.store {
            let result = store.delete_theme(id);
            self.report(result, cx);
        }
        self.show_theme(window, cx);
    }

    fn theme_card(&self, theme: Theme, active: bool, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let t = cx.theme();
        let code = |text: &'static str, color| div().text_color(look::hsla(color)).child(text);
        let id = SharedString::from(format!("theme-{}", theme.id));
        let name = theme.name.clone();
        // The frame is drawn over the content: a border around it would let
        // the square corners of the preview show through its rounding.
        let frame = div()
            .absolute()
            .inset_0()
            .rounded(px(8.))
            .map(|this| {
                if active {
                    this.border_2()
                } else {
                    this.border_1()
                }
            })
            .border_color(if active { t.primary } else { t.border });
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(name.clone())
            .aria_selected(active)
            .tab_index(0)
            .min_w_0()
            .p(px(2.))
            .rounded(px(10.))
            .focus_visible(|this| this.bg(t.ring))
            .child(
                v_flex()
                    .relative()
                    .rounded(px(8.))
                    .child(
                        h_flex()
                            .h(px(74.))
                            .items_stretch()
                            .rounded_t(px(8.))
                            .bg(look::hsla(c.terminal))
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(30.))
                                    .rounded_tl(px(8.))
                                    .bg(look::hsla(c.sidebar)),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .pl(px(10.))
                                    .pt(px(12.))
                                    .font_family(t.mono_font_family.clone())
                                    .text_size(px(11.))
                                    .line_height(px(16.5))
                                    .child(
                                        h_flex()
                                            .child(code("user@web", c.green))
                                            .child(code(":", c.text))
                                            .child(code("~", c.blue))
                                            .child(code("$ ls", c.text)),
                                    )
                                    .child(
                                        h_flex()
                                            .child(code("app", c.accent))
                                            .child(code("  logs", c.text)),
                                    )
                                    .child(
                                        h_flex()
                                            .child(code("error", c.red))
                                            .child(code(" 1", c.text)),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .h(px(36.))
                            .px(px(10.))
                            .gap_2()
                            .rounded_b(px(8.))
                            .bg(t.popover)
                            .text_size(px(13.))
                            .child(div().flex_1().min_w_0().truncate().child(name))
                            .when(active, |this| {
                                this.child(Icon::new(IconName::Check).size(px(14.)))
                            }),
                    )
                    .child(frame),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.choose_theme(&theme, window, cx)))
            .test_support()
            .into_any_element()
    }

    /// The width the settings have for their content.
    fn settings_width(window: &Window) -> f32 {
        (f32::from(window.viewport_size().width) - Self::nav_width(window) - SECTIONS_WIDTH - 32.)
            .min(760.)
    }

    pub fn show_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_some() {
            self.close_editor(window, cx);
        }
        self.stop_key_change();
        self.section = section;
        if section == Section::Terminal && self.terminal_fonts.is_none() {
            self.terminal_fonts = Some(terminal_fonts(cx));
        }
        if section == Section::Files {
            // One may have been installed since the start.
            self.editors = installed_editors().into();
            self.look_changed(window, cx);
        }
        cx.notify();
    }

    pub fn settings_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let content = match (&self.editor, self.section) {
            (_, Section::About) => about(window, cx).into_any_element(),
            _ if self.store.is_none() => div()
                .child(t!("Настройки недоступны: данные Boxfish не открылись."))
                .into_any_element(),
            (Some(editor), _) => self.editor_view(editor, window, cx).into_any_element(),
            (None, Section::Look) => self.themes_view(window, cx).into_any_element(),
            (None, Section::Terminal) => self.terminal_view(cx),
            (None, Section::Files) => self.files_view(window, cx),
            (None, Section::Keys) => self.hotkeys_view(cx),
            (None, Section::Agents) => self.agents_view(cx),
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_stretch()
            .child(self.sections(cx))
            .child(
                div()
                    // Every section keeps its own place while it is scrolled.
                    .id(match self.section {
                        Section::Look => "settings",
                        Section::Terminal => "settings-terminal",
                        Section::Files => "settings-files",
                        Section::Keys => "settings-keys",
                        Section::Agents => "settings-agents",
                        Section::About => "settings-about",
                    })
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    // A form stretched over a wide screen is hard to read:
                    // it stands in the middle instead.
                    .child(
                        h_flex().w_full().justify_center().items_start().child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_4()
                                .py(px(18.))
                                .max_w(px(1000.))
                                .child(content),
                        ),
                    )
                    .overflow_y_scrollbar(),
            )
    }

    fn sections(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        v_flex()
            .flex_none()
            .w(px(SECTIONS_WIDTH))
            .py(px(14.))
            .px(px(8.))
            .gap(px(2.))
            .border_r_1()
            .border_color(theme.border)
            .children(Section::ALL.map(|(section, id, label)| {
                let label = boxfish_lang::get(label);
                let on = self.section == section;
                div()
                    .id(id)
                    .test_support()
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_selected(on)
                    .tab_index(0)
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.radius)
                    .truncate()
                    .text_color(if on {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .when(on, |this| this.bg(theme.accent))
                    .hover(|this| this.text_color(theme.foreground))
                    .focus_visible(|this| this.border_1().border_color(theme.ring))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_section(section, window, cx)
                    }))
            }))
    }

    /// Changes the settings, saves them and shows the result at once.
    pub fn change_settings(
        &mut self,
        change: impl FnOnce(&mut Settings),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(store) = &mut self.store {
            change(&mut store.settings);
            let result = store.save_settings();
            self.report(result, cx);
            self.look_changed(window, cx);
            cx.notify();
        }
    }

    /// Speaks another language at once, wherever the window has words.
    pub fn change_language(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        crate::look::speak(code);
        self.change_settings(|settings| settings.language = code.into(), window, cx);
        self.search.update(cx, |input, cx| {
            input.set_placeholder(t!("Найти хост"), window, cx)
        });
        self.form.language_changed(window, cx);
        self.keys.language_changed(window, cx);
        self.hotkeys.language_changed(window, cx);
        self.agents_page
            .update(cx, |page, cx| page.language_changed(window, cx));
        for snippets in [&self.host_snippets, &self.snippets_page]
            .into_iter()
            .flatten()
        {
            snippets.update(cx, |page, cx| page.language_changed(window, cx));
        }
        if let Some(tunnels) = &self.tunnels_page {
            tunnels.update(cx, |page, cx| page.language_changed(window, cx));
        }
        for tab in &self.tabs {
            tab.update(cx, |tab, cx| tab.language_changed(window, cx));
        }
        #[cfg(target_os = "macos")]
        {
            crate::mac::set_menus(cx);
            // Made anew with the next change of the window, which is this one.
            self.dock.hosts = None;
        }
        window.refresh();
    }

    fn language_menu(&self, chosen: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // Languages call themselves by their own names, whatever is chosen.
        let system = t!("Как в системе ({})", Language::of_system().name());
        let languages: Vec<(&'static str, SharedString)> = std::iter::once(("", system.into()))
            .chain(Language::ALL.map(|language| (language.code(), language.name().into())))
            .collect();
        let at = languages.iter().position(|(code, _)| *code == chosen);
        let at = at.unwrap_or(0);
        let label = languages[at].1.clone();
        let this = cx.weak_entity();
        Button::new("language")
            .label(label.clone())
            .accessibility_label(t!("Язык: {}", label))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                languages
                    .iter()
                    .enumerate()
                    .fold(menu, |menu, (i, (code, name))| {
                        let (this, code) = (this.clone(), *code);
                        menu.item(PopupMenuItem::new(name.clone()).checked(i == at).on_click(
                            move |_, window, cx| {
                                let _ = this
                                    .update(cx, |this, cx| this.change_language(code, window, cx));
                            },
                        ))
                    })
            })
    }

    fn font_menu(&self, chosen: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let fonts = self.terminal_fonts.clone().unwrap_or_default();
        let auto = SharedString::from(t!("Обычный ({})", cx.theme().mono_font_family));
        let label = match chosen {
            "" => auto.clone(),
            name => name.to_string().into(),
        };
        let chosen = SharedString::from(chosen.to_string());
        let this = cx.weak_entity();
        Button::new("terminal-font")
            .label(label.clone())
            .accessibility_label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let first = (auto.clone(), SharedString::default());
                let rest = fonts.iter().map(|font| (font.clone(), font.clone()));
                std::iter::once(first).chain(rest).fold(
                    menu.max_h(px(320.)).scrollable(true),
                    |menu, (label, font)| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(label).checked(font == chosen).on_click(
                            move |_, window, cx| {
                                let font = font.to_string();
                                let _ = this.update(cx, |this, cx| {
                                    this.change_settings(
                                        |settings| settings.terminal_font = font,
                                        window,
                                        cx,
                                    )
                                });
                            },
                        ))
                    },
                )
            })
    }

    fn terminal_view(&self, cx: &mut Context<Self>) -> AnyElement {
        const CURSORS: [Cursor; 3] = [Cursor::Block, Cursor::Beam, Cursor::Underline];
        const CLICKS: [RightClick; 2] = [RightClick::Paste, RightClick::Menu];
        let settings = match &self.store {
            Some(store) => store.settings.clone(),
            None => Settings::default(),
        };
        let size = settings.terminal_font_size;
        let allowed = |size: u8| Some(size).filter(|size| FONT_SIZES.contains(size));
        let resize = |id: &'static str, icon, label: &'static str, to: Option<u8>| {
            Button::new(id)
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
                .disabled(to.is_none())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(to) = to {
                        this.change_settings(|s| s.terminal_font_size = to, window, cx);
                    }
                }))
        };
        let font_size = h_flex()
            .gap(px(6.))
            .child(resize(
                "smaller",
                IconName::Minus,
                t!("Меньше"),
                allowed(size - 1),
            ))
            .child(
                div()
                    .id("font-size")
                    .aria_label(format!("{size} px"))
                    .test_support()
                    .w(px(46.))
                    .text_center()
                    .whitespace_nowrap()
                    .child(format!("{size} px")),
            )
            .child(resize(
                "larger",
                IconName::Plus,
                t!("Больше"),
                allowed(size + 1),
            ));
        let choice = |id: &'static str, labels: &[&'static str], at: Option<usize>| {
            TabBar::new(id)
                .segmented()
                .selected_index(at.unwrap_or(0))
                .children(labels.iter().map(|label| Tab::new().label(*label)))
        };
        let cursor = choice(
            "cursor",
            &[t!("Блок"), t!("Черта"), t!("Подчёркивание")],
            CURSORS.iter().position(|c| *c == settings.cursor),
        )
        .on_click(cx.listener(|this, at: &usize, window, cx| {
            let cursor = CURSORS[*at];
            this.change_settings(|s| s.cursor = cursor, window, cx)
        }));
        let lines = choice(
            "scrollback",
            &[t!("1 000"), t!("10 000"), t!("50 000"), t!("100 000")],
            SCROLLBACK.iter().position(|n| *n == settings.scrollback),
        )
        .on_click(cx.listener(|this, at: &usize, window, cx| {
            let lines = SCROLLBACK[*at];
            this.change_settings(|s| s.scrollback = lines, window, cx)
        }));
        let right = choice(
            "right-click",
            &[t!("Вставка"), t!("Меню")],
            CLICKS.iter().position(|c| *c == settings.right_click),
        )
        .on_click(cx.listener(|this, at: &usize, window, cx| {
            let click = CLICKS[*at];
            this.change_settings(|s| s.right_click = click, window, cx)
        }));
        let blink = Switch::new("cursor-blink")
            .checked(settings.cursor_blink)
            .accessibility_label(t!("Мигание курсора"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change_settings(|s| s.cursor_blink = *on, window, cx)
            }));
        let copy = Switch::new("copy-on-select")
            .checked(settings.copy_on_select)
            .accessibility_label(t!("Копировать при выделении"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change_settings(|s| s.copy_on_select = *on, window, cx)
            }));
        let stats = Switch::new("server-stats")
            .checked(settings.server_stats)
            .accessibility_label(t!("Состояние сервера"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change_settings(|s| s.server_stats = *on, window, cx)
            }));
        let reconnect = Switch::new("reconnect-lost")
            .checked(settings.reconnect)
            .accessibility_label(t!("Подключаться снова при обрыве"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change_settings(|s| s.reconnect = *on, window, cx)
            }));
        let done = Switch::new("command-notifications")
            .checked(settings.command_notifications)
            .accessibility_label(t!("Сообщать о конце команды"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change_settings(|s| s.command_notifications = *on, window, cx)
            }));
        let right_about = match (settings.right_click, settings.copy_on_select) {
            (RightClick::Menu, _) => t!("Открывает меню"),
            (_, true) => t!("Вставляет"),
            (_, false) => t!("Копирует выделенное, без выделения вставляет"),
        };
        let font = self.font_menu(&settings.terminal_font, cx);
        v_flex()
            .child(heading(t!("Терминал")).flex_none())
            .child(self.terminal_sample(&settings, cx))
            .child(option(t!("Шрифт"), "", font, cx))
            .child(option(t!("Размер шрифта"), "", font_size, cx))
            .child(option(t!("Курсор"), t!("Программа может выбрать свой"), cursor, cx))
            .child(option(t!("Мигание курсора"), "", blink, cx))
            .child(option(t!("Строк истории"), "", lines, cx))
            .child(option(
                t!("Копировать при выделении"),
                t!("Сразу, как отпустишь кнопку мыши"),
                copy,
                cx,
            ))
            .child(option(t!("Правая кнопка мыши"), right_about, right, cx))
            .child(option(
                t!("Подключаться снова при обрыве"),
                t!("Попытки идут всё реже, пока сервер не ответит. Команды сами не повторяются."),
                reconnect,
                cx,
            ))
            .child(option(
                t!("Состояние сервера"),
                t!("Процессор, память и диск под терминалом. Раз в 5 секунд Boxfish читает их на \
                 сервере открытой вкладки, ничего туда не устанавливая."),
                stats,
                cx,
            ))
            .child(option(
                t!("Сообщать о конце команды"),
                t!("Если она шла дольше 30 секунд, а окно Boxfish не на виду. Для хостов с блоками \
                 команд. В уведомлении только имя программы, без параметров."),
                done,
                cx,
            ))
            .into_any_element()
    }

    /// The program files of a server are opened in, besides Boxfish itself.
    pub fn external_editor(&self) -> Option<ExternalEditor> {
        let chosen = self
            .store
            .as_ref()
            .map(|store| &store.settings.external_editor);
        match chosen.filter(|path| !path.is_empty()) {
            Some(path) => Some(ExternalEditor::at(Path::new(path))),
            None => self.editors.first().cloned(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn confirm_option(&self, _: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    #[cfg(target_os = "macos")]
    fn confirm_option(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = Switch::new("confirm-person")
            .checked(self.confirms_person())
            .accessibility_label(t!("Подтверждать, что это ты"))
            .on_change(cx.listener(|this, on: &bool, _, cx| this.switch_confirming(*on, cx)));
        Some(option(
            t!("Подтверждать, что это ты"),
            t!(
                "Touch ID, Apple Watch или пароль Mac на боевых серверах. Сниппет с ▷, запуск и \
             остановка контейнера: не чаще раза в 5 минут, но заново после сна, блокировки \
             экрана и перехода в другую программу. \
             «Разрешить» агенту: каждый раз. Выключить это или снять отметку «Боевой» тоже \
             можно только с подтверждением."
            ),
            confirm,
            cx,
        ))
    }

    fn agents_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = match &self.store {
            Some(store) => store.settings.clone(),
            None => Settings::default(),
        };
        let on = settings.agent_replies;
        let notify = Switch::new("agent-notifications")
            .checked(settings.agent_notifications)
            .accessibility_label(t!("Системные уведомления"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.change_settings(|s| s.agent_notifications = on, window, cx);
                this.request_card
                    .update(cx, |card, cx| card.set_notify(on, cx));
            }));
        let tell = Switch::new("agent-action-notifications")
            .checked(settings.agent_action_notifications)
            .accessibility_label(t!("Сообщать о действиях без вопроса"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.change_settings(|s| s.agent_action_notifications = on, window, cx);
                this.action_notices
                    .update(cx, |notices, cx| notices.switch(on, cx));
            }));
        let keep = Switch::new("agent-replies")
            .checked(on && REPLIES_SAVED)
            .disabled(!REPLIES_SAVED)
            .accessibility_label(t!("Хранить ответы серверов"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.change_settings(|s| s.agent_replies = on, window, cx);
                this.agents.read(cx).keep_replies(on);
            }));
        let about = match REPLIES_SAVED {
            true if cfg!(target_os = "macos") => {
                t!(
                    "30 дней, зашифрованными: ключ лежит в Связке ключей. Если выключить, новые \
                 ответы не записываются, а прежние остаются. Удалить их можно кнопкой \
                 «Очистить» в журнале агентов."
                )
            }
            true => {
                t!(
                    "30 дней, зашифрованными: прочитать их можно только под твоей учётной записью \
                 Windows. Если выключить, новые ответы не записываются, а прежние остаются. \
                 Удалить их можно кнопкой «Очистить» в журнале агентов."
                )
            }
            false => {
                t!(
                    "На этой системе Boxfish не умеет шифровать ответы, поэтому не записывает их на диск: они есть в журнале, только пока Boxfish открыт."
                )
            }
        };
        v_flex()
            .child(h_flex().pb_2().child(heading(t!("Агенты"))))
            .child(option(
                t!("Системные уведомления"),
                t!(
                    "Когда агент ждёт ответа, а окно Boxfish не на переднем плане. Команда в \
                 уведомлении не показывается."
                ),
                notify,
                cx,
            ))
            .child(option(
                t!("Сообщать о действиях без вопроса"),
                t!(
                    "Когда агент выполнил команду, записал файл или запустил, остановил или \
                 перезапустил контейнер, не спросив тебя. Приходит и при открытом окне. Команды и \
                 пути к файлам в уведомлении не показываются."
                ),
                tell,
                cx,
            ))
            .child(option(t!("Хранить ответы серверов"), about, keep, cx))
            .children(self.confirm_option(cx))
            .into_any_element()
    }

    fn files_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self
            .store
            .as_ref()
            .map(|store| store.settings.external_editor.clone())
            .unwrap_or_default();
        let first = match self.editors.first() {
            Some(editor) => t!("Автоматически ({})", editor.name),
            None => t!("Не выбран").to_string(),
        };
        let mut choices = vec![(first, String::new())];
        choices.extend(self.editors.iter().map(|editor| {
            let path = editor.program.display().to_string();
            (editor.name.clone(), path)
        }));
        if !choices.iter().any(|(_, path)| *path == chosen) {
            choices.push((ExternalEditor::at(Path::new(&chosen)).name, chosen.clone()));
        }
        let label = choices
            .iter()
            .find(|(_, path)| *path == chosen)
            .map(|(name, _)| name.clone())
            .unwrap_or_default();
        let missing = !chosen.is_empty() && !Path::new(&chosen).exists();
        let this = cx.weak_entity();
        let menu = Button::new("external-editor")
            .label(label.clone())
            .accessibility_label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let menu = choices.iter().fold(menu, |menu, (name, path)| {
                    let (this, path) = (this.clone(), path.clone());
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(path == chosen)
                            .on_click(move |_, window, cx| {
                                let path = path.clone();
                                let _ = this.update(cx, |this, cx| {
                                    this.change_settings(|s| s.external_editor = path, window, cx)
                                });
                            }),
                    )
                });
                let this = this.clone();
                menu.separator()
                    .item(PopupMenuItem::new(t!("Другая программа…")).on_click(
                        move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| this.pick_editor(window, cx));
                        },
                    ))
            });
        let about = if missing {
            t!("Этой программы больше нет. Выбери другую.")
        } else {
            t!(
                "Для пункта «Открыть в …» в меню файла. Изменённый файл уходит на сервер по кнопке в панели файлов."
            )
        };
        let on = self
            .store
            .as_ref()
            .is_some_and(|store| store.settings.file_versions);
        let keep = Switch::new("file-versions")
            .checked(on)
            .accessibility_label(t!("Хранить прежние версии файлов"))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.change_settings(|s| s.file_versions = on, window, cx);
            }));
        let kept = if cfg!(windows) {
            t!(
                "Когда меняешь файл сервера в редакторе, прежний остаётся на этом компьютере на 30 дней, \
             зашифрованным. Вернуть его можно в меню файла: «Прежние версии…»."
            )
        } else if cfg!(target_os = "macos") {
            t!(
                "Когда меняешь файл сервера в редакторе, прежний остаётся на этом компьютере на 30 дней, \
             зашифрованным: ключ лежит в Связке ключей. Вернуть его можно в меню файла: «Прежние версии…»."
            )
        } else {
            t!(
                "Когда меняешь файл сервера в редакторе, прежний остаётся на этом компьютере на 30 дней. \
             Он не зашифрован, но открыть его может только твой пользователь. Вернуть его можно в меню файла: «Прежние версии…»."
            )
        };
        let old = self.store.as_ref().map(|store| {
            let dir = store.dir().to_path_buf();
            window.use_keyed_state("old-versions", cx, |_, cx| OldVersions::new(dir, cx))
        });
        v_flex()
            .child(heading(t!("Файлы")).flex_none())
            .child(option(t!("Внешний редактор"), about, menu, cx))
            .child(option(t!("Хранить прежние версии файлов"), kept, keep, cx))
            .children(old)
            .into_any_element()
    }

    fn pick_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("Выбрать").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| this.use_editor(&path, window, cx));
        })
        .detach();
    }

    pub fn use_editor(&mut self, program: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match ExternalEditor::picked(program) {
            Ok(editor) => {
                let path = editor.program.display().to_string();
                self.change_settings(|s| s.external_editor = path, window, cx);
            }
            Err(text) => window.push_notification(Notification::error(text), cx),
        }
    }

    /// How a terminal looks with these settings.
    fn terminal_sample(&self, settings: &Settings, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let size = settings.terminal_font_size as f32;
        let font = match settings.terminal_font.as_str() {
            "" => theme.mono_font_family.clone(),
            name => name.to_string().into(),
        };
        let line = (size * 1.4).round();
        let cursor = div()
            .bg(theme.foreground)
            .map(|this| match settings.cursor {
                Cursor::Beam => this.w(px(2.)).h(px(line)),
                Cursor::Underline => this.w(px(size * 0.6)).h(px(2.)).mt(px(line - 3.)),
                Cursor::Block | Cursor::Unknown => this.w(px(size * 0.6)).h(px(line)),
            });
        v_flex()
            .my_3()
            .px_4()
            .py_3()
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .overflow_hidden()
            .whitespace_nowrap()
            .font_family(font)
            .text_size(px(size))
            .line_height(px(line))
            .child(t!("0O 1lI {} [] => != Привет"))
            .child(
                h_flex()
                    .items_start()
                    .child(div().text_color(theme.success).child("deploy@web-1"))
                    .child(div().pr(px(size * 0.6)).child(":~$"))
                    .child(cursor),
            )
            .into_any_element()
    }

    fn themes_view(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(store) = &self.store else {
            return div().child(t!("Настройки недоступны: данные Boxfish не открылись."));
        };
        let active = self.active_theme(window);
        let own = store.is_user_theme(&active.id);
        let columns = ((Self::settings_width(window) + 6.) / 160.).floor().max(1.) as u16;
        let cards: Vec<_> = store
            .themes()
            .into_iter()
            .map(|theme| {
                let on = theme.id == active.id;
                self.theme_card(theme, on, cx)
            })
            .collect();
        let settings = &store.settings;
        let dim = cx.theme().muted_foreground;
        let follow = Switch::new("follow-system")
            .checked(settings.follow_system)
            .accessibility_label(boxfish_lang::get(FOLLOW_SYSTEM))
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                if let Some(store) = &mut this.store {
                    store.settings.follow_system = *on;
                    let result = store.save_settings();
                    this.report(result, cx);
                }
                this.show_theme(window, cx);
            }));
        let theme_actions = h_flex()
            .flex_wrap()
            .gap_2()
            .mt_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .truncate()
                    .text_size(px(13.))
                    .text_color(dim)
                    .child(if own {
                        t!("Твоя тема")
                    } else {
                        t!("Встроенная тема. Чтобы изменить цвета, создай копию.")
                    }),
            )
            .map(|this| {
                if own {
                    let (deleted, edited) = (active.clone(), active.clone());
                    this.child(Button::new("delete-theme").label(t!("Удалить")).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.ask_delete_theme(&deleted, window, cx)
                        }),
                    ))
                    .child(
                        Button::new("edit-theme")
                            .label(t!("Изменить"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_theme(edited.clone(), window, cx)
                            })),
                    )
                } else {
                    this.child(
                        Button::new("copy-theme")
                            .label(t!("Создать копию"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_theme(window, cx)),
                            ),
                    )
                }
            })
            .child(
                Button::new("export-theme")
                    .label(t!("Экспорт"))
                    .on_click(cx.listener(|this, _, window, cx| this.export_theme(window, cx))),
            );
        let language = self.language_menu(&settings.language, cx);
        let keep_running = cfg!(windows).then(|| {
            let keep = Switch::new("keep-running")
                .checked(settings.keep_running)
                .accessibility_label(t!("Работать после закрытия окна"))
                .on_change(cx.listener(|this, on: &bool, window, cx| {
                    this.change_settings(|s| s.keep_running = *on, window, cx)
                }));
            option(
                t!("Работать после закрытия окна"),
                t!("Крестик прячет окно, Boxfish остаётся у часов"),
                keep,
                cx,
            )
        });
        v_flex()
            .child(option(
                t!("Язык"),
                t!("Меняется сразу, без перезапуска"),
                language,
                cx,
            ))
            .children(keep_running)
            .child(
                h_flex()
                    .gap_2()
                    .mt_5()
                    .mb_3()
                    .child(heading(t!("Тема")))
                    .child(
                        Button::new("import-theme")
                            .icon(IconName::Download)
                            .label(t!("Импорт"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.import_theme(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("new-theme")
                            .icon(IconName::Plus)
                            .label(t!("Новая тема"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_theme(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap(px(6.))
                    .mx(px(-2.))
                    .children(cards),
            )
            .child(theme_actions)
            .child(div().mt_2().child(option(
                boxfish_lang::get(FOLLOW_SYSTEM),
                t!("Днём светлая, ночью тёмная, если так настроена система"),
                follow,
                cx,
            )))
    }

    fn editor_view(
        &self,
        editor: &ThemeEditor,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = editor.theme.colors;
        let t = cx.theme();
        let contrast = c.lowest_contrast();
        let number = boxfish_lang::decimal(&format!("{contrast:.1}"));
        let readable = contrast >= MIN_CONTRAST;
        let size = self
            .store
            .as_ref()
            .map_or(13, |store| store.settings.terminal_font_size) as f32;
        let columns = ((Self::settings_width(window) + 24.) / 310.)
            .floor()
            .max(1.) as u16;
        let sample = |text: &'static str, color| div().text_color(look::hsla(color)).child(text);
        v_flex()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("close-editor")
                            .icon(IconName::ArrowLeft)
                            .tooltip(t!("К настройкам"))
                            .accessibility_label(t!("К настройкам"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_editor(window, cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                Input::new(&editor.name)
                                    .id("theme-name")
                                    .aria_label(t!("Название темы")),
                            ),
                    )
                    .child(
                        Button::new("export-edited")
                            .icon(IconName::Upload)
                            .label(t!("Экспорт"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.export_theme(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .mt_3()
                    .mb(px(6.))
                    .text_size(px(13.))
                    .text_color(t.muted_foreground)
                    .child(t!("Цвета меняются сразу во всём окне.")),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap_x_6()
                    .children(editor.slots.iter().map(|(slot, picker, code)| {
                        let wrong = Color::parse(&code.read(cx).value()).is_none();
                        h_flex()
                            .min_w_0()
                            .h(px(40.))
                            .gap(px(10.))
                            .border_b_1()
                            .border_color(t.border)
                            .child(
                                div().flex_none().child(
                                    ColorPicker::new(picker)
                                        .small()
                                        .accessibility_label(slot.label()),
                                ),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(slot.label()))
                            .child(
                                div()
                                    .relative()
                                    .w(px(88.))
                                    .flex_none()
                                    .font_family(t.mono_font_family.clone())
                                    .text_size(px(13.))
                                    .child(
                                        Input::new(code)
                                            .id(SharedString::from(format!("code-{}", slot.key())))
                                            .small()
                                            .aria_label(t!("{}, код", slot.label())),
                                    )
                                    // Drawn over the field: its own border turns
                                    // into the focus ring while it is edited.
                                    .when(wrong, |this| {
                                        this.child(
                                            div()
                                                .absolute()
                                                .inset_0()
                                                .rounded(t.radius)
                                                .border_1()
                                                .border_color(t.danger),
                                        )
                                    }),
                            )
                    })),
            )
            .child(
                div()
                    .id("contrast")
                    .test_support()
                    .mt(px(14.))
                    .px_3()
                    .py(px(10.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if readable { t.border } else { t.danger })
                    .bg(t.popover)
                    .text_size(px(13.))
                    .child(if readable {
                        t!(
                            "Текст хорошо читается: наименьший контраст {number}",
                            number = number
                        )
                    } else {
                        t!(
                            "Текст плохо читается: контраст {number}, нужно не меньше 4,5",
                            number = number
                        )
                    }),
            )
            .child(
                v_flex()
                    .mt(px(14.))
                    .px_4()
                    .py_3()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(t.border)
                    .bg(look::hsla(c.terminal))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family(t.mono_font_family.clone())
                    .text_size(px(size))
                    .line_height(px((size * 1.5).round()))
                    .child(
                        h_flex()
                            .child(sample("deploy@web-1", c.green))
                            .child(sample(":", c.text))
                            .child(sample("/srv/shop", c.blue))
                            .child(sample("$ tail logs/app.log", c.text)),
                    )
                    .child(
                        h_flex()
                            .child(sample("INFO", c.green))
                            .child(sample("  order 48213 paid", c.text)),
                    )
                    .child(
                        h_flex()
                            .child(sample("WARN", look::warn_color(&c)))
                            .child(sample("  slow query 1.8s", c.text)),
                    )
                    .child(
                        h_flex()
                            .child(sample("ERROR", c.red))
                            .child(sample(" mail: connection refused", c.text)),
                    ),
            )
    }
}

/// The line about versions that were kept before Boxfish could encrypt them
/// on macOS. Empty when there are none.
struct OldVersions {
    dir: PathBuf,
    count: usize,
    busy: bool,
}

impl OldVersions {
    fn new(dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let this = Self {
            dir,
            count: 0,
            busy: false,
        };
        this.look(cx);
        this
    }

    fn look(&self, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let count = cx.background_spawn(async move { versions::unencrypted(&dir) });
        cx.spawn(async move |this, cx| {
            let count = count.await;
            let _ = this.update(cx, |this, cx| {
                this.count = count;
                cx.notify();
            });
        })
        .detach();
    }

    /// Goes on to the end even when the person leaves the settings.
    fn run(
        &mut self,
        work: fn(&Path) -> Moved,
        done: &'static str,
        failed: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        cx.notify();
        let dir = self.dir.clone();
        let moved = cx.background_spawn(async move { work(&dir) });
        cx.spawn_in(window, async move |this, cx| {
            let moved = moved.await;
            let _ = cx.update(|window, cx| {
                let note = match &moved.error {
                    None => Notification::success(format!("{done}: {}.", moved.done)),
                    Some(error) => Notification::error(t!(
                        "{}: {}. Они остались как были. Причина: {}.",
                        failed,
                        moved.left,
                        io_text(error)
                    )),
                };
                window.push_notification(note, cx);
            });
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.look(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = SharedString::from(t!("Удалить незашифрованные версии: {}?", self.count));
        let this = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            dialog
                .title(title.clone())
                .description(t!(
                    "Вернуть их будет нельзя. Файлы на серверах и зашифрованные версии останутся."
                ))
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(t!("Удалить"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        let (done, failed) =
                            (t!("Удалено версий"), t!("Не удалось удалить версий"));
                        this.run(versions::delete_old, done, failed, window, cx);
                    });
                    true
                })
        });
    }
}

impl Render for OldVersions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.count == 0 {
            return div().into_any_element();
        }
        let actions = h_flex()
            .gap_2()
            .child(
                Button::new("delete-old-versions")
                    .label(t!("Удалить"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.ask_delete(window, cx))),
            )
            .child(
                Button::new("encrypt-old-versions")
                    .label(t!("Зашифровать"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let (done, failed) = (
                            t!("Зашифровано версий"),
                            t!("Не удалось зашифровать версий"),
                        );
                        this.run(versions::encrypt_old, done, failed, window, cx);
                    })),
            );
        option(
            div()
                .id("old-versions")
                .test_support()
                .child(t!("Незашифрованные прежние версии: {}", self.count)),
            t!(
                "Boxfish записал их, когда ещё не умел шифровать на Mac. Без тебя они не изменятся и \
             удалятся, когда каждой исполнится 30 дней."
            ),
            actions,
            cx,
        )
    }
}

fn read_theme(path: &Path) -> std::result::Result<Theme, String> {
    let unread = |error: std::io::Error| t!("Файл не открылся: {}.", io_text(&error));
    let size = std::fs::metadata(path).map_err(unread)?.len();
    if size > MAX_THEME_FILE {
        return Err(t!("Файл слишком большой для темы.").into());
    }
    let bytes = std::fs::read(path).map_err(unread)?;
    Theme::import(&String::from_utf8_lossy(&bytes)).map_err(|error| error.to_string())
}

/// Installed fonts whose letters are all of one width. Only names that look
/// like it are opened: a computer has hundreds of fonts.
fn terminal_fonts(cx: &App) -> Rc<[SharedString]> {
    const HINTS: [&str; 15] = [
        "mono",
        "code",
        "consol",
        "courier",
        "terminal",
        "typewriter",
        "hack",
        "iosevka",
        "menlo",
        "monaco",
        "meslo",
        "fixed",
        "pragmata",
        "nerd font",
        "gothic",
    ];
    let text = cx.text_system();
    let even = |name: &str| {
        let id = text.resolve_font(&font(name.to_string()));
        let width = |letter| {
            let size = text.advance(id, px(100.), letter).ok()?;
            Some(f32::from(size.width).round())
        };
        let wide = width('W');
        wide.is_some() && ['i', '.', '0'].iter().all(|letter| width(*letter) == wide)
    };
    text.all_font_names()
        .into_iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            !name.starts_with('@') && HINTS.iter().any(|hint| lower.contains(hint)) && even(name)
        })
        .map(SharedString::from)
        .collect()
}

/// What program this is.
fn about(window: &Window, cx: &mut Context<Boxfish>) -> impl IntoElement + use<> {
    let logo = logo(48., window, cx);
    let theme = cx.theme();
    v_flex()
        .id("about")
        .test_support()
        .gap_3()
        .child(heading(t!("О программе")).flex_none())
        .child(
            h_flex().gap_3().child(logo).child(
                v_flex()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Boxfish"))
                    .child(
                        div()
                            .id("about-version")
                            .test_support()
                            .aria_label(t!("Версия {}", env!("CARGO_PKG_VERSION")))
                            .text_size(px(13.))
                            .text_color(theme.muted_foreground)
                            .child(t!("Версия {}", env!("CARGO_PKG_VERSION"))),
                    ),
            ),
        )
}
