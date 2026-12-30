//! Demo of the terminal widget: plays recorded sequences and echoes input.
//!
//! ```text
//! cargo run -p boxfish-terminal --example demo -- [options]
//!   --theme dark|light     colours (default dark)
//!   --font NAME            font family (default Cascadia Mono)
//!   --font-size N          10..20 (default 14)
//!   --scene play|main|alt|scroll|cursors
//!                          play (default) shows everything in turn; the others are still pictures
//!   --cursor N             cursor style as in DECSCUSR: 2 block, 4 underline, 6 bar (1, 3, 5 blink)
//!   --no-activate          open without taking keyboard focus (the cursor is still drawn as focused)
//!   --unfocused            with --no-activate: draw the cursor as it looks without focus
//!   --selftest             send keystrokes through the window and print what the terminal emits
//!   --bench                feed 10 MB of text, print the time and quit
//! ```

use std::time::{Duration, Instant};

use boxfish_terminal::{SelectionKind, TerminalConfig, TerminalEvent, TerminalTheme, TerminalView};
use gpui_kit::{
    App, AppContext, Bounds, Context, Entity, Focusable, IntoElement, KeyBinding, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PlatformInput, Render, ScrollDelta, ScrollEvent, Styled, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, point, px, size,
};

#[derive(Clone, Copy, PartialEq)]
enum Scene {
    Play,
    Main,
    Alt,
    Scroll,
    Cursors,
}

struct Options {
    unfocused: bool,
    cursor: u8,
    light: bool,
    font: Option<String>,
    font_size: f32,
    scene: Scene,
    activate: bool,
    selftest: bool,
    bench: bool,
}

fn options() -> Options {
    let mut options = Options {
        unfocused: false,
        cursor: 0,
        light: false,
        font: None,
        font_size: 14.,
        scene: Scene::Play,
        activate: true,
        selftest: false,
        bench: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--theme" => options.light = args.next().as_deref() == Some("light"),
            "--font" => options.font = args.next(),
            "--cursor" => options.cursor = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--font-size" => {
                options.font_size = args.next().and_then(|v| v.parse().ok()).unwrap_or(14.);
            }
            "--scene" => {
                options.scene = match args.next().as_deref() {
                    Some("main") => Scene::Main,
                    Some("alt") => Scene::Alt,
                    Some("scroll") => Scene::Scroll,
                    Some("cursors") => Scene::Cursors,
                    _ => Scene::Play,
                };
            }
            "--no-activate" => options.activate = false,
            "--unfocused" => options.unfocused = true,
            "--selftest" => options.selftest = true,
            "--bench" => options.bench = true,
            other => eprintln!("неизвестный параметр: {other}"),
        }
    }
    options
}

/// The recorded picture: palette, attributes, frames, blocks, wide characters, Russian text.
fn main_scene() -> String {
    let mut s = String::new();
    s.push_str("\x1b]0;Boxfish Terminal: демо\x07");
    s.push_str("\x1b[1mBoxfish Terminal\x1b[0m \x1b[2m· проверка отрисовки\x1b[0m\r\n\r\n");

    s.push_str("16 цветов    ");
    for i in 0..8 {
        s.push_str(&format!("\x1b[48;5;{i}m    "));
    }
    s.push_str("\x1b[0m  ");
    for i in 0..8 {
        s.push_str(&format!("\x1b[3{i}m Aa"));
    }
    s.push_str("\x1b[0m\r\n             ");
    for i in 8..16 {
        s.push_str(&format!("\x1b[48;5;{i}m    "));
    }
    s.push_str("\x1b[0m  ");
    for i in 0..8 {
        s.push_str(&format!("\x1b[1;9{i}m Aa"));
    }
    s.push_str("\x1b[0m\r\n");

    s.push_str("256 цветов   ");
    for row in 0..3 {
        if row > 0 {
            s.push_str("\r\n             ");
        }
        for i in 0..72 {
            s.push_str(&format!("\x1b[48;5;{}m ", 16 + row * 72 + i));
        }
        s.push_str("\x1b[0m");
    }
    s.push_str("\r\n             ");
    for i in 232..256 {
        s.push_str(&format!("\x1b[48;5;{i}m   "));
    }
    s.push_str("\x1b[0m\r\n");

    s.push_str("24 бита      ");
    for i in 0..72u32 {
        let (r, g, b) = hue(i as f32 / 72.);
        s.push_str(&format!("\x1b[48;2;{r};{g};{b}m "));
    }
    s.push_str("\x1b[0m\r\n\r\n");

    s.push_str("Начертания   обычный \x1b[1mжирный\x1b[0m \x1b[3mкурсив\x1b[0m \x1b[1;3mжирный курсив\x1b[0m ");
    s.push_str("\x1b[2mтусклый\x1b[0m \x1b[7m инверсия \x1b[0m \x1b[9mзачёркнутый\x1b[0m\r\n");
    s.push_str("Подчёркнуто  \x1b[4mодной\x1b[0m \x1b[4:2mдвумя\x1b[0m \x1b[4:3mволной\x1b[0m ");
    s.push_str("\x1b[4:4mточками\x1b[0m \x1b[4:5mштрихами\x1b[0m \x1b[4;58;5;203mцветной линией\x1b[0m\r\n\r\n");

    s.push_str("Рамки        ┌──────────┬─────────┐ ┏━━━━━━━━━━┳━━━━━━━━━┓ ╔══════════╦═════════╗ ╭─────────╮\r\n");
    s.push_str("             │ хост     │ статус  │ ┃ хост     ┃ статус  ┃ ║ хост     ║ статус  ║ │ круглая │\r\n");
    s.push_str("             ├──────────┼─────────┤ ┣━━━━━━━━━━╋━━━━━━━━━┫ ╠══════════╬═════════╣ │  рамка  │\r\n");
    s.push_str("             │ web-01   │ \x1b[32m● в сети\x1b[0m│ ┃ db-02    ┃ \x1b[31m● сбой\x1b[0m  ┃ ║ cache-03 ║ \x1b[33m● ждёт\x1b[0m  ║ │         │\r\n");
    s.push_str("             └──────────┴─────────┘ ┗━━━━━━━━━━┻━━━━━━━━━┛ ╚══════════╩═════════╝ ╰─────────╯\r\n");
    s.push_str("             ╒═╤═╕ ╓─╥─╖ ┍━┯━┑ ┎─┰─┒ ┌─┲━┓  ┄┄┄┄ ┅┅┅┅ ┈┈┈┈ ╌╌╌╌ ╍╍╍╍  ╶─╴ ╺━╸\r\n");
    s.push_str("             ╞═╪═╡ ╟─╫─╢ ┝━┿━┥ ┠─╂─┨ ┡━╃─┤  ┆ ┇ ┊ ┋ ╎ ╏ │ ┃ ║        ╷ ╻\r\n");
    s.push_str("             ╘═╧═╛ ╙─╨─╜ ┕━┷━┙ ┖─┸─┚ └─┴─┘  ┆ ┇ ┊ ┋ ╎ ╏ │ ┃ ║        ╵ ╹\r\n\r\n");

    s.push_str("Блоки        ▁▂▃▄▅▆▇█ ▏▎▍▌▋▊▉█ ░▒▓█ ▖▗▘▙▚▛▜▝▞▟ ▀▄▌▐▔▕   ");
    s.push_str("CPU \x1b[32m██████████████▌\x1b[2m░░░░░░░░░\x1b[0m 62%\r\n");
    s.push_str("             \x1b[36m▁▂▃▄▅▆▇█▇▆▅▄▃▂▁▁▂▃▄▅▆▇█▇▆▅▄▃▂▁\x1b[0m   ");
    s.push_str("RAM \x1b[33m███████▏\x1b[2m░░░░░░░░░░░░░░░░\x1b[0m 31%\r\n\r\n");

    s.push_str("Широкие      │日本語のテキスト│한국어│中文字符│\r\n");
    s.push_str("             │🙂🚀🔥✅📦👍🎉🐟│ эмодзи по две клетки\r\n");
    s.push_str("             │1234567890123456│ линейка: границы должны совпасть\r\n\r\n");

    s.push_str(
        "Русский      Съешь же ещё этих мягких французских булок, да выпей чаю. ЁЖИК ёжик №1\r\n",
    );
    s.push_str("Ссылка       https://example.com/docs?page=2 (Ctrl+клик), ");
    s.push_str("\x1b]8;;https://example.com/osc8\x1b\\ссылка OSC 8\x1b]8;;\x1b\\\r\n\r\n");
    s
}

fn hue(t: f32) -> (u8, u8, u8) {
    let channel = |shift: f32| {
        let x = ((t + shift).fract() * 6. - 3.).abs() - 1.;
        (x.clamp(0., 1.) * 255.) as u8
    };
    (channel(0.), channel(2. / 3.), channel(1. / 3.))
}

/// A full-screen program on the alternate screen, drawn to the current size.
fn alt_scene(cols: usize, rows: usize) -> String {
    let (cols, rows) = (cols.max(40), rows.max(10));
    let mut s = String::from("\x1b[?1049h\x1b[?25l\x1b[0m\x1b[2J");
    let at = |row: usize, col: usize| format!("\x1b[{row};{col}H");
    let inner = cols - 2;

    let title = " Альтернативный экран ";
    let left = 2;
    s.push_str(&at(1, 1));
    s.push_str(&format!(
        "\x1b[36m╔{}\x1b[1;37m{title}\x1b[0;36m{}╗",
        "═".repeat(left),
        "═".repeat(inner - left - title.chars().count())
    ));
    for row in 2..rows - 1 {
        s.push_str(&at(row, 1));
        s.push('║');
        s.push_str(&at(row, cols));
        s.push('║');
    }
    s.push_str(&at(rows - 1, 1));
    s.push_str(&format!("╚{}╝\x1b[0m", "═".repeat(inner)));

    let split = cols / 2;
    s.push_str(&format!("{}\x1b[36m╤", at(1, split)));
    for row in 2..rows - 1 {
        s.push_str(&format!("{}│", at(row, split)));
    }
    s.push_str(&format!("{}╧\x1b[0m", at(rows - 1, split)));

    let files = [
        ("..", "каталог"),
        ("etc", "каталог"),
        ("журнал.log", "12 КБ"),
        ("заметки.txt", "3 КБ"),
        ("архив.tar.gz", "48 МБ"),
        ("фото 日本.png", "2 МБ"),
    ];
    for (i, (name, info)) in files.iter().enumerate() {
        let row = 3 + i;
        if row >= rows - 1 {
            break;
        }
        let width = split.saturating_sub(4);
        let name_width = width.saturating_sub(10);
        let wide = name.chars().filter(|c| *c as u32 > 0x2e80).count();
        let pad = name_width.saturating_sub(name.chars().count() + wide);
        let style = if i == 2 {
            "\x1b[30;46m"
        } else if i < 2 {
            "\x1b[1;34m"
        } else {
            ""
        };
        s.push_str(&format!(
            "{}{style} {name}{}{info:>9} \x1b[0m",
            at(row, 3),
            " ".repeat(pad)
        ));
    }

    let bars = [("ЦП", 0.62, 32), ("Память", 0.31, 33), ("Диск", 0.87, 31)];
    let bar_width = (cols - split).saturating_sub(18);
    for (i, (label, value, color)) in bars.iter().enumerate() {
        let row = 3 + i * 2;
        if row >= rows - 1 {
            break;
        }
        let eighths = (bar_width as f32 * 8. * value) as usize;
        let partial = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][eighths % 8];
        let full = eighths / 8;
        s.push_str(&format!(
            "{}{label:<7}\x1b[{color}m{}{partial}\x1b[0m{}{:>4.0}%",
            at(row, split + 2),
            "█".repeat(full),
            " ".repeat(bar_width.saturating_sub(full + 1)),
            value * 100.
        ));
    }
    s.push_str(&format!(
        "{}\x1b[2mРазмер {cols}×{rows}. Мышь передаётся программе (SGR).\x1b[0m",
        at(10.min(rows - 2), split + 2)
    ));

    s.push_str(&at(rows, 1));
    for (i, label) in ["Помощь", "Меню", "Просмотр", "Правка", "Копия", "Выход"]
        .iter()
        .enumerate()
    {
        s.push_str(&format!("\x1b[0m{}\x1b[30;46m{label:<9}", i + 1));
    }
    s.push_str("\x1b[0m\x1b[K");
    // Mouse reporting on, as a full-screen program would.
    s.push_str("\x1b[?1000h\x1b[?1002h\x1b[?1006h");
    s
}

const LEAVE_ALT: &str = "\x1b[?1000l\x1b[?1002l\x1b[?1006l\x1b[?25h\x1b[?1049l";
const PROMPT: &str = "\x1b[1;32mdemo\x1b[0m:\x1b[1;34m~\x1b[0m$ ";

fn scroll_scene() -> String {
    let mut s = String::new();
    for i in 1..=400 {
        let level = match i % 7 {
            0 => "\x1b[31mERROR\x1b[0m",
            3 => "\x1b[33mWARN \x1b[0m",
            _ => "\x1b[32mINFO \x1b[0m",
        };
        s.push_str(&format!(
            "2026-01-15 10:{:02}:{:02} {level} служба №{i}: запрос обработан за {} мс\r\n",
            i / 60,
            i % 60,
            i * 7 % 250
        ));
    }
    s
}

fn cursors_scene() -> String {
    // The cursor ends up on a wide character, then on a plain one with --cursor.
    String::from("Курсор стоит на букве «б»: а\x1b[sбв 日本\x1b[u")
}

/// Shows bytes the way `cat -v` would.
fn printable(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\x1b' => out.push_str("^["),
                '\x7f' => out.push_str("^?"),
                c if (c as u32) < 0x20 => {
                    out.push('^');
                    out.push((c as u8 + 0x40) as char);
                }
                c => out.push(c),
            }
        }
        for byte in chunk.invalid() {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

struct Demo {
    terminal: Entity<TerminalView>,
    scene: Scene,
    in_alt: bool,
    /// Inputs seen during the self-test.
    log: Vec<String>,
    selftest: bool,
    /// Cell size in pixels, from the last resize.
    cell: (f32, f32),
}

impl Demo {
    fn new(options: &Options, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut config = TerminalConfig {
            theme: if options.light {
                TerminalTheme::light()
            } else {
                TerminalTheme::dracula()
            },
            font_size: options.font_size,
            ..TerminalConfig::default()
        };
        if let Some(font) = &options.font {
            config.font_family = font.clone().into();
        }
        let terminal = cx.new(|cx| TerminalView::new(config, window, cx));
        cx.subscribe(&terminal, Self::on_terminal_event).detach();
        window.focus(&terminal.focus_handle(cx), cx);

        let scene = options.scene;
        let view = terminal.read(cx);
        match scene {
            Scene::Play => {}
            Scene::Main => {
                view.write(main_scene().as_bytes());
                view.write(PROMPT.as_bytes());
            }
            Scene::Alt => {}
            Scene::Scroll => view.write(scroll_scene().as_bytes()),
            Scene::Cursors => view.write(cursors_scene().as_bytes()),
        }
        if options.cursor > 0 {
            view.write(format!("\x1b[{} q", options.cursor).as_bytes());
        }
        if !options.activate && !options.unfocused {
            terminal.update(cx, |view, cx| view.set_force_focused(true, cx));
        }

        match scene {
            Scene::Play => Self::play(&terminal, cx),
            Scene::Scroll => {
                // Still picture: scrolled back, a search and a selection.
                let terminal = terminal.clone();
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(600))
                        .await;
                    terminal.update(cx, |view, cx| {
                        view.scroll_lines(40, cx);
                        let status = view.set_search("error", cx);
                        let status = if status.total > 0 {
                            view.search_prev(cx)
                        } else {
                            status
                        };
                        println!("поиск: {:?} из {}", status.current, status.total);
                        view.with_terminal(|term| {
                            term.start_selection(SelectionKind::Simple, 20, 3, false);
                            term.update_selection(44, 5, true);
                        });
                        cx.notify();
                    });
                })
                .detach();
            }
            _ => {}
        }

        Self {
            terminal,
            scene,
            in_alt: false,
            log: Vec::new(),
            selftest: options.selftest,
            cell: (8., 18.),
        }
    }

    /// Types the recording out the way a server would send it, visits the alternate
    /// screen and comes back to a prompt.
    fn play(terminal: &Entity<TerminalView>, cx: &mut Context<Self>) {
        let writer = terminal.read(cx).writer();
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let timer = |ms: u64| executor.timer(Duration::from_millis(ms));
            timer(300).await;
            for line in main_scene().split_inclusive("\r\n") {
                writer.write(line.as_bytes());
                timer(25).await;
            }
            writer.write("Через две секунды: альтернативный экран…\r\n".as_bytes());
            timer(2000).await;
            let _ = this.update(cx, |this, cx| this.enter_alt(cx));
            timer(3500).await;
            let _ = this.update(cx, |this, cx| this.leave_alt(cx));
            writer.write(
                "Вернулись: прежний текст на месте. Печатайте, ввод отображается.\r\n".as_bytes(),
            );
            writer.write(PROMPT.as_bytes());
        })
        .detach();
    }

    fn enter_alt(&mut self, cx: &mut Context<Self>) {
        self.in_alt = true;
        let view = self.terminal.read(cx);
        let (cols, rows) = view.size();
        view.write(alt_scene(cols as usize, rows as usize).as_bytes());
    }

    fn leave_alt(&mut self, cx: &mut Context<Self>) {
        self.in_alt = false;
        self.terminal.read(cx).write(LEAVE_ALT.as_bytes());
    }

    fn on_terminal_event(
        &mut self,
        terminal: Entity<TerminalView>,
        event: &TerminalEvent,
        cx: &mut Context<Self>,
    ) {
        let note = |text: String| format!("\r\n\x1b[2m[{text}]\x1b[0m\r\n{PROMPT}");
        match event {
            TerminalEvent::Input(bytes) => {
                if self.selftest {
                    self.log.push(printable(bytes));
                    return;
                }
                let view = terminal.read(cx);
                if self.in_alt || self.scene == Scene::Alt {
                    // A full-screen program would act on the input; show it instead.
                    let (_, rows) = view.size();
                    let line = format!(
                        "\x1b[{};3H\x1b[K\x1b[33mВвод: {}\x1b[0m",
                        rows.saturating_sub(2),
                        printable(bytes)
                    );
                    view.write(line.as_bytes());
                    return;
                }
                // Echo like a line-editing shell would.
                let mut echo = String::new();
                for chunk in bytes.utf8_chunks() {
                    for c in chunk.valid().chars() {
                        match c {
                            '\r' => echo.push_str(&format!("\r\n{PROMPT}")),
                            '\x7f' | '\x08' => echo.push_str("\x08 \x08"),
                            c if c.is_control() => {
                                echo.push_str(&format!(
                                    "\x1b[2;36m{}\x1b[0m",
                                    printable(c.to_string().as_bytes())
                                ));
                            }
                            c => echo.push(c),
                        }
                    }
                }
                view.write(echo.as_bytes());
            }
            TerminalEvent::Resized {
                cols,
                rows,
                pixel_width,
                pixel_height,
            } => {
                println!("размер: {cols}x{rows} ({pixel_width}x{pixel_height} пикс.)");
                self.cell = (
                    *pixel_width as f32 / *cols as f32,
                    *pixel_height as f32 / *rows as f32,
                );
                if self.scene == Scene::Alt || self.in_alt {
                    terminal
                        .read(cx)
                        .write(alt_scene(*cols as usize, *rows as usize).as_bytes());
                }
            }
            TerminalEvent::TitleChanged(title) => {
                println!("заголовок: {title:?}");
            }
            TerminalEvent::Bell => println!("звонок"),
            TerminalEvent::CommandDone { .. } => {}
            TerminalEvent::OpenUrl(url) => {
                if self.selftest {
                    self.log.push(format!("<открыть {url}>"));
                    return;
                }
                terminal
                    .read(cx)
                    .write(note(format!("открыть ссылку: {url}")).as_bytes());
            }
            TerminalEvent::ClipboardWrite(text) => {
                let text = format!(
                    "программа просит записать в буфер обмена {} симв.",
                    text.chars().count()
                );
                terminal.read(cx).write(note(text).as_bytes());
            }
            TerminalEvent::Menu(_) => {}
            TerminalEvent::PasteConfirm { text, lines } => {
                // A real window asks the user; the demo agrees at once.
                if self.selftest {
                    self.log
                        .push(format!("<подтвердить вставку {lines} строк>"));
                } else {
                    terminal.read(cx).write(
                        note(format!("вставка {lines} строк: нужно подтверждение")).as_bytes(),
                    );
                }
                let text = text.clone();
                terminal.update(cx, |view, cx| view.paste_confirmed(&text, cx));
            }
        }
    }
}

/// Keystrokes for the self-test, as Windows would report them.
fn selftest_cases() -> Vec<(&'static str, Keystroke)> {
    let key = |source: &'static str| Keystroke::parse(source).unwrap();
    let cyrillic = |letter: &str| Keystroke {
        modifiers: Modifiers {
            control: true,
            ..Default::default()
        },
        key: letter.to_string(),
        key_char: None,
    };
    let typed = |text: &str| Keystroke {
        modifiers: Modifiers::default(),
        key: text.to_lowercase(),
        key_char: Some(text.to_string()),
    };
    vec![
        ("a", typed("a")),
        ("ж (русская раскладка)", typed("ж")),
        ("tab", key("tab")),
        ("shift-tab", key("shift-tab")),
        ("enter", key("enter")),
        ("escape", key("escape")),
        ("backspace", key("backspace")),
        ("ctrl-c", key("ctrl-c")),
        ("ctrl-с (кириллица)", cyrillic("с")),
        ("ctrl-insert (копирование)", key("ctrl-insert")),
        ("ctrl-d", key("ctrl-d")),
        ("up", key("up")),
        ("ctrl-right", key("ctrl-right")),
        ("home", key("home")),
        ("f5", key("f5")),
        ("shift-f1", key("shift-f1")),
        ("alt-b", key("alt-b")),
        ("delete", key("delete")),
        ("pageup", key("pageup")),
    ]
}

impl Render for Demo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.terminal.clone())
    }
}

fn bench_text(megabytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(megabytes << 20);
    let mut i = 0u64;
    while out.len() < megabytes << 20 {
        i += 1;
        let color = 31 + i % 6;
        out.extend_from_slice(
            format!(
                "{i:08} \x1b[{color}mINFO\x1b[0m обработан запрос GET /api/v1/items/{} за {} мс, ответ 200 OK, {} байт\r\n",
                i * 31 % 9973,
                i % 480,
                i * 17 % 65536
            )
            .as_bytes(),
        );
    }
    out.truncate(megabytes << 20);
    out
}

/// Feeds 10 MB in network-sized pieces and reports how long the terminal needs and
/// how responsive the main thread stays meanwhile.
fn run_bench(terminal: Entity<TerminalView>, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(1500)).await;
        let data = bench_text(10);
        let total = data.len();
        let (writer, frames_before) = terminal.read_with(cx, |view, _| (view.writer(), view.stats().frames));
        let started = Instant::now();
        // Feed from another thread in SSH-packet-sized pieces, as fast as it will go.
        std::thread::spawn({
            let writer = writer.clone();
            move || {
                for chunk in data.chunks(32 * 1024) {
                    writer.write(chunk);
                }
            }
        });
        let mut longest_stall = Duration::ZERO;
        let mut last = Instant::now();
        let mut peak_pending = 0;
        loop {
            cx.background_executor().timer(Duration::from_millis(2)).await;
            let now = Instant::now();
            longest_stall = longest_stall.max(now - last);
            last = now;
            let stats = terminal.read_with(cx, |view, _| view.stats());
            peak_pending = peak_pending.max(stats.bytes_pending);
            if stats.bytes_parsed as usize >= total && stats.bytes_pending == 0 {
                let elapsed = started.elapsed();
                println!(
                    "10 МБ: {:.2} с ({:.1} МБ/с), кадров за это время: {}, самая долгая пауза главного потока: {} мс, пик очереди: {:.1} МБ",
                    elapsed.as_secs_f64(),
                    total as f64 / 1048576. / elapsed.as_secs_f64(),
                    stats.frames - frames_before,
                    longest_stall.as_millis(),
                    peak_pending as f64 / 1048576.,
                );
                break;
            }
        }
        cx.background_executor().timer(Duration::from_millis(300)).await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn main() {
    let options = options();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            boxfish_terminal::init(cx);
            let context = Some(boxfish_terminal::KEY_CONTEXT);
            cx.bind_keys([
                KeyBinding::new("ctrl-shift-c", boxfish_terminal::CopySelection, context),
                KeyBinding::new("ctrl-shift-v", boxfish_terminal::PasteClipboard, context),
                KeyBinding::new("ctrl-shift-a", boxfish_terminal::SelectAll, context),
            ]);
            let bounds = Bounds::new(point(px(80.), px(60.)), size(px(1040.), px(720.)));
            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Boxfish Terminal: демо".into()),
                    ..Default::default()
                }),
                focus: options.activate,
                ..Default::default()
            };
            let (selftest, bench) = (options.selftest, options.bench);
            let opened = gpui_kit::open_window(window_options, cx, move |window, cx| {
                cx.new(|cx| Demo::new(&options, window, cx))
            });
            cx.spawn(async move |cx| {
                let Ok((window, demo)) = opened.await else {
                    return;
                };
                if bench {
                    let terminal = demo.read_with(cx, |demo, _| demo.terminal.clone());
                    cx.update(|cx| run_bench(terminal, cx));
                }
                if selftest {
                    // Keystrokes go through the window's normal dispatch, bindings included.
                    cx.background_executor()
                        .timer(Duration::from_millis(800))
                        .await;
                    println!("--- самопроверка клавиш ---");
                    for (name, keystroke) in selftest_cases() {
                        let _ = window
                            .update(cx, |_, window, cx| window.dispatch_keystroke(keystroke, cx));
                        let got = demo.update(cx, |demo, _| std::mem::take(&mut demo.log).join(""));
                        println!("{name:<40} -> {got:?}");
                    }
                    println!("--- самопроверка мыши, вставки и поиска ---");
                    let terminal = demo.read_with(cx, |demo, _| demo.terminal.clone());
                    let (cw, ch) = demo.read_with(cx, |demo, _| demo.cell);
                    let at = move |col: usize, row: usize| {
                        point(
                            px(6. + (col as f32 + 0.5) * cw),
                            px(6. + (row as f32 + 0.5) * ch),
                        )
                    };
                    let none = Modifiers::default();
                    let shift = Modifiers {
                        shift: true,
                        ..none
                    };
                    let control = Modifiers {
                        control: true,
                        ..none
                    };
                    let send = |cx: &mut gpui_kit::AsyncApp, event: PlatformInput| {
                        let _ = window.update(cx, |_, window, cx| window.dispatch_event(event, cx));
                    };
                    let down = |cx: &mut gpui_kit::AsyncApp, col, row, clicks, modifiers| {
                        send(
                            cx,
                            PlatformInput::MouseDown(MouseDownEvent {
                                button: MouseButton::Left,
                                position: at(col, row),
                                modifiers,
                                click_count: clicks,
                                first_mouse: false,
                            }),
                        );
                    };
                    let drag = |cx: &mut gpui_kit::AsyncApp, col, row, modifiers| {
                        send(
                            cx,
                            PlatformInput::MouseMove(MouseMoveEvent {
                                position: at(col, row),
                                pressed_button: Some(MouseButton::Left),
                                modifiers,
                            }),
                        );
                    };
                    let up = |cx: &mut gpui_kit::AsyncApp, col, row, clicks, modifiers| {
                        send(
                            cx,
                            PlatformInput::MouseUp(MouseUpEvent {
                                button: MouseButton::Left,
                                position: at(col, row),
                                modifiers,
                                click_count: clicks,
                            }),
                        );
                    };
                    let wheel = |cx: &mut gpui_kit::AsyncApp, col, row, notches: f32, modifiers| {
                        send(
                            cx,
                            PlatformInput::Scroll(ScrollEvent {
                                position: at(col, row),
                                delta: ScrollDelta::Lines(point(0., notches)),
                                modifiers,
                                ..Default::default()
                            }),
                        );
                    };
                    let log = |cx: &mut gpui_kit::AsyncApp| {
                        demo.update(cx, |demo, _| std::mem::take(&mut demo.log).join(" "))
                    };
                    let selection = |cx: &mut gpui_kit::AsyncApp| {
                        terminal.read_with(cx, |view, _| view.selection_text())
                    };
                    let executor = cx.background_executor().clone();
                    let pause = |ms: u64| executor.timer(Duration::from_millis(ms));

                    down(cx, 0, 0, 1, none);
                    drag(cx, 15, 0, none);
                    up(cx, 15, 0, 1, none);
                    println!("{:<40} -> {:?}", "протяжка по первой строке", selection(cx));
                    down(cx, 3, 0, 2, none);
                    up(cx, 3, 0, 2, none);
                    println!("{:<40} -> {:?}", "двойной щелчок", selection(cx));
                    down(cx, 3, 0, 3, none);
                    up(cx, 3, 0, 3, none);
                    println!("{:<40} -> {:?}", "тройной щелчок", selection(cx));

                    let screen = terminal.read_with(cx, |view, _| view.screen_text());
                    let link_row = screen
                        .lines()
                        .position(|line| line.contains("https://"))
                        .unwrap_or(0);
                    down(cx, 20, link_row, 1, control);
                    up(cx, 20, link_row, 1, control);
                    println!("{:<40} -> {:?}", "Ctrl+щелчок по ссылке", log(cx));
                    down(cx, 3, link_row, 1, control);
                    up(cx, 3, link_row, 1, control);
                    println!("{:<40} -> {:?}", "Ctrl+щелчок мимо ссылки", log(cx));

                    terminal.read_with(cx, |view, _| view.write(scroll_scene().as_bytes()));
                    pause(300).await;
                    wheel(cx, 10, 10, 1., none);
                    let offset = terminal.read_with(cx, |view, _| {
                        view.with_terminal(|term| term.display_offset())
                    });
                    println!(
                        "{:<40} -> {offset} строк назад",
                        "колесо вверх на одно деление"
                    );
                    wheel(cx, 10, 10, -1., none);
                    let offset = terminal.read_with(cx, |view, _| {
                        view.with_terminal(|term| term.display_offset())
                    });
                    println!(
                        "{:<40} -> {offset} строк назад",
                        "колесо вниз на одно деление"
                    );
                    let status = terminal.update(cx, |view, cx| view.set_search("error", cx));
                    let previous = terminal.update(cx, |view, cx| view.search_prev(cx));
                    println!(
                        "{:<40} -> {status:?}, затем {previous:?}",
                        "поиск «error» и шаг назад"
                    );
                    terminal.update(cx, |view, cx| view.clear_search(cx));

                    terminal.update(cx, |view, cx| view.paste_text("ls\npwd\n", cx));
                    println!(
                        "{:<40} -> {:?}",
                        "вставка двух строк без bracketed paste",
                        log(cx)
                    );
                    terminal.read_with(cx, |view, _| view.write(b"\x1b[?2004h"));
                    pause(200).await;
                    terminal.update(cx, |view, cx| view.paste_text("ls\npwd\n", cx));
                    println!("{:<40} -> {:?}", "то же с bracketed paste", log(cx));

                    demo.update(cx, |demo, cx| demo.enter_alt(cx));
                    pause(300).await;
                    log(cx);
                    down(cx, 4, 4, 1, none);
                    drag(cx, 6, 4, none);
                    up(cx, 6, 4, 1, none);
                    println!(
                        "{:<40} -> {:?}",
                        "альт. экран: нажатие, протяжка, отпуск.",
                        log(cx)
                    );
                    wheel(cx, 4, 4, 1., none);
                    println!("{:<40} -> {:?}", "альт. экран: колесо вверх", log(cx));
                    down(cx, 2, 2, 1, shift);
                    drag(cx, 12, 2, shift);
                    up(cx, 12, 2, 1, shift);
                    println!(
                        "{:<40} -> ввод {:?}, выделено {:?}",
                        "альт. экран: протяжка с Shift",
                        log(cx),
                        selection(cx)
                    );
                    terminal.read_with(cx, |view, _| {
                        view.write(b"\x1b[?1000l\x1b[?1002l\x1b[?1006l")
                    });
                    pause(200).await;
                    wheel(cx, 4, 4, 1., none);
                    println!(
                        "{:<40} -> {:?}",
                        "альт. экран без мыши: колесо вверх",
                        log(cx)
                    );

                    // Nothing changes on screen now, so nothing may be painted.
                    pause(300).await;
                    let before = terminal.read_with(cx, |view, _| view.stats().frames);
                    pause(1500).await;
                    let after = terminal.read_with(cx, |view, _| view.stats().frames);
                    println!("{:<40} -> {}", "кадров за 1,5 с простоя", after - before);
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
