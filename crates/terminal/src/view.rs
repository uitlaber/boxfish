//! The terminal as a GPUI view: input, mouse, clipboard and events for the window.

use std::future::poll_fn;
use std::ops::Range;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{CursorShape, NamedColor};
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NoAction, ParentElement, Pixels,
    Point, Render, ScrollDelta, ScrollEvent, SharedString, Size, Styled, Task, UTF16Selection,
    Window, actions, div, point, px, size,
};

use crate::blocks::Block;
use crate::core::{Link, SCROLLBACK_LINES, SearchStatus, SelectionKind, TermEvent, Terminal};
use crate::element::TerminalElement;
use crate::inbox::{Inbox, Signal, TerminalWriter};
use crate::keys::{encode_key, latin_key};
use crate::mouse::{
    BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT, MouseAction, Paste, alt_scroll_bytes, mouse_report,
    paste_bytes, prepare_paste,
};
use crate::theme::TerminalTheme;

pub const MIN_FONT_SIZE: f32 = 10.;
pub const MAX_FONT_SIZE: f32 = 20.;

actions!(
    boxfish_terminal,
    [
        /// Copies the selection and drops it. Without one the key goes on to the program,
        /// so this may be bound to Ctrl+C.
        CopySelection,
        PasteClipboard,
        SelectAll
    ]
);

/// Key context of a focused terminal, for the application's own bindings.
pub const KEY_CONTEXT: &str = "BoxfishTerminal";
/// Output is parsed in pieces this big so painting can take the lock in between.
const PARSE_CHUNK: usize = 64 * 1024;
/// Shortest time between repaints while output is streaming.
const FRAME_INTERVAL: Duration = Duration::from_millis(8);
const BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// Space on the right that holds the scrollbar.
pub(crate) const SCROLLBAR_GUTTER: f32 = 10.;
const SCROLLBAR_MIN_THUMB: f32 = 28.;

/// Lets the terminal have the keys that GPUI Kit's root view binds for every window
/// (Tab, Ctrl+C and so on). Call once, after `gpui_kit::init`. Keys for [`CopySelection`],
/// [`PasteClipboard`] and [`SelectAll`] are the application's to choose.
pub fn init(cx: &mut App) {
    let keys = [
        "tab",
        "shift-tab",
        "ctrl-c",
        "cmd-c",
        "escape",
        "enter",
        "space",
        "backspace",
        "delete",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
    ];
    cx.bind_keys(keys.map(|key| KeyBinding::new(key, NoAction, Some(KEY_CONTEXT))));
}

/// Whether a click with these keys opens the link under it. On macOS Ctrl+click is the
/// right button.
fn opens_links(modifiers: &Modifiers) -> bool {
    let held = if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    };
    held && !modifiers.shift
}

/// How a terminal behaves; may change while it is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalOptions {
    /// The cursor until a program asks for its own.
    pub cursor: CursorShape,
    pub cursor_blink: bool,
    /// Lines kept above the screen.
    pub scrollback: usize,
    /// Copies a selection as soon as the mouse button is released.
    pub copy_on_select: bool,
    /// The right button asks for a menu ([`TerminalEvent::Menu`]) instead of copying
    /// and pasting.
    pub right_click_menu: bool,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            cursor: CursorShape::Block,
            cursor_blink: false,
            scrollback: SCROLLBACK_LINES,
            copy_on_select: false,
            right_click_menu: false,
        }
    }
}

/// Look of a terminal.
#[derive(Clone, Debug)]
pub struct TerminalConfig {
    pub theme: TerminalTheme,
    /// Monospaced font; another one of the system is tried when it is missing.
    pub font_family: SharedString,
    /// In pixels, kept within [`MIN_FONT_SIZE`]..=[`MAX_FONT_SIZE`].
    pub font_size: f32,
    /// Row height as a multiple of the font size.
    pub line_height: f32,
    /// Space around the text, in pixels.
    pub padding: f32,
    pub options: TerminalOptions,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            theme: TerminalTheme::default(),
            font_family: if cfg!(target_os = "macos") {
                "Menlo".into()
            } else {
                "Cascadia Mono".into()
            },
            font_size: 14.,
            line_height: 1.25,
            padding: 6.,
            options: TerminalOptions::default(),
        }
    }
}

/// What the terminal tells the window that hosts it.
#[derive(Clone, Debug, PartialEq)]
pub enum TerminalEvent {
    /// Bytes for the server: typed text, key sequences, mouse reports, pastes and the
    /// emulator's replies to the program's queries.
    Input(Vec<u8>),
    /// The grid size changed; pass it to the server (SSH `window-change`).
    Resized {
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    },
    /// Title set by the program, or `None` to go back to the default one.
    TitleChanged(Option<String>),
    Bell,
    /// A command ended; see [`TerminalView::blocks`].
    CommandDone {
        id: u64,
        code: Option<i32>,
        took: Duration,
    },
    /// The user Ctrl+clicked (Cmd+clicked on macOS) a link (http, https, ftp or mailto).
    OpenUrl(String),
    /// The program asks to put text on the clipboard (OSC 52). The window decides
    /// whether to allow it; the terminal itself never writes it and never lets the
    /// program read the clipboard.
    ClipboardWrite(String),
    /// The right button went down here, in window coordinates, and
    /// [`TerminalOptions::right_click_menu`] is on.
    Menu(Point<Pixels>),
    /// The user pasted several lines while the program does not support bracketed
    /// paste, so every line would run at once. Ask, then call
    /// [`TerminalView::paste_confirmed`] with the same text.
    PasteConfirm {
        text: String,
        lines: usize,
    },
}

/// A command in view with its place, from the top left corner of the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockPlace {
    pub block: Block,
    pub top: Pixels,
    pub height: Pixels,
    /// Where the row of the command is and how much of it is free on the right.
    pub head: Option<(Pixels, Pixels)>,
    pub row_height: Pixels,
}

/// Counters for diagnostics and benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalStats {
    /// Frames painted so far.
    pub frames: u64,
    /// Server bytes parsed so far.
    pub bytes_parsed: u64,
    /// Server bytes queued and not parsed yet.
    pub bytes_pending: usize,
}

/// Where the cell grid is on screen; set by the element on every paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Geometry {
    pub bounds: Bounds<Pixels>,
    /// Top left corner of cell (0, 0).
    pub origin: Point<Pixels>,
    pub cell: Size<Pixels>,
    pub cols: usize,
    pub rows: usize,
}

impl Geometry {
    /// Viewport cell under a window position, clamped to the grid, and whether the
    /// position is in the right half of the cell.
    pub(crate) fn cell_at(&self, position: Point<Pixels>) -> (usize, usize, bool) {
        let x = f32::from(position.x - self.origin.x) / f32::from(self.cell.width);
        let y = f32::from(position.y - self.origin.y) / f32::from(self.cell.height);
        let col = (x.floor().max(0.) as usize).min(self.cols.saturating_sub(1));
        let row = (y.floor().max(0.) as usize).min(self.rows.saturating_sub(1));
        let right_half = x >= self.cols as f32 || (x >= 0. && x.fract() >= 0.5);
        (col, row, right_half)
    }

    pub(crate) fn cell_bounds(&self, col: usize, row: usize, cells: usize) -> Bounds<Pixels> {
        Bounds::new(
            point(
                self.origin.x + self.cell.width * col as f32,
                self.origin.y + self.cell.height * row as f32,
            ),
            size(self.cell.width * cells as f32, self.cell.height),
        )
    }

    pub(crate) fn scrollbar_track(&self) -> Bounds<Pixels> {
        Bounds::new(
            point(
                self.bounds.right() - px(SCROLLBAR_GUTTER),
                self.bounds.top(),
            ),
            size(px(SCROLLBAR_GUTTER), self.bounds.size.height),
        )
    }
}

/// Top and height of the scrollbar thumb inside a track of `track` pixels.
pub(crate) fn scrollbar_thumb(
    track: f32,
    rows: usize,
    history: usize,
    offset: usize,
) -> (f32, f32) {
    let total = (rows + history) as f32;
    let height = (track * rows as f32 / total)
        .max(SCROLLBAR_MIN_THUMB)
        .min(track);
    let travel = track - height;
    let top = if history == 0 {
        0.
    } else {
        travel * (history - offset.min(history)) as f32 / history as f32
    };
    (top, height)
}

/// Scrollback offset that puts the thumb's top at `top`.
pub(crate) fn scrollbar_offset(track: f32, rows: usize, history: usize, top: f32) -> usize {
    let (_, height) = scrollbar_thumb(track, rows, history, 0);
    let travel = track - height;
    if travel <= 0. || history == 0 {
        return 0;
    }
    let fraction = (top / travel).clamp(0., 1.);
    (history as f32 * (1. - fraction)).round() as usize
}

#[derive(Default)]
struct MouseState {
    /// A selection drag is in progress.
    selecting: bool,
    /// Button reported to the program as pressed.
    reported: Option<u8>,
    /// Cell of the last motion report.
    last_cell: Option<(usize, usize)>,
    /// Dragging the scrollbar: distance from the thumb's top to the grab point.
    scrollbar_grab: Option<f32>,
    /// Leftover wheel movement smaller than a line, in pixels.
    wheel: f32,
    /// Link under the pointer when a click that opens it started.
    pressed_link: Option<Link>,
}

/// A terminal emulator view. Create it with `cx.new(|cx| TerminalView::new(..))`.
pub struct TerminalView {
    pub(crate) term: Arc<FairMutex<Terminal>>,
    inbox: Arc<Inbox>,
    parsed: Arc<AtomicU64>,
    pub(crate) focus: FocusHandle,
    pub(crate) config: TerminalConfig,
    pub(crate) geometry: Option<Geometry>,
    /// Text being composed by an input method, not sent yet.
    pub(crate) marked_text: Option<String>,
    pub(crate) hovered_link: Option<Link>,
    pub(crate) scrollbar_hot: bool,
    mouse: MouseState,
    title: Option<String>,
    /// Whether a blinking cursor is currently shown.
    pub(crate) blink_visible: bool,
    blink_task: Option<Task<()>>,
    pub(crate) frames: u64,
    pub(crate) force_focused: bool,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn new(config: TerminalConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut config = config;
        config.font_size = config.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        let mut terminal = Terminal::new(80, 24, config.theme.clone());
        let options = config.options;
        terminal.set_options(options.scrollback, options.cursor, options.cursor_blink);
        let term = Arc::new(FairMutex::new(terminal));
        let inbox = Arc::new(Inbox::default());
        let dirty = Arc::new(Signal::default());
        let parsed = Arc::new(AtomicU64::new(0));
        let focus = cx.focus_handle();

        // Parsing runs off the main thread so a flood of output cannot freeze the window.
        let parser = cx.background_executor().spawn({
            let (term, inbox, dirty, parsed) =
                (term.clone(), inbox.clone(), dirty.clone(), parsed.clone());
            let executor = cx.background_executor().clone();
            async move {
                loop {
                    let deadline = term.lock().sync_deadline();
                    let data = match deadline {
                        None => Some(inbox.take().await),
                        Some(deadline) => {
                            let wait = deadline.saturating_duration_since(Instant::now());
                            let mut take = pin!(inbox.take());
                            let mut timer = pin!(executor.timer(wait));
                            poll_fn(|cx| {
                                if let Poll::Ready(data) = take.as_mut().poll(cx) {
                                    return Poll::Ready(Some(data));
                                }
                                timer.as_mut().poll(cx).map(|_| None)
                            })
                            .await
                        }
                    };
                    match data {
                        Some(data) => {
                            for chunk in data.chunks(PARSE_CHUNK) {
                                term.lock().advance(chunk);
                                inbox.parsed(chunk.len());
                                parsed.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                                dirty.raise();
                            }
                        }
                        None => {
                            if term.lock().flush_expired_sync() {
                                dirty.raise();
                            }
                        }
                    }
                }
            }
        });

        // One repaint per batch of output, however many writes it took.
        let pump = cx.spawn(async move |this, cx| {
            loop {
                dirty.wait().await;
                if this.update(cx, |this, cx| this.sync(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(FRAME_INTERVAL).await;
            }
        });

        cx.on_focus(&focus, window, |this, _, cx| this.focus_changed(true, cx))
            .detach();
        cx.on_blur(&focus, window, |this, _, cx| this.focus_changed(false, cx))
            .detach();

        Self {
            term,
            inbox,
            parsed,
            focus,
            config,
            geometry: None,
            marked_text: None,
            hovered_link: None,
            scrollbar_hot: false,
            mouse: MouseState::default(),
            title: None,
            blink_visible: true,
            blink_task: None,
            frames: 0,
            force_focused: false,
            _tasks: vec![parser, pump],
        }
    }

    // ----- output -----

    /// Shows output of the remote program. Returns at once; safe to call with any amount.
    pub fn write(&self, bytes: &[u8]) {
        self.inbox.push(bytes);
    }

    /// A handle that feeds output from another thread (for example the SSH reader).
    pub fn writer(&self) -> TerminalWriter {
        TerminalWriter {
            inbox: self.inbox.clone(),
        }
    }

    pub fn stats(&self) -> TerminalStats {
        TerminalStats {
            frames: self.frames,
            bytes_parsed: self.parsed.load(Ordering::Relaxed),
            bytes_pending: self.inbox.pending(),
        }
    }

    /// Picks up what the parser produced: events for the window and a repaint.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let events = self.term.lock().take_events();
        for event in events {
            match event {
                TermEvent::Reply(bytes) => cx.emit(TerminalEvent::Input(bytes)),
                TermEvent::Title(title) => {
                    self.title = title.clone();
                    cx.emit(TerminalEvent::TitleChanged(title));
                }
                TermEvent::Bell => cx.emit(TerminalEvent::Bell),
                TermEvent::ClipboardStore(text) => cx.emit(TerminalEvent::ClipboardWrite(text)),
                TermEvent::CursorBlinkChanged => {}
                TermEvent::CommandDone { id, code, took } => {
                    cx.emit(TerminalEvent::CommandDone { id, code, took })
                }
            }
        }
        // Output may have moved the text under a link the pointer was resting on.
        self.hovered_link = None;
        cx.notify();
    }

    // ----- appearance -----

    pub fn theme(&self) -> &TerminalTheme {
        &self.config.theme
    }

    pub fn set_theme(&mut self, theme: TerminalTheme, cx: &mut Context<Self>) {
        self.term.lock().set_theme(theme.clone());
        self.config.theme = theme;
        cx.notify();
    }

    pub fn font_size(&self) -> f32 {
        self.config.font_size
    }

    /// Sets the font size in pixels, limited to 10..=20. The grid is resized on the next frame.
    pub fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.config.font_size = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        cx.notify();
    }

    pub fn set_font_family(&mut self, family: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.config.font_family = family.into();
        cx.notify();
    }

    pub fn options(&self) -> TerminalOptions {
        self.config.options
    }

    pub fn set_options(&mut self, options: TerminalOptions, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.config.options, options);
        if old == options {
            return;
        }
        let emulator = |o: TerminalOptions| (o.scrollback, o.cursor, o.cursor_blink);
        if emulator(old) != emulator(options) {
            let (scrollback, cursor, blink) = emulator(options);
            self.term.lock().set_options(scrollback, cursor, blink);
        }
        cx.notify();
    }

    /// Columns and rows of the grid.
    pub fn size(&self) -> (u16, u16) {
        let (cols, rows) = self.term.lock().size();
        (cols as u16, rows as u16)
    }

    /// Title set by the program, if any.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Terminal modes the program switched on (bracketed paste, alternate screen and so on).
    pub fn mode(&self) -> TermMode {
        self.term.lock().mode()
    }

    /// Text of the visible screen, for tests and diagnostics.
    pub fn screen_text(&self) -> String {
        self.term.lock().screen_text()
    }

    /// Direct access to the emulator, for what the view has no method for
    /// (for example selecting a range from code). Repaint with `cx.notify()` afterwards.
    pub fn with_terminal<R>(&self, f: impl FnOnce(&mut Terminal) -> R) -> R {
        f(&mut self.term.lock())
    }

    /// Draws the cursor as focused even in an inactive window. For screenshots.
    #[doc(hidden)]
    pub fn set_force_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.force_focused = focused;
        cx.notify();
    }

    /// Called by the element when the space or the font changed.
    pub(crate) fn set_geometry(&mut self, geometry: Geometry, cx: &mut Context<Self>) {
        let changed = {
            let mut term = self.term.lock();
            let cell_w = f32::from(geometry.cell.width).round() as u16;
            let cell_h = f32::from(geometry.cell.height).round() as u16;
            term.set_cell_pixels(cell_w, cell_h);
            term.resize(geometry.cols, geometry.rows)
        };
        if changed || self.geometry.is_none() {
            cx.emit(TerminalEvent::Resized {
                cols: geometry.cols as u16,
                rows: geometry.rows as u16,
                pixel_width: (f32::from(geometry.cell.width) * geometry.cols as f32).round() as u16,
                pixel_height: (f32::from(geometry.cell.height) * geometry.rows as f32).round()
                    as u16,
            });
        }
        self.geometry = Some(geometry);
    }

    // ----- input -----

    /// Sends bytes to the server as if typed, and returns the view to the newest output.
    pub fn input(&mut self, bytes: impl Into<Vec<u8>>, cx: &mut Context<Self>) {
        let bytes = bytes.into();
        if bytes.is_empty() {
            return;
        }
        {
            let mut term = self.term.lock();
            term.scroll_to_bottom();
            term.clear_selection();
        }
        self.restart_blink(cx);
        cx.emit(TerminalEvent::Input(bytes));
        cx.notify();
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Context<Self>) {
        let report = {
            let mut term = self.term.lock();
            term.set_focused(focused);
            term.mode().contains(TermMode::FOCUS_IN_OUT)
        };
        if report {
            let bytes: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            cx.emit(TerminalEvent::Input(bytes.to_vec()));
        }
        if !focused {
            self.marked_text = None;
            self.hovered_link = None;
        }
        self.restart_blink(cx);
        cx.notify();
    }

    /// Handles a key press. Returns whether the terminal consumed it; text keys are not
    /// consumed here because they arrive through the text-input path.
    pub fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        // While an input method is composing, keys belong to it.
        if self.marked_text.is_some() {
            return false;
        }
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        let key = latin_key(&keystroke.key);

        match (key.as_str(), m.control, m.shift, m.alt) {
            ("insert", true, false, false) => {
                self.copy(cx);
                return true;
            }
            ("insert", false, true, false) => {
                self.paste(cx);
                return true;
            }
            _ => {}
        }

        let mode = self.term.lock().mode();
        // Shift with the paging keys moves through history, as long as the program
        // is not on the alternate screen (where there is no history).
        if m.shift && !m.control && !m.alt && !mode.contains(TermMode::ALT_SCREEN) {
            let mut term = self.term.lock();
            let handled = match key.as_str() {
                "pageup" => {
                    term.scroll_page_up();
                    true
                }
                "pagedown" => {
                    term.scroll_page_down();
                    true
                }
                "home" => {
                    term.scroll_to_top();
                    true
                }
                "end" => {
                    term.scroll_to_bottom();
                    true
                }
                _ => false,
            };
            drop(term);
            if handled {
                cx.notify();
                return true;
            }
        }

        // AltGr and similar: the key produces a character, let the text path have it.
        if event.prefer_character_input {
            return false;
        }
        match encode_key(keystroke, mode) {
            Some(bytes) => {
                self.input(bytes, cx);
                true
            }
            None => false,
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.handle_key(event, cx) {
            cx.stop_propagation();
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_hover(window.mouse_position(), event.modifiers, cx);
    }

    // ----- clipboard -----

    /// Copies the selection to the clipboard. Returns whether there was one.
    pub fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.term.lock().selection_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// Pastes the clipboard, asking through [`TerminalEvent::PasteConfirm`] when needed.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    /// Pastes `text` as if it came from the clipboard.
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        let mode = self.term.lock().mode();
        match prepare_paste(text, mode) {
            Paste::Send(bytes) => self.input(bytes, cx),
            Paste::Confirm { text, lines } => cx.emit(TerminalEvent::PasteConfirm { text, lines }),
        }
    }

    /// Sends a paste the user agreed to after [`TerminalEvent::PasteConfirm`].
    pub fn paste_confirmed(&mut self, text: &str, cx: &mut Context<Self>) {
        let mode = self.term.lock().mode();
        self.input(paste_bytes(text, mode), cx);
    }

    // ----- selection -----

    pub fn selection_text(&self) -> Option<String> {
        self.term.lock().selection_text()
    }

    /// Where a bar of this size fits beside a finished selection, from the top
    /// left corner of the view: under its last row, above the first one when
    /// there is no room, else at the bottom.
    pub fn beside_selection(&self, bar: Size<Pixels>) -> Option<Point<Pixels>> {
        let geometry = self.geometry.filter(|_| !self.mouse.selecting)?;
        let term = self.term.lock();
        let (first, last, col) = term.selection_rows().filter(|_| term.has_selection())?;
        drop(term);
        if last < 0 || first >= geometry.rows as i32 {
            return None;
        }
        const GAP: Pixels = px(6.);
        let space = geometry.bounds.size;
        let top = geometry.origin.y - geometry.bounds.origin.y;
        let row = |row: i32| top + geometry.cell.height * row as f32;
        let lowest = space.height - bar.height - GAP;
        let (below, above) = (row(last + 1) + GAP, row(first) - bar.height - GAP);
        let y = match () {
            _ if below <= lowest => below,
            _ if above >= GAP => above,
            _ => lowest.max(px(0.)),
        };
        let x = geometry.origin.x - geometry.bounds.origin.x + geometry.cell.width * col as f32;
        let right = space.width - bar.width - px(SCROLLBAR_GUTTER) - GAP;
        Some(point(x.min(right).max(GAP), y))
    }

    /// The commands in view, when the shell marks them.
    pub fn blocks(&self) -> Vec<BlockPlace> {
        let Some(geometry) = self.geometry else {
            return Vec::new();
        };
        let (cell, bounds) = (geometry.cell, geometry.bounds);
        let row = |row: usize| geometry.origin.y - bounds.origin.y + cell.height * row as f32;
        let left = geometry.origin.x - bounds.origin.x;
        let blocks = self.term.lock().blocks();
        blocks
            .into_iter()
            .map(|block| BlockPlace {
                block,
                top: row(block.rows.0),
                height: cell.height * (block.rows.1 - block.rows.0 + 1) as f32,
                head: block.head.map(|(at, col)| {
                    let used = left + cell.width * col as f32;
                    (row(at), bounds.size.width - used - px(SCROLLBAR_GUTTER))
                }),
                row_height: cell.height,
            })
            .collect()
    }

    /// The folder the shell was in at its last prompt, when it tells that.
    pub fn folder(&self) -> Option<String> {
        self.term.lock().folder().map(str::to_string)
    }

    /// The top and the height of each line in view whose text has this colour
    /// of the palette, from the top of the view.
    pub fn colored_lines(&self, color: NamedColor) -> Vec<(Pixels, Pixels)> {
        let Some(geometry) = self.geometry else {
            return Vec::new();
        };
        let top = geometry.origin.y - geometry.bounds.origin.y;
        let height = geometry.cell.height;
        let lines = self.term.lock().colored_lines(color);
        lines
            .into_iter()
            .map(|(first, last)| {
                let rows = (last - first + 1) as f32;
                (top + height * first as f32, height * rows)
            })
            .collect()
    }

    pub fn at_prompt(&self) -> bool {
        self.term.lock().at_prompt()
    }

    /// The command as it was typed and what it printed.
    pub fn block_text(&self, id: u64) -> Option<(String, String)> {
        self.term.lock().block_text(id)
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.term.lock().select_all();
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.term.lock().clear_selection();
        cx.notify();
    }

    // ----- scrolling -----

    /// Scrolls by lines; positive goes back in history.
    pub fn scroll_lines(&mut self, lines: i32, cx: &mut Context<Self>) {
        self.term.lock().scroll_lines(lines);
        cx.notify();
    }

    pub fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        self.term.lock().scroll_to_top();
        cx.notify();
    }

    pub fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.term.lock().scroll_to_bottom();
        cx.notify();
    }

    // ----- search -----

    /// Highlights every occurrence of `query` and jumps to the one nearest the bottom
    /// of the view. Lowercase queries ignore case. An empty query ends the search.
    pub fn set_search(&mut self, query: &str, cx: &mut Context<Self>) -> SearchStatus {
        let status = self.term.lock().set_search(query);
        cx.notify();
        status
    }

    /// Like [`TerminalView::set_search`], with a regular expression.
    pub fn set_search_regex(&mut self, pattern: &str, cx: &mut Context<Self>) -> SearchStatus {
        let status = self.term.lock().set_search_regex(pattern);
        cx.notify();
        status
    }

    /// Goes to the next match, towards newer output; wraps around.
    pub fn search_next(&mut self, cx: &mut Context<Self>) -> SearchStatus {
        let status = self.term.lock().search_step(true);
        cx.notify();
        status
    }

    /// Goes to the previous match, towards older output; wraps around.
    pub fn search_prev(&mut self, cx: &mut Context<Self>) -> SearchStatus {
        let status = self.term.lock().search_step(false);
        cx.notify();
        status
    }

    pub fn search_status(&self) -> SearchStatus {
        self.term.lock().search_status()
    }

    pub fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.term.lock().clear_search();
        cx.notify();
    }

    // ----- cursor blinking -----

    /// Called by the element with what the cursor on screen needs.
    pub(crate) fn set_blinking(&mut self, blinking: bool, cx: &mut Context<Self>) {
        if blinking == self.blink_task.is_some() {
            return;
        }
        if !blinking {
            self.blink_task = None;
            self.blink_visible = true;
            return;
        }
        self.blink_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let alive = this.update(cx, |this, cx| {
                    this.blink_visible = !this.blink_visible;
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Typing shows the cursor at once and restarts its rhythm.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_visible = true;
        if self.blink_task.take().is_some() {
            self.set_blinking(true, cx);
        }
    }

    // ----- mouse -----

    fn button_code(button: MouseButton) -> Option<u8> {
        match button {
            MouseButton::Left => Some(BUTTON_LEFT),
            MouseButton::Middle => Some(BUTTON_MIDDLE),
            MouseButton::Right => Some(BUTTON_RIGHT),
            _ => None,
        }
    }

    /// Whether the program takes mouse events right now. Shift always overrides it.
    fn mouse_goes_to_program(mode: TermMode, modifiers: &Modifiers) -> bool {
        mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift
    }

    fn report(
        &mut self,
        action: MouseAction,
        col: usize,
        row: usize,
        modifiers: &Modifiers,
        mode: TermMode,
        cx: &mut Context<Self>,
    ) {
        // Shift is ours, so the program never sees it.
        let modifiers = Modifiers {
            shift: false,
            ..*modifiers
        };
        if let Some(bytes) = mouse_report(action, col, row, &modifiers, mode) {
            cx.emit(TerminalEvent::Input(bytes));
        }
    }

    pub(crate) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(geometry) = self.geometry else {
            return;
        };
        window.focus(&self.focus, cx);
        let (col, row, right_half) = geometry.cell_at(event.position);

        // Scrollbar first: it sits on top of the grid's right edge.
        if event.button == MouseButton::Left && geometry.scrollbar_track().contains(&event.position)
        {
            let (history, offset, alt) = {
                let term = self.term.lock();
                (
                    term.history_size(),
                    term.display_offset(),
                    term.mode().contains(TermMode::ALT_SCREEN),
                )
            };
            if history > 0 && !alt {
                let track = f32::from(geometry.bounds.size.height);
                let y = f32::from(event.position.y - geometry.bounds.top());
                let (top, height) = scrollbar_thumb(track, geometry.rows, history, offset);
                let grab = if y >= top && y <= top + height {
                    y - top
                } else {
                    // A click on the track jumps so the thumb is centred on the pointer.
                    let offset = scrollbar_offset(track, geometry.rows, history, y - height / 2.);
                    self.term.lock().set_display_offset(offset);
                    height / 2.
                };
                self.mouse.scrollbar_grab = Some(grab);
                cx.notify();
                return;
            }
        }

        let mode = self.term.lock().mode();
        if Self::mouse_goes_to_program(mode, &event.modifiers) {
            if let Some(code) = Self::button_code(event.button) {
                self.mouse.reported = Some(code);
                self.mouse.last_cell = Some((col, row));
                self.report(
                    MouseAction::Press(code),
                    col,
                    row,
                    &event.modifiers,
                    mode,
                    cx,
                );
            }
            return;
        }

        match event.button {
            MouseButton::Left => {
                if opens_links(&event.modifiers) {
                    self.mouse.pressed_link = self.term.lock().link_at(col, row);
                    if self.mouse.pressed_link.is_some() {
                        return;
                    }
                }
                let mut term = self.term.lock();
                if event.modifiers.shift && term.has_selection() {
                    term.update_selection(col, row, right_half);
                } else {
                    let kind = match event.click_count {
                        0 | 1 if event.modifiers.alt => SelectionKind::Block,
                        0 | 1 => SelectionKind::Simple,
                        2 => SelectionKind::Word,
                        _ => SelectionKind::Line,
                    };
                    term.start_selection(kind, col, row, right_half);
                }
                drop(term);
                self.mouse.selecting = true;
                cx.notify();
            }
            MouseButton::Right if self.config.options.right_click_menu => {
                cx.emit(TerminalEvent::Menu(event.position));
            }
            MouseButton::Right => {
                // Like PuTTY and Windows Terminal: copy when something is selected, else
                // paste. What was copied when it was selected needs no second copy.
                if !self.config.options.copy_on_select && self.copy(cx) {
                    self.clear_selection(cx);
                } else {
                    self.paste(cx);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(geometry) = self.geometry else {
            return;
        };

        if let Some(grab) = self.mouse.scrollbar_grab {
            if event.pressed_button != Some(MouseButton::Left) {
                self.mouse.scrollbar_grab = None;
            } else {
                let track = f32::from(geometry.bounds.size.height);
                let y = f32::from(event.position.y - geometry.bounds.top());
                let mut term = self.term.lock();
                let offset = scrollbar_offset(track, geometry.rows, term.history_size(), y - grab);
                term.set_display_offset(offset);
                drop(term);
                cx.notify();
            }
            return;
        }

        let (col, row, right_half) = geometry.cell_at(event.position);

        if self.mouse.selecting {
            if event.pressed_button != Some(MouseButton::Left) {
                self.mouse.selecting = false;
                return;
            }
            let mut term = self.term.lock();
            // Dragging past the top or bottom edge scrolls and extends the selection.
            if event.position.y < geometry.origin.y {
                term.scroll_lines(1);
            } else if event.position.y
                > geometry.origin.y + geometry.cell.height * geometry.rows as f32
            {
                term.scroll_lines(-1);
            }
            term.update_selection(col, row, right_half);
            drop(term);
            cx.notify();
            return;
        }

        let inside = geometry.bounds.contains(&event.position);
        let mode = self.term.lock().mode();
        if Self::mouse_goes_to_program(mode, &event.modifiers) || self.mouse.reported.is_some() {
            if (inside || self.mouse.reported.is_some()) && self.mouse.last_cell != Some((col, row))
            {
                self.mouse.last_cell = Some((col, row));
                let action = MouseAction::Motion(self.mouse.reported);
                self.report(action, col, row, &event.modifiers, mode, cx);
            }
            return;
        }

        let hot = geometry.scrollbar_track().contains(&event.position);
        if hot != self.scrollbar_hot {
            self.scrollbar_hot = hot;
            cx.notify();
        }
        self.update_hover(event.position, event.modifiers, cx);
    }

    pub(crate) fn mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(geometry) = self.geometry else {
            return;
        };
        let (col, row, _) = geometry.cell_at(event.position);

        if event.button == MouseButton::Left && self.mouse.scrollbar_grab.take().is_some() {
            cx.notify();
            return;
        }

        if let Some(code) = Self::button_code(event.button)
            && self.mouse.reported == Some(code)
        {
            self.mouse.reported = None;
            let mode = self.term.lock().mode();
            self.report(
                MouseAction::Release(code),
                col,
                row,
                &event.modifiers,
                mode,
                cx,
            );
            return;
        }

        if event.button != MouseButton::Left {
            return;
        }
        if let Some(link) = self.mouse.pressed_link.take() {
            // Open only if the button came up over the same link.
            let still = self.term.lock().link_at(col, row);
            if still.as_ref() == Some(&link) {
                cx.emit(TerminalEvent::OpenUrl(link.url));
            }
            return;
        }
        if self.mouse.selecting {
            self.mouse.selecting = false;
            let mut term = self.term.lock();
            let selected = term.has_selection();
            if !selected {
                term.clear_selection();
            }
            drop(term);
            if selected && self.config.options.copy_on_select {
                self.copy(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(geometry) = self.geometry else {
            return;
        };
        let cell_height = f32::from(geometry.cell.height);
        // Line deltas already include the system's lines-per-notch setting.
        let (dx, dy) = match event.delta {
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
            ScrollDelta::Lines(delta) => (delta.x * cell_height, delta.y * cell_height),
        };
        // Windows turns Shift+wheel into horizontal scrolling; here Shift means
        // "scroll the history even though the program wants the mouse".
        let delta = if dy == 0. && event.modifiers.shift {
            dx
        } else {
            dy
        };
        self.mouse.wheel += delta;
        let lines = (self.mouse.wheel / cell_height).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.mouse.wheel -= lines as f32 * cell_height;
        let up = lines > 0;
        let count = lines.unsigned_abs() as usize;

        let mode = self.term.lock().mode();
        if Self::mouse_goes_to_program(mode, &event.modifiers) {
            let (col, row, _) = geometry.cell_at(event.position);
            let action = if up {
                MouseAction::WheelUp
            } else {
                MouseAction::WheelDown
            };
            for _ in 0..count {
                self.report(action, col, row, &event.modifiers, mode, cx);
            }
            return;
        }
        if !event.modifiers.shift
            && let Some(bytes) = alt_scroll_bytes(up, count, mode)
        {
            cx.emit(TerminalEvent::Input(bytes));
            return;
        }
        self.term.lock().scroll_lines(lines);
        cx.notify();
    }

    /// Finds the link under the pointer while Ctrl (Cmd on macOS) is held.
    fn update_hover(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let Some(geometry) = self.geometry else {
            return;
        };
        let wanted = opens_links(&modifiers) && geometry.bounds.contains(&position);
        let link = if wanted {
            let (col, row, _) = geometry.cell_at(position);
            let mut term = self.term.lock();
            if term.mode().intersects(TermMode::MOUSE_MODE) {
                None
            } else {
                term.link_at(col, row)
            }
        } else {
            None
        };
        if link != self.hovered_link {
            self.hovered_link = link;
            cx.notify();
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        div()
            .size_full()
            .track_focus(&self.focus)
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &CopySelection, _, cx| {
                if this.copy(cx) {
                    this.clear_selection(cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &PasteClipboard, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .child(TerminalElement::new(
                cx.entity(),
                self.focus.clone(),
                focused,
            ))
    }
}

/// Text input and input methods (IME). Typed characters arrive here, not as key presses.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_text
            .as_ref()
            .map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked_text.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        if text.is_empty() {
            cx.notify();
        } else {
            self.input(text.as_bytes(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        new_text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = (!new_text.is_empty()).then(|| new_text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where the input method should put its candidate window: at the cursor.
        let geometry = self.geometry?;
        let (col, row) = self.term.lock().cursor_cell()?;
        Some(geometry.cell_bounds(col, row, 1))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry {
            bounds: Bounds::new(point(px(100.), px(50.)), size(px(820.), px(500.))),
            origin: point(px(106.), px(56.)),
            cell: size(px(8.), px(18.)),
            cols: 100,
            rows: 27,
        }
    }

    #[test]
    fn position_to_cell() {
        let g = geometry();
        assert_eq!(g.cell_at(point(px(106.), px(56.))), (0, 0, false));
        assert_eq!(g.cell_at(point(px(111.), px(56.))), (0, 0, true));
        assert_eq!(g.cell_at(point(px(114.), px(74.))), (1, 1, false));
        // Outside the grid the nearest cell is used.
        assert_eq!(g.cell_at(point(px(0.), px(0.))), (0, 0, false));
        assert_eq!(g.cell_at(point(px(5000.), px(5000.))), (99, 26, true));
        assert_eq!(g.cell_at(point(px(102.), px(60.))), (0, 0, false));
    }

    #[test]
    fn cell_to_bounds() {
        let g = geometry();
        let b = g.cell_bounds(2, 3, 2);
        assert_eq!(b.origin, point(px(122.), px(110.)));
        assert_eq!(b.size, size(px(16.), px(18.)));
        let track = g.scrollbar_track();
        assert_eq!(track.origin.x, px(910.));
        assert_eq!(track.size.height, px(500.));
    }

    #[test]
    fn scrollbar_thumb_position() {
        // No history: the thumb fills the track.
        assert_eq!(scrollbar_thumb(500., 25, 0, 0), (0., 500.));
        // At the bottom the thumb touches the bottom of the track.
        let (top, height) = scrollbar_thumb(500., 25, 75, 0);
        assert_eq!(height, 125.);
        assert_eq!(top + height, 500.);
        // Scrolled all the way back it is at the top.
        assert_eq!(scrollbar_thumb(500., 25, 75, 75).0, 0.);
        // Long history keeps a thumb big enough to grab.
        let (top, height) = scrollbar_thumb(500., 25, 10_000, 0);
        assert_eq!(height, SCROLLBAR_MIN_THUMB);
        assert_eq!(top + height, 500.);
    }

    #[test]
    fn scrollbar_drag_maps_back_to_offset() {
        for offset in [0usize, 1, 40, 75] {
            let (top, _) = scrollbar_thumb(500., 25, 75, offset);
            assert_eq!(scrollbar_offset(500., 25, 75, top), offset);
        }
        assert_eq!(scrollbar_offset(500., 25, 75, -50.), 75);
        assert_eq!(scrollbar_offset(500., 25, 75, 9999.), 0);
        assert_eq!(scrollbar_offset(500., 25, 0, 10.), 0);
    }

    #[test]
    fn font_size_limits() {
        let config = TerminalConfig::default();
        assert!((MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&config.font_size));
        assert_eq!(MIN_FONT_SIZE, 10.);
        assert_eq!(MAX_FONT_SIZE, 20.);
    }
}
