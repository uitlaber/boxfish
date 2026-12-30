//! The "Туннели" page.

use crate::dialogs::{self, CloseForm, FORM_CONTEXT};
use crate::tunnels::{
    TunnelChange, TunnelDraft, TunnelProblems, TunnelState, Tunnels, browser_url,
};
use boxfish_core::model::{HostId, Tunnel};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        switch::Switch,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelsEvent {
    /// Apply to the store, save the tunnels and hand the store to
    /// [`Tunnels::set_data`].
    Change(TunnelChange),
}

struct Form {
    id: Option<String>,
    host: Option<HostId>,
    autostart: bool,
    name: Entity<InputState>,
    local_port: Entity<InputState>,
    remote_host: Entity<InputState>,
    remote_port: Entity<InputState>,
    problems: TunnelProblems,
    _subscriptions: Vec<Subscription>,
}

impl Form {
    fn draft(&self, cx: &App) -> TunnelDraft {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        TunnelDraft {
            id: self.id.clone(),
            name: text(&self.name),
            host_id: self.host.clone(),
            local_port: text(&self.local_port),
            remote_host: text(&self.remote_host),
            remote_port: text(&self.remote_port),
            autostart: self.autostart,
        }
    }
}

pub struct TunnelsPage {
    tunnels: Entity<Tunnels>,
    form: Option<Form>,
    focus: FocusHandle,
    _observe: Subscription,
}

impl EventEmitter<TunnelsEvent> for TunnelsPage {}

impl Focusable for TunnelsPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TunnelsPage {
    pub fn new(tunnels: Entity<Tunnels>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&tunnels, |_, _, cx| cx.notify());
        Self {
            tunnels,
            form: None,
            focus: cx.focus_handle(),
            _observe: observe,
        }
    }

    /// Texts the fields keep, in the language of now.
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.form {
            form.name.update(cx, |input, cx| {
                input.set_placeholder(t!("Например, База магазина"), window, cx)
            });
        }
        cx.notify();
    }

    fn open_form(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let tunnels = self.tunnels.read(cx);
        let old = id
            .as_ref()
            .and_then(|id| tunnels.list().iter().find(|t| t.id == *id))
            .cloned();
        // With a single host there is nothing to choose.
        let only = match tunnels.hosts() {
            [host] => Some(host.id.clone()),
            _ => None,
        };
        let mut input = |value: String, hint: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value)
            })
        };
        let port = |port: Option<u16>| port.map_or_else(String::new, |p| p.to_string());
        let name = input(
            old.as_ref().map_or_else(String::new, |t| t.name.clone()),
            t!("Например, База магазина"),
            cx,
        );
        let local_port = input(port(old.as_ref().map(|t| t.local_port)), "5433", cx);
        let remote_host = input(
            old.as_ref()
                .map_or_else(|| "localhost".into(), |t| t.remote_host.clone()),
            "localhost",
            cx,
        );
        let remote_port = input(port(old.as_ref().map(|t| t.remote_port)), "5432", cx);
        name.update(cx, |state, cx| state.focus(window, cx));
        let subscriptions = [&name, &local_port, &remote_host, &remote_port]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => {
                            // Problems are rechecked only once they were shown.
                            if let Some(form) = &mut this.form
                                && form.problems != TunnelProblems::default()
                            {
                                form.problems = form.draft(cx).check().err().unwrap_or_default();
                            }
                            cx.notify();
                        }
                        _ => {}
                    }
                })
            })
            .collect();
        self.form = Some(Form {
            host: old.as_ref().map(|t| t.host_id.clone()).or(only),
            autostart: old.as_ref().is_some_and(|t| t.autostart),
            id,
            name,
            local_port,
            remote_host,
            remote_port,
            problems: TunnelProblems::default(),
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
        match form.draft(cx).check() {
            Ok(tunnel) => {
                cx.emit(TunnelsEvent::Change(TunnelChange::Put(tunnel)));
                self.close_form(window, cx);
            }
            Err(problems) => {
                form.problems = problems;
                cx.notify();
            }
        }
    }

    fn confirm_delete(&mut self, tunnel: Tunnel, window: &mut Window, cx: &mut Context<Self>) {
        let line: SharedString = self.route(&tunnel, cx).into();
        let title = t!("Удалить туннель «{}»?", tunnel.name);
        let this = cx.entity().downgrade();
        dialogs::confirm(
            title,
            Rc::new(move |_, cx| {
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(13.))
                    .text_color(cx.theme().muted_foreground)
                    .child(line.clone())
                    .into_any_element()
            }),
            ("tunnel-delete", t!("Удалить")),
            Rc::new(move |_, cx| {
                let id = tunnel.id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.tunnels
                        .update(cx, |tunnels, cx| tunnels.turn_off(&id, cx));
                    cx.emit(TunnelsEvent::Change(TunnelChange::Delete(id)));
                });
            }),
            window,
            cx,
        );
    }

    fn host_name(&self, id: &str, cx: &App) -> String {
        let host = self.tunnels.read(cx).host(id);
        host.map_or_else(|| t!("удалённый хост").into(), |h| h.name.clone())
    }

    fn route(&self, tunnel: &Tunnel, cx: &App) -> String {
        format!(
            "localhost:{} → {} → {}:{}",
            tunnel.local_port,
            self.host_name(&tunnel.host_id, cx),
            tunnel.remote_host,
            tunnel.remote_port
        )
    }

    fn item(&self, tunnel: &Tunnel, cx: &mut Context<Self>) -> AnyElement {
        let id = tunnel.id.clone();
        let state = self.tunnels.read(cx).state(&id);
        let on = matches!(state, TunnelState::Connecting | TunnelState::Working { .. });
        let (note, color) = match &state {
            TunnelState::Off => (t!("Выключен"), cx.theme().muted_foreground),
            TunnelState::Connecting => (t!("Подключается…"), cx.theme().info),
            TunnelState::Working { .. } => (t!("Работает"), cx.theme().success),
            TunnelState::Failed(_) => (t!("Ошибка"), cx.theme().danger),
        };
        let url = match state {
            TunnelState::Working { local_port } => browser_url(tunnel, local_port),
            _ => None,
        };
        let local: SharedString = format!("localhost:{}", tunnel.local_port).into();
        let address: SharedString = format!("127.0.0.1:{}", tunnel.local_port).into();
        let rest: SharedString = format!(
            "→ {} → {}:{}",
            self.host_name(&tunnel.host_id, cx),
            tunnel.remote_host,
            tunnel.remote_port
        )
        .into();
        let full: SharedString = self.route(tunnel, cx).into();
        let name: SharedString = tunnel.name.clone().into();
        let copy_tip: SharedString = t!("Скопировать {address}", address = address).into();

        let local_part = div()
            .id(SharedString::from(format!("tunnel-local:{id}")))
            .test_support()
            .aria_label(local.clone())
            .flex_none()
            .child(local)
            .when_some(url, |this, url| {
                let tip: SharedString = t!("Открыть {url} в браузере", url = url).into();
                this.cursor_pointer()
                    .underline()
                    .text_color(cx.theme().link)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(move |_, _, cx| cx.open_url(&url))
            });
        let line = h_flex()
            .w_full()
            .gap_1()
            .whitespace_nowrap()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(12.5))
            .text_color(cx.theme().muted_foreground)
            .child(local_part)
            .child(
                Button::new(SharedString::from(format!("tunnel-copy:{id}")))
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(Icon::new(IconName::Copy))
                    .tooltip(copy_tip)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(address.to_string()))
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("tunnel-route:{id}")))
                    .min_w_0()
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .child(rest),
            );

        let small = |button_id: String, icon: IconName, tip: &'static str| {
            Button::new(SharedString::from(button_id))
                .ghost()
                .small()
                .flex_none()
                .icon(Icon::new(icon))
                .tooltip(tip)
        };
        let (edit_id, delete_tunnel, switch_id) = (id.clone(), tunnel.clone(), id.clone());
        let known_host = self.tunnels.read(cx).host(&tunnel.host_id).is_some();
        let error = match &state {
            TunnelState::Failed(message) => Some(message.clone()),
            _ => None,
        };
        let note_id = SharedString::from(format!("tunnel-state:{id}"));

        v_flex()
            .id(SharedString::from(format!("tunnel:{id}")))
            .test_support()
            .w_full()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .whitespace_nowrap()
                                    .child(div().min_w_0().truncate().child(name.clone()))
                                    .child(
                                        div()
                                            .id(note_id)
                                            .test_support()
                                            .aria_label(note)
                                            .flex_none()
                                            .text_size(px(12.))
                                            .text_color(color)
                                            .child(note),
                                    ),
                            )
                            .child(line),
                    )
                    .child(
                        small(
                            format!("tunnel-edit:{id}"),
                            IconName::Pencil,
                            t!("Изменить"),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_form(Some(edit_id.clone()), window, cx)
                            },
                        )),
                    )
                    .child(
                        small(format!("tunnel-x:{id}"), IconName::X, t!("Удалить")).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.confirm_delete(delete_tunnel.clone(), window, cx)
                            }),
                        ),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("tunnel-switch:{id}")))
                            .checked(on)
                            .disabled(!known_host)
                            .accessibility_label(name)
                            .on_change(cx.listener(move |this, _: &bool, window, cx| {
                                this.tunnels.update(cx, |tunnels, cx| {
                                    tunnels.toggle(&switch_id, window, cx)
                                })
                            })),
                    ),
            )
            .children(error.map(|message| {
                div()
                    .id(SharedString::from(format!("tunnel-error:{id}")))
                    .test_support()
                    .aria_label(SharedString::from(message.clone()))
                    .w_full()
                    .text_size(px(12.5))
                    .text_color(cx.theme().danger)
                    .child(message)
            }))
            .into_any_element()
    }

    fn form_view(&self, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let field = |label: &'static str, control: AnyElement, problem: Option<&'static str>| {
            v_flex()
                .min_w_0()
                .gap_1()
                .child(div().text_size(px(13.)).text_color(muted).child(label))
                .child(control)
                .children(
                    problem.map(|text| div().text_size(px(12.)).text_color(danger).child(text)),
                )
        };
        let tunnels = self.tunnels.read(cx);
        let chosen: SharedString = form
            .host
            .as_ref()
            .and_then(|id| tunnels.host(id))
            .map_or_else(|| t!("Выбрать хост").into(), |h| h.name.clone().into());
        let hosts: Vec<(HostId, SharedString)> = tunnels
            .hosts()
            .iter()
            .map(|h| (h.id.clone(), h.name.clone().into()))
            .collect();
        // Two tunnels may share a port, but only one of them can be on.
        let port = form.local_port.read(cx).value().trim().parse::<u16>().ok();
        let shared_with = tunnels
            .list()
            .iter()
            .find(|t| Some(t.local_port) == port && Some(&t.id) != form.id.as_ref())
            .map(|t| {
                t!(
                    "Этот порт уже у туннеля «{}»: одновременно они не заработают.",
                    t.name
                )
            });
        let this = cx.entity().downgrade();
        let host_button = Button::new("tunnel-host")
            .w_full()
            .label(chosen)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (id, name) in &hosts {
                    let (this, id) = (this.clone(), id.clone());
                    menu = menu.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                        let id = id.clone();
                        let _ = this.update(cx, |this, cx| {
                            if let Some(form) = &mut this.form {
                                form.host = Some(id);
                                form.problems.host = None;
                                cx.notify();
                            }
                        });
                    }));
                }
                menu.scrollable(true).max_h(px(260.))
            });
        let cell = |basis: f32| div().flex_1().min_w(px(basis));

        v_flex()
            .id("tunnel-form")
            .test_support()
            .key_context(FORM_CONTEXT)
            .on_action(cx.listener(|this, _: &CloseForm, window, cx| this.close_form(window, cx)))
            .m_3()
            .p_3()
            .gap_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_3()
                    .child(cell(200.).child(field(
                        t!("Название"),
                        Input::new(&form.name).into_any_element(),
                        None,
                    )))
                    .child(cell(160.).child(field(
                        t!("Через хост"),
                        host_button.into_any_element(),
                        form.problems.host,
                    ))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_3()
                    .child(cell(150.).child(field(
                        t!("Порт на компьютере"),
                        Input::new(&form.local_port).into_any_element(),
                        form.problems.local_port,
                    )))
                    .child(cell(180.).child(field(
                        t!("Адрес на сервере"),
                        Input::new(&form.remote_host).into_any_element(),
                        form.problems.remote_host,
                    )))
                    .child(cell(130.).child(field(
                        t!("Порт на сервере"),
                        Input::new(&form.remote_port).into_any_element(),
                        form.problems.remote_port,
                    ))),
            )
            .children(
                shared_with.map(|text| div().text_size(px(12.5)).text_color(muted).child(text)),
            )
            .child(
                Checkbox::new("tunnel-autostart")
                    .label(t!("Включать при подключении к хосту"))
                    .checked(form.autostart)
                    .on_change(cx.listener(|this, value: &bool, _, cx| {
                        if let Some(form) = &mut this.form {
                            form.autostart = *value;
                            cx.notify();
                        }
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("tunnel-cancel").label(t!("Отмена")).on_click(
                            cx.listener(|this, _, window, cx| this.close_form(window, cx)),
                        ),
                    )
                    .child(
                        Button::new("tunnel-ok")
                            .primary()
                            .label(if form.id.is_some() {
                                t!("Сохранить")
                            } else {
                                t!("Добавить")
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for TunnelsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.tunnels.read(cx).list().to_vec();
        let no_hosts = self.tunnels.read(cx).hosts().is_empty();
        let editing = self.form.as_ref().and_then(|f| f.id.clone());
        let mut body = v_flex().w_full();
        if let Some(form) = self.form.as_ref().filter(|f| f.id.is_none()) {
            body = body.child(self.form_view(form, cx));
        }
        for tunnel in &list {
            let child = match &self.form {
                Some(form) if editing.as_deref() == Some(tunnel.id.as_str()) => {
                    self.form_view(form, cx)
                }
                _ => self.item(tunnel, cx),
            };
            body = body.child(child);
        }
        if list.is_empty() && self.form.is_none() {
            let text = match no_hosts {
                true => t!("Туннелей пока нет. Сначала добавь хост, через который они пойдут."),
                false => {
                    t!(
                        "Туннелей пока нет. Добавь порт на этом компьютере, который будет вести на сервер."
                    )
                }
            };
            body = body.child(
                div()
                    .id("tunnels-empty")
                    .test_support()
                    .w_full()
                    .pt(px(48.))
                    .px_6()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            );
        }
        v_flex()
            .id("tunnels")
            .track_focus(&self.focus)
            .size_full()
            .text_size(px(14.))
            .text_color(cx.theme().foreground)
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("Порт на твоём компьютере ведёт на сервер")),
                    )
                    .child(
                        Button::new("tunnels-new")
                            .flex_none()
                            .icon(Icon::new(IconName::Plus))
                            .label(t!("Добавить"))
                            .disabled(no_hosts)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_form(None, window, cx)),
                            ),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    div()
                        .id("tunnels-scroll")
                        .size_full()
                        .overflow_y_scrollbar()
                        .child(body),
                ),
            )
    }
}
