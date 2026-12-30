//! The emulator without any UI: bytes in, a frame to paint and events out.

use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as AlacEvent, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, CursorStyle, NamedColor, Processor};
use gpui_kit::Rgba;

use crate::blocks::{Block, Blocks, Part, is_tag, tag_of};
use crate::boxdraw;
use crate::theme::{TerminalTheme, mix, to_rgb};

/// Lines kept above the screen.
pub const SCROLLBACK_LINES: usize = 10_000;
/// Search stops counting here; nobody steps through more.
const MAX_MATCHES: usize = 10_000;
const URL_REGEX: &str =
    "(https?://|ftp://|mailto:)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>\"\\s{-}\\^⟨⟩`]+";
const URL_SCHEMES: [&str; 4] = ["http://", "https://", "ftp://", "mailto:"];

/// Something the emulator wants the outside to know or do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    /// Bytes for the server: replies to the program's queries.
    Reply(Vec<u8>),
    /// Window title set by the program, or `None` to restore the default.
    Title(Option<String>),
    Bell,
    /// The program asks to put text on the clipboard (OSC 52).
    ClipboardStore(String),
    /// The cursor started or stopped blinking.
    CursorBlinkChanged,
    /// A command of a shell that marks them has ended.
    CommandDone {
        id: u64,
        code: Option<i32>,
        took: Duration,
    },
}

#[derive(Clone)]
struct Proxy(Arc<Mutex<Vec<AlacEvent>>>);

impl EventListener for Proxy {
    fn send_event(&self, event: AlacEvent) {
        match event {
            // Not interesting; the view repaints after every batch anyway.
            AlacEvent::Wakeup | AlacEvent::MouseCursorDirty => {}
            event => self.0.lock().unwrap().push(event),
        }
    }
}

struct Dims {
    cols: usize,
    rows: usize,
}

impl Dimensions for Dims {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Kind of selection a click starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    /// Character by character (drag).
    Simple,
    /// Whole words (double click).
    Word,
    /// Whole lines (triple click).
    Line,
    /// Rectangle (Alt+drag).
    Block,
}

/// Position in the list of search matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStatus {
    /// One-based number of the current match, if there is one.
    pub current: Option<usize>,
    pub total: usize,
}

/// A link under the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    pub(crate) range: Match,
}

struct Search {
    regex: RegexSearch,
    matches: Vec<Match>,
    active: Option<Match>,
    /// Output arrived since `matches` was computed.
    stale: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextStyle {
    pub fg: Rgba,
    pub bold: bool,
    pub italic: bool,
    pub underline: Underline,
    pub underline_color: Rgba,
    pub strike: bool,
}

/// Cells of one style on one row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextRun {
    pub row: usize,
    pub col: usize,
    /// Width in cells.
    pub cells: usize,
    pub text: String,
    pub style: TextStyle,
    /// A single double-width character; it is not forced onto the cell grid.
    pub wide: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BgRect {
    pub row: usize,
    pub col: usize,
    pub cells: usize,
    pub color: Rgba,
}

/// A character drawn as geometry so that neighbours join without gaps.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BoxGlyph {
    pub row: usize,
    pub col: usize,
    pub ch: char,
    pub fg: Rgba,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrameCursor {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    pub wide: bool,
    /// Character under the cursor, redrawn on top of a block cursor.
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub blinking: bool,
}

/// Everything needed to paint the visible part of the terminal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frame {
    pub cols: usize,
    pub rows: usize,
    pub display_offset: usize,
    pub history: usize,
    pub backgrounds: Vec<BgRect>,
    pub texts: Vec<TextRun>,
    pub boxes: Vec<BoxGlyph>,
    pub cursor: Option<FrameCursor>,
    /// Default background, which the program may have redefined.
    pub background: Rgba,
    pub mode: TermMode,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            cols: 0,
            rows: 0,
            display_offset: 0,
            history: 0,
            backgrounds: Vec::new(),
            texts: Vec::new(),
            boxes: Vec::new(),
            cursor: None,
            background: Rgba::default(),
            mode: TermMode::empty(),
        }
    }
}

const MARK_SELECTED: u8 = 1;
const MARK_MATCH: u8 = 2;
const MARK_ACTIVE: u8 = 4;
const MARK_LINK: u8 = 8;

/// Terminal emulator state. Feed it server output with [`Terminal::advance`].
pub struct Terminal {
    term: Term<Proxy>,
    parser: Processor,
    events: Arc<Mutex<Vec<AlacEvent>>>,
    theme: TerminalTheme,
    search: Option<Search>,
    url_regex: Option<RegexSearch>,
    cell_px: (u16, u16),
    blocks: Blocks,
}

fn emulator_config(scrollback: usize, cursor: CursorStyle) -> Config {
    Config {
        scrolling_history: scrollback,
        default_cursor_style: cursor,
        // The server may write the clipboard (through an event) but never read it.
        osc52: Osc52::OnlyCopy,
        ..Config::default()
    }
}

impl Terminal {
    pub fn new(cols: usize, rows: usize, theme: TerminalTheme) -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let config = emulator_config(SCROLLBACK_LINES, CursorStyle::default());
        let dims = Dims {
            cols: cols.max(2),
            rows: rows.max(1),
        };
        Self {
            term: Term::new(config, &dims, Proxy(events.clone())),
            parser: Processor::new(),
            events,
            theme,
            search: None,
            url_regex: None,
            cell_px: (8, 16),
            blocks: Blocks::default(),
        }
    }

    /// Changes how much history is kept and the cursor that is shown until a program
    /// asks for its own. A shorter history drops the oldest lines at once.
    pub fn set_options(&mut self, scrollback: usize, shape: CursorShape, blinking: bool) {
        let cursor = CursorStyle { shape, blinking };
        // The emulator announces its title again here; nobody asked for that.
        let before = self.events.lock().unwrap().len();
        self.term.set_options(emulator_config(scrollback, cursor));
        self.events.lock().unwrap().truncate(before);
        // It may start in the lines that are gone now.
        self.clear_selection();
        if let Some(search) = &mut self.search {
            search.stale = true;
        }
    }

    /// Feeds output of the remote program.
    pub fn advance(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            let (taken, mark) = self.blocks.next(rest);
            self.parser.advance(&mut self.term, &rest[..taken]);
            rest = &rest[taken..];
            // Old versions of bash tell of a start after an empty line too.
            if let Some(mark) = mark
                && (mark != b"C" || self.has_typed())
                && let Some(tag) = self.blocks.mark(&mark)
            {
                self.parser.advance(&mut self.term, tag.as_bytes());
            }
        }
        if let Some(search) = &mut self.search {
            search.stale = true;
        }
    }

    /// When a synchronized update (DECSET 2026) the program never closed must be shown anyway.
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// Shows a synchronized update whose deadline passed.
    pub fn flush_expired_sync(&mut self) -> bool {
        match self.sync_deadline() {
            Some(deadline) if deadline <= Instant::now() => {
                self.parser.stop_sync(&mut self.term);
                true
            }
            _ => false,
        }
    }

    /// Events collected since the last call.
    pub fn take_events(&mut self) -> Vec<TermEvent> {
        let raw = std::mem::take(&mut *self.events.lock().unwrap());
        let mut out = Vec::with_capacity(raw.len());
        for (id, code, took) in self.blocks.ended.drain(..) {
            out.push(TermEvent::CommandDone { id, code, took });
        }
        for event in raw {
            match event {
                AlacEvent::PtyWrite(text) => out.push(TermEvent::Reply(text.into_bytes())),
                AlacEvent::Title(title) => out.push(TermEvent::Title(Some(title))),
                AlacEvent::ResetTitle => out.push(TermEvent::Title(None)),
                AlacEvent::Bell => out.push(TermEvent::Bell),
                AlacEvent::ClipboardStore(_, text) => out.push(TermEvent::ClipboardStore(text)),
                AlacEvent::ColorRequest(index, format) => {
                    let color = self.theme.resolve_index(index, self.term.colors());
                    out.push(TermEvent::Reply(format(to_rgb(color)).into_bytes()));
                }
                AlacEvent::TextAreaSizeRequest(format) => {
                    let size = WindowSize {
                        num_lines: self.term.screen_lines() as u16,
                        num_cols: self.term.columns() as u16,
                        cell_width: self.cell_px.0,
                        cell_height: self.cell_px.1,
                    };
                    out.push(TermEvent::Reply(format(size).into_bytes()));
                }
                AlacEvent::CursorBlinkingChange => out.push(TermEvent::CursorBlinkChanged),
                // Reading the clipboard is never allowed, so the request gets no answer.
                AlacEvent::ClipboardLoad(..) => {}
                _ => {}
            }
        }
        out
    }

    /// Resizes the grid. Returns whether the size changed.
    pub fn resize(&mut self, cols: usize, rows: usize) -> bool {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if (cols, rows) == self.size() {
            return false;
        }
        self.term.resize(Dims { cols, rows });
        if let Some(search) = &mut self.search {
            search.stale = true;
            search.active = None;
        }
        true
    }

    /// Cell size in pixels, reported to programs that ask for it.
    pub fn set_cell_pixels(&mut self, width: u16, height: u16) {
        self.cell_px = (width, height);
    }

    /// Columns and rows.
    pub fn size(&self) -> (usize, usize) {
        (self.term.columns(), self.term.screen_lines())
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        self.theme = theme;
    }

    pub fn set_focused(&mut self, focused: bool) {
        self.term.is_focused = focused;
    }

    // ----- scrolling -----

    /// Lines scrolled back from the bottom.
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }

    /// Scrolls by lines; positive goes back in history.
    pub fn scroll_lines(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_page_up(&mut self) {
        self.term.scroll_display(Scroll::PageUp);
    }

    pub fn scroll_page_down(&mut self) {
        self.term.scroll_display(Scroll::PageDown);
    }

    pub fn scroll_to_top(&mut self) {
        self.term.scroll_display(Scroll::Top);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    pub fn set_display_offset(&mut self, offset: usize) {
        let delta = offset.min(self.history_size()) as i32 - self.display_offset() as i32;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }

    // ----- selection -----

    fn grid_point(&self, col: usize, row: usize) -> Point {
        let (cols, rows) = self.size();
        Point::new(
            Line(row.min(rows - 1) as i32 - self.display_offset() as i32),
            Column(col.min(cols - 1)),
        )
    }

    /// Starts a selection at a viewport cell. `right_half` tells which half of the cell was hit.
    pub fn start_selection(
        &mut self,
        kind: SelectionKind,
        col: usize,
        row: usize,
        right_half: bool,
    ) {
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
            SelectionKind::Block => SelectionType::Block,
        };
        let point = self.grid_point(col, row);
        self.term.selection = Some(Selection::new(ty, point, side(right_half)));
    }

    pub fn update_selection(&mut self, col: usize, row: usize, right_half: bool) {
        let point = self.grid_point(col, row);
        if let Some(selection) = &mut self.term.selection {
            selection.update(point, side(right_half));
        }
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    pub fn select_all(&mut self) {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// Selected text, if the selection is not empty.
    pub fn selection_text(&self) -> Option<String> {
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    /// First and last row of the selection, counted from the top of the view (so
    /// they may lie outside of it), and the column it ends in.
    pub fn selection_rows(&self) -> Option<(i32, i32, usize)> {
        let range = self.term.selection.as_ref()?.to_range(&self.term)?;
        let offset = self.display_offset() as i32;
        Some((
            range.start.line.0 + offset,
            range.end.line.0 + offset,
            range.end.column.0,
        ))
    }

    pub fn has_selection(&self) -> bool {
        self.term.selection.as_ref().is_some_and(|s| !s.is_empty())
    }

    // ----- search -----

    /// Starts a search for literal text (case-insensitive unless the query has capitals)
    /// and jumps to the match closest to the bottom of the view.
    pub fn set_search(&mut self, query: &str) -> SearchStatus {
        self.set_search_pattern(&escape_regex(query), query.is_empty())
    }

    /// Like [`Terminal::set_search`], with a regular expression.
    pub fn set_search_regex(&mut self, pattern: &str) -> SearchStatus {
        self.set_search_pattern(pattern, pattern.is_empty())
    }

    fn set_search_pattern(&mut self, pattern: &str, empty: bool) -> SearchStatus {
        self.search = None;
        if empty {
            return SearchStatus::default();
        }
        let Ok(regex) = RegexSearch::new(pattern) else {
            return SearchStatus::default();
        };
        self.search = Some(Search {
            regex,
            matches: Vec::new(),
            active: None,
            stale: true,
        });
        self.refresh_matches();
        // Start from the newest output on screen and go back.
        let bottom = Point::new(
            Line(self.term.screen_lines() as i32 - 1 - self.display_offset() as i32),
            self.term.last_column(),
        );
        let search = self.search.as_mut().unwrap();
        let index = match search.matches.iter().rposition(|m| *m.start() <= bottom) {
            Some(i) => Some(i),
            None if search.matches.is_empty() => None,
            None => Some(0),
        };
        self.activate_match(index)
    }

    pub fn clear_search(&mut self) {
        self.search = None;
    }

    pub fn has_search(&self) -> bool {
        self.search.is_some()
    }

    /// Moves to the next match (towards newer output) or the previous one, wrapping around.
    pub fn search_step(&mut self, forward: bool) -> SearchStatus {
        self.refresh_matches();
        let top = Point::new(Line(-(self.display_offset() as i32)), Column(0));
        let Some(search) = &self.search else {
            return SearchStatus::default();
        };
        let total = search.matches.len();
        if total == 0 {
            return self.activate_match(None);
        }
        let current = search
            .active
            .as_ref()
            .and_then(|active| search.matches.iter().position(|m| m == active));
        let index = match (current, forward) {
            (Some(i), true) => (i + 1) % total,
            (Some(i), false) => (i + total - 1) % total,
            (None, true) => search
                .matches
                .iter()
                .position(|m| *m.start() >= top)
                .unwrap_or(0),
            (None, false) => search
                .matches
                .iter()
                .rposition(|m| *m.start() < top)
                .unwrap_or(total - 1),
        };
        self.activate_match(Some(index))
    }

    pub fn search_status(&mut self) -> SearchStatus {
        self.refresh_matches();
        let Some(search) = &self.search else {
            return SearchStatus::default();
        };
        let current = search
            .active
            .as_ref()
            .and_then(|active| search.matches.iter().position(|m| m == active));
        SearchStatus {
            current: current.map(|i| i + 1),
            total: search.matches.len(),
        }
    }

    fn activate_match(&mut self, index: Option<usize>) -> SearchStatus {
        let Some(search) = &mut self.search else {
            return SearchStatus::default();
        };
        let total = search.matches.len();
        search.active = index.and_then(|i| search.matches.get(i).cloned());
        if let Some(active) = search.active.clone() {
            // Keep a little context around the match where possible.
            let rows = self.term.screen_lines() as i32;
            let line = active.start().line.0;
            let offset = self.display_offset() as i32;
            if line < -offset || line >= rows - offset {
                let target = (-(line - rows / 2)).clamp(0, self.history_size() as i32);
                self.set_display_offset(target as usize);
            }
            self.term.scroll_to_point(*active.start());
        }
        SearchStatus {
            current: index.map(|i| i + 1),
            total,
        }
    }

    /// Recomputes the match list after new output.
    fn refresh_matches(&mut self) {
        let Some(search) = &mut self.search else {
            return;
        };
        if !search.stale {
            return;
        }
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        search.matches =
            RegexIter::new(start, end, Direction::Right, &self.term, &mut search.regex)
                .take(MAX_MATCHES)
                .collect();
        if let Some(active) = &search.active
            && !search.matches.contains(active)
        {
            search.active = None;
        }
        search.stale = false;
    }

    /// Matches inside the viewport, found fresh so they are right even while output flows.
    fn visible_matches(&mut self) -> (Vec<Match>, Option<Match>) {
        let offset = self.display_offset() as i32;
        let start = Point::new(Line(-offset), Column(0));
        let end = Point::new(
            Line(self.term.screen_lines() as i32 - 1 - offset),
            self.term.last_column(),
        );
        let Some(search) = &mut self.search else {
            return (Vec::new(), None);
        };
        let matches: Vec<Match> =
            RegexIter::new(start, end, Direction::Right, &self.term, &mut search.regex)
                .take(MAX_MATCHES)
                .collect();
        // The grid scrolls under a stored match; keep it only while it still matches.
        if search.stale
            && let Some(active) = &search.active
            && active.start().line.0 >= -offset
            && active.end().line.0 < self.term.screen_lines() as i32 - offset
            && !matches.contains(active)
        {
            search.active = None;
        }
        (matches, search.active.clone())
    }

    // ----- commands -----

    /// The command a line belongs to by its own cells: the last one tagged.
    fn line_tag(&self, line: Line, cols: usize) -> Option<u64> {
        let row = &self.term.grid()[line];
        (0..cols)
            .rev()
            .find_map(|col| tag_of(&row[Column(col)]))
            .map(|tag| tag.0)
    }

    /// Whether there is a command after the prompt above the cursor.
    fn has_typed(&self) -> bool {
        /// Lines of a command looked through.
        const LINES: i32 = 200;
        let id = self.blocks.current();
        let grid = self.term.grid();
        let last = grid.cursor.point.line.0;
        let first = self.term.topmost_line().0.max(last - LINES);
        (first..=last).rev().any(|line| {
            let row = &grid[Line(line)];
            (0..self.term.columns()).any(|col| {
                let cell = &row[Column(col)];
                cell.c != ' ' && tag_of(cell) == Some((id, Part::Command))
            })
        })
    }

    /// The commands in view, top to bottom, when the shell marks them.
    pub fn blocks(&self) -> Vec<Block> {
        /// Lines looked through above the view for the command they belong to.
        const ABOVE: i32 = 20_000;
        if !self.blocks.any() || self.mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        let (cols, rows) = self.size();
        let top = -(self.display_offset() as i32);
        let first = self.term.topmost_line().0.max(top - ABOVE);
        // A prompt nearly always starts its line, so one cell is enough there.
        let mut owner = (first..top)
            .rev()
            .find_map(|line| self.line_tag(Line(line), 1));
        let cursor = self.term.grid().cursor.point.line.0;
        let mut found: Vec<Block> = Vec::new();
        for row in 0..rows {
            let line = top + row as i32;
            if line > cursor {
                break;
            }
            let tagged = self.line_tag(Line(line), cols);
            owner = tagged.or(owner);
            let Some((id, state)) = owner.and_then(|id| Some((id, self.blocks.state(id)?))) else {
                continue;
            };
            let head = tagged.and_then(|_| {
                let cells = &self.term.grid()[Line(line)];
                let typed = |col: &usize| {
                    let cell = &cells[Column(*col)];
                    cell.c != ' ' && tag_of(cell) == Some((id, Part::Command))
                };
                (0..cols).rev().find(typed).map(|col| (row, col + 1))
            });
            match found.last_mut().filter(|block| block.id == id) {
                Some(block) => {
                    block.rows.1 = row;
                    block.head = head.or(block.head);
                }
                None => found.push(Block {
                    id,
                    rows: (row, row),
                    head,
                    state,
                }),
            }
        }
        found
    }

    /// Whether the shell waits for a command.
    pub fn at_prompt(&self) -> bool {
        self.blocks.at_prompt()
    }

    /// The folder the shell was in at its last prompt, when it tells that.
    pub fn folder(&self) -> Option<&str> {
        self.blocks.folder.as_deref()
    }

    /// The lines in view whose text has this colour of the palette: their first
    /// and last rows. A wrapped line is one line.
    pub fn colored_lines(&self, color: NamedColor) -> Vec<(usize, usize)> {
        let grid = self.term.grid();
        let (cols, rows) = self.size();
        let top = -(self.display_offset() as i32);
        let first = self.term.topmost_line().0;
        let wraps = |line: i32| {
            line >= first
                && grid[Line(line)][Column(cols - 1)]
                    .flags
                    .contains(Flags::WRAPLINE)
        };
        let mut found: Vec<(usize, usize)> = Vec::new();
        for row in 0..rows {
            let line = top + row as i32;
            let cell = &grid[Line(line)][Column(0)];
            if cell.fg != Color::Named(color) {
                continue;
            }
            match found.last_mut().filter(|_| row > 0 && wraps(line - 1)) {
                Some(last) => last.1 = row,
                None => found.push((row, row)),
            }
        }
        found
    }

    /// The command as it was typed and what it printed.
    pub fn block_text(&self, id: u64) -> Option<(String, String)> {
        let grid = self.term.grid();
        let cols = self.term.columns();
        let (first, last) = (self.term.topmost_line().0, self.term.bottommost_line().0);
        let mut command = String::new();
        // The last line of the command, and the first cell of the next prompt.
        let mut head = None;
        let mut end = Point::new(self.term.bottommost_line(), self.term.last_column());
        for line in (first..=last).rev() {
            let row = &grid[Line(line)];
            let mut typed = String::new();
            let mut mine = false;
            let mut other = None;
            for col in 0..cols {
                let cell = &row[Column(col)];
                match tag_of(cell) {
                    Some((tag, part)) if tag == id => {
                        mine = true;
                        if part == Part::Command
                            && !cell.flags.intersects(
                                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
                            )
                        {
                            typed.push(cell.c);
                            typed.extend(cell.zerowidth().unwrap_or_default());
                        }
                    }
                    Some(_) if other.is_none() => other = Some(col),
                    _ => {}
                }
            }
            if mine {
                let wrapped = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
                if head.is_none() {
                    head = Some(line);
                    command = typed.trim_end().to_string();
                } else {
                    let line = if wrapped { &typed } else { typed.trim_end() };
                    let joint = if wrapped { "" } else { "\n" };
                    command = format!("{line}{joint}{command}");
                }
            } else if head.is_some() {
                break;
            } else if let Some(col) = other {
                end = match col {
                    0 => Point::new(Line(line - 1), self.term.last_column()),
                    col => Point::new(Line(line), Column(col - 1)),
                };
            }
        }
        let start = Point::new(Line(head? + 1), Column(0));
        let output = match start <= end {
            true => self.term.bounds_to_string(start, end),
            false => String::new(),
        };
        let command = command.trim_matches('\n').trim_end().to_string();
        Some((command, output.trim_end().to_string()))
    }

    // ----- links -----

    /// The link at a viewport cell: an OSC 8 hyperlink or a URL in the text.
    pub fn link_at(&mut self, col: usize, row: usize) -> Option<Link> {
        let (cols, rows) = self.size();
        if col >= cols || row >= rows {
            return None;
        }
        let point = self.grid_point(col, row);
        let grid = self.term.grid();

        if let Some(link) = grid[point].hyperlink().filter(|link| !is_tag(link)) {
            let uri = link.uri().to_string();
            if !URL_SCHEMES.iter().any(|s| uri.starts_with(s)) {
                return None;
            }
            let same = |c: usize| {
                grid[Point::new(point.line, Column(c))]
                    .hyperlink()
                    .is_some_and(|other| other == link)
            };
            let mut start = point.column.0;
            while start > 0 && same(start - 1) {
                start -= 1;
            }
            let mut end = point.column.0;
            while end + 1 < cols && same(end + 1) {
                end += 1;
            }
            return Some(Link {
                url: uri,
                range: Point::new(point.line, Column(start))..=Point::new(point.line, Column(end)),
            });
        }

        if self.url_regex.is_none() {
            self.url_regex = RegexSearch::new(URL_REGEX).ok();
        }
        let regex = self.url_regex.as_mut()?;
        let line_start = self.term.line_search_left(point);
        let line_end = self.term.line_search_right(point);
        let found = RegexIter::new(line_start, line_end, Direction::Right, &self.term, regex)
            .find(|m| m.contains(&point))?;

        let text = self.term.bounds_to_string(*found.start(), *found.end());
        let url = trim_url(&text);
        let trimmed = text.chars().count() - url.chars().count();
        let end = found.end().sub(&self.term, Boundary::Grid, trimmed);
        if point > end || url.is_empty() {
            return None;
        }
        Some(Link {
            url: url.to_string(),
            range: *found.start()..=end,
        })
    }

    // ----- painting -----

    /// Text of the visible screen, lines joined with `\n` (for tests and diagnostics).
    pub fn screen_text(&self) -> String {
        let offset = self.display_offset() as i32;
        let start = Point::new(Line(-offset), Column(0));
        let end = Point::new(
            Line(self.term.screen_lines() as i32 - 1 - offset),
            self.term.last_column(),
        );
        self.term.bounds_to_string(start, end)
    }

    /// Cursor position on the viewport as (column, row), if it is on screen.
    pub fn cursor_cell(&self) -> Option<(usize, usize)> {
        let point = self.term.grid().cursor.point;
        let row = point.line.0 + self.display_offset() as i32;
        (row >= 0 && row < self.term.screen_lines() as i32)
            .then_some((point.column.0, row as usize))
    }

    pub(crate) fn frame(&mut self, focused: bool, hovered_link: Option<&Link>) -> Frame {
        let (cols, rows) = self.size();
        let offset = self.display_offset();
        let (matches, active) = self.visible_matches();

        let mut marks = vec![0u8; cols * rows];
        let mut mark_range = |range: &RangeInclusive<Point>, block: bool, bit: u8| {
            let first = range.start().line.0 + offset as i32;
            let last = range.end().line.0 + offset as i32;
            for row in first.max(0)..=last.min(rows as i32 - 1) {
                let from = if block || row == first {
                    range.start().column.0
                } else {
                    0
                };
                let to = if block || row == last {
                    range.end().column.0
                } else {
                    cols - 1
                };
                for col in from..=to.min(cols - 1) {
                    marks[row as usize * cols + col] |= bit;
                }
            }
        };
        for m in &matches {
            mark_range(m, false, MARK_MATCH);
        }
        if let Some(active) = &active {
            mark_range(active, false, MARK_ACTIVE);
        }
        if let Some(link) = hovered_link {
            mark_range(&link.range, false, MARK_LINK);
        }

        let content = self.term.renderable_content();
        let selection: Option<SelectionRange> = content.selection;
        if let Some(sel) = &selection {
            mark_range(&(sel.start..=sel.end), sel.is_block, MARK_SELECTED);
        }

        let theme = &self.theme;
        let colors = content.colors;
        let default_bg = theme.resolve_index(257, colors);
        let cursor_point = content.cursor.point;
        let mut frame = Frame {
            cols,
            rows,
            display_offset: offset,
            history: self.term.grid().history_size(),
            background: default_bg,
            mode: content.mode,
            ..Frame::default()
        };
        let mut cursor_text = (String::new(), false, false, false);

        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset as i32;
            if row < 0 || row >= rows as i32 {
                continue;
            }
            let (row, col) = (row as usize, indexed.point.column.0);
            let cell = indexed.cell;
            let flags = cell.flags;
            let mark = marks[row * cols + col];

            let mut fg = theme.resolve(cell.fg, colors);
            let mut bg = theme.resolve(cell.bg, colors);
            if flags.contains(Flags::DIM) {
                fg = mix(bg, fg, 0.66);
            }
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if mark & MARK_ACTIVE != 0 {
                bg = theme.search_active;
                fg = readable_on(bg, theme);
            } else if mark & MARK_MATCH != 0 {
                bg = theme.search_match;
                fg = readable_on(bg, theme);
            }
            if mark & MARK_SELECTED != 0 {
                bg = theme.selection;
                // Keep the text readable when its colour is close to the selection colour.
                if contrast_low(fg, bg) {
                    fg = readable_on(bg, theme);
                }
            }

            if indexed.point == cursor_point {
                let mut text = String::new();
                if !flags.intersects(Flags::HIDDEN) && cell.c != ' ' {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().unwrap_or_default());
                }
                cursor_text = (
                    text,
                    flags.contains(Flags::BOLD),
                    flags.contains(Flags::ITALIC),
                    flags.contains(Flags::WIDE_CHAR),
                );
            }

            if bg != default_bg {
                match frame.backgrounds.last_mut() {
                    Some(last)
                        if last.row == row && last.col + last.cells == col && last.color == bg =>
                    {
                        last.cells += 1;
                    }
                    _ => frame.backgrounds.push(BgRect {
                        row,
                        col,
                        cells: 1,
                        color: bg,
                    }),
                }
            }

            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let underline = if mark & MARK_LINK != 0 {
                Underline::Single
            } else if flags.contains(Flags::UNDERCURL) {
                Underline::Curly
            } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
                Underline::Double
            } else if flags.contains(Flags::DOTTED_UNDERLINE) {
                Underline::Dotted
            } else if flags.contains(Flags::DASHED_UNDERLINE) {
                Underline::Dashed
            } else if flags.contains(Flags::UNDERLINE) {
                Underline::Single
            } else {
                Underline::None
            };
            let style = TextStyle {
                fg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline,
                underline_color: cell
                    .underline_color()
                    .map(|c| theme.resolve(c, colors))
                    .unwrap_or(fg),
                strike: flags.contains(Flags::STRIKEOUT),
            };
            let hidden = flags.contains(Flags::HIDDEN);
            let c = if hidden || cell.c == '\t' {
                ' '
            } else {
                cell.c
            };
            let decorated = underline != Underline::None || style.strike;
            if c == ' ' && !decorated {
                // Blank cells need no glyph; they end the run unless more text follows.
                if let Some(last) = frame.texts.last_mut()
                    && last.row == row
                    && last.col + last.cells == col
                    && !last.wide
                    && last.style == style
                {
                    last.text.push(' ');
                    last.cells += 1;
                }
                continue;
            }
            if !hidden && boxdraw::supported(c) && !decorated {
                frame.boxes.push(BoxGlyph {
                    row,
                    col,
                    ch: c,
                    fg,
                });
                continue;
            }
            let wide = flags.contains(Flags::WIDE_CHAR);
            let append = !wide
                && frame.texts.last().is_some_and(|last| {
                    last.row == row
                        && last.col + last.cells == col
                        && !last.wide
                        && last.style == style
                });
            if append {
                let last = frame.texts.last_mut().unwrap();
                last.text.push(c);
                last.text.extend(cell.zerowidth().unwrap_or_default());
                last.cells += 1;
            } else {
                let mut text = String::from(c);
                text.extend(cell.zerowidth().unwrap_or_default());
                frame.texts.push(TextRun {
                    row,
                    col,
                    cells: if wide { 2 } else { 1 },
                    text,
                    style,
                    wide,
                });
            }
        }

        // Trailing blanks were only kept in case more text followed.
        for run in &mut frame.texts {
            if !run.wide && run.style.underline == Underline::None && !run.style.strike {
                let trimmed = run.text.trim_end_matches(' ').len();
                run.cells -= run.text.len() - trimmed;
                run.text.truncate(trimmed);
            }
        }
        frame.texts.retain(|run| !run.text.is_empty());

        let cursor_row = cursor_point.line.0 + offset as i32;
        let shape = content.cursor.shape;
        if shape != CursorShape::Hidden && cursor_row >= 0 && cursor_row < rows as i32 {
            frame.cursor = Some(FrameCursor {
                row: cursor_row as usize,
                col: cursor_point.column.0,
                shape: if focused {
                    shape
                } else {
                    CursorShape::HollowBlock
                },
                wide: cursor_text.3,
                text: cursor_text.0,
                bold: cursor_text.1,
                italic: cursor_text.2,
                blinking: self.term.cursor_style().blinking,
            });
        }
        frame
    }
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

fn contrast_low(a: Rgba, b: Rgba) -> bool {
    (crate::theme::luminance(a) - crate::theme::luminance(b)).abs() < 0.25
}

/// Foreground or background of the theme, whichever reads better on `bg`.
fn readable_on(bg: Rgba, theme: &TerminalTheme) -> Rgba {
    let l = crate::theme::luminance(bg);
    let (fg_l, bg_l) = (
        crate::theme::luminance(theme.foreground),
        crate::theme::luminance(theme.background),
    );
    if (fg_l - l).abs() >= (bg_l - l).abs() {
        theme.foreground
    } else {
        theme.background
    }
}

fn escape_regex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Drops punctuation that follows a URL in prose rather than belonging to it.
fn trim_url(text: &str) -> &str {
    let mut url = text;
    loop {
        let Some(last) = url.chars().last() else {
            return url;
        };
        let unbalanced = |open: char, close: char| {
            url.chars().filter(|c| *c == close).count() > url.chars().filter(|c| *c == open).count()
        };
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => unbalanced('(', ')'),
            ']' => unbalanced('[', ']'),
            _ => false,
        };
        if !drop {
            return url;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::BlockState;

    fn term(cols: usize, rows: usize) -> Terminal {
        Terminal::new(cols, rows, TerminalTheme::dracula())
    }

    fn replies(t: &mut Terminal) -> Vec<String> {
        t.take_events()
            .into_iter()
            .filter_map(|e| match e {
                TermEvent::Reply(b) => Some(String::from_utf8(b).unwrap()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn output_lands_on_screen() {
        let mut t = term(20, 4);
        t.advance("привет\r\nworld".as_bytes());
        assert_eq!(t.screen_text().trim_end(), "привет\nworld");
        assert_eq!(t.cursor_cell(), Some((5, 1)));
    }

    #[test]
    fn utf8_split_across_writes() {
        let mut t = term(20, 2);
        let bytes = "жук 🙂".as_bytes();
        for chunk in bytes.chunks(1) {
            t.advance(chunk);
        }
        assert_eq!(t.screen_text().trim_end(), "жук 🙂");
    }

    #[test]
    fn resize_reports_change_and_keeps_text() {
        let mut t = term(20, 4);
        t.advance(b"0123456789abcdefghij");
        assert!(!t.resize(20, 4));
        assert!(t.resize(10, 4));
        assert_eq!(t.size(), (10, 4));
        // The long line reflows instead of being cut; its start may move into history.
        t.scroll_to_top();
        assert_eq!(t.screen_text().trim_end(), "0123456789abcdefghij");
        assert!(t.resize(40, 6));
        t.scroll_to_top();
        assert_eq!(t.screen_text().trim_end(), "0123456789abcdefghij");
        // Degenerate sizes are clamped.
        t.resize(0, 0);
        assert_eq!(t.size(), (2, 1));
    }

    #[test]
    fn scrollback_is_limited() {
        let mut t = term(10, 5);
        for i in 0..(SCROLLBACK_LINES + 500) {
            t.advance(format!("{i}\r\n").as_bytes());
        }
        assert_eq!(t.history_size(), SCROLLBACK_LINES);
        t.scroll_to_top();
        assert_eq!(t.display_offset(), SCROLLBACK_LINES);
        t.scroll_lines(-3);
        assert_eq!(t.display_offset(), SCROLLBACK_LINES - 3);
        t.scroll_to_bottom();
        assert_eq!(t.display_offset(), 0);
        t.set_display_offset(usize::MAX);
        assert_eq!(t.display_offset(), SCROLLBACK_LINES);
    }

    #[test]
    fn replies_to_queries() {
        let mut t = term(80, 24);
        t.advance(b"\x1b[6n"); // cursor position
        assert_eq!(replies(&mut t), vec!["\x1b[1;1R"]);
        t.advance(b"\x1b[c"); // device attributes
        assert!(replies(&mut t)[0].starts_with("\x1b[?"));
        t.advance(b"\x1b]11;?\x07"); // background colour
        assert_eq!(replies(&mut t), vec!["\x1b]11;rgb:2828/2a2a/3636\x07"]);
        t.set_cell_pixels(9, 18);
        t.advance(b"\x1b[18t"); // text area size in cells
        assert_eq!(replies(&mut t), vec!["\x1b[8;24;80t"]);
    }

    #[test]
    fn title_bell_and_modes() {
        let mut t = term(20, 4);
        t.advance(b"\x1b]0;my host\x07\x07");
        assert_eq!(
            t.take_events(),
            vec![TermEvent::Title(Some("my host".into())), TermEvent::Bell]
        );
        assert!(!t.mode().contains(TermMode::BRACKETED_PASTE));
        t.advance(b"\x1b[?2004h\x1b[?1h\x1b[?1049h");
        let mode = t.mode();
        assert!(
            mode.contains(TermMode::BRACKETED_PASTE | TermMode::APP_CURSOR | TermMode::ALT_SCREEN)
        );
    }

    #[test]
    fn osc52_writes_but_never_reads() {
        let mut t = term(20, 4);
        // "hello" in base64.
        t.advance(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(
            t.take_events(),
            vec![TermEvent::ClipboardStore("hello".into())]
        );
        // A read request must produce nothing at all.
        t.advance(b"\x1b]52;c;?\x07");
        assert_eq!(t.take_events(), vec![]);
    }

    #[test]
    fn simple_selection() {
        let mut t = term(20, 3);
        t.advance(b"hello world\r\nsecond line");
        t.start_selection(SelectionKind::Simple, 6, 0, false);
        assert!(!t.has_selection());
        t.update_selection(10, 0, true);
        assert_eq!(t.selection_text().as_deref(), Some("world"));
        // Dragging to the next line takes the line break with it.
        t.update_selection(5, 1, true);
        assert_eq!(t.selection_text().as_deref(), Some("world\nsecond"));
        t.clear_selection();
        assert_eq!(t.selection_text(), None);
    }

    #[test]
    fn word_and_line_selection() {
        let mut t = term(30, 3);
        t.advance(b"cat /etc/hosts  # comment\r\nnext");
        t.start_selection(SelectionKind::Word, 6, 0, false);
        assert_eq!(t.selection_text().as_deref(), Some("/etc/hosts"));
        t.start_selection(SelectionKind::Word, 1, 0, false);
        assert_eq!(t.selection_text().as_deref(), Some("cat"));
        t.start_selection(SelectionKind::Line, 3, 0, false);
        assert_eq!(
            t.selection_text().as_deref(),
            Some("cat /etc/hosts  # comment\n")
        );
    }

    #[test]
    fn block_selection_and_select_all() {
        let mut t = term(10, 3);
        t.advance(b"abcdef\r\nghijkl\r\nmnopqr");
        t.start_selection(SelectionKind::Block, 1, 0, false);
        t.update_selection(2, 1, true);
        assert_eq!(t.selection_text().as_deref(), Some("bc\nhi"));
        t.select_all();
        assert_eq!(
            t.selection_text().as_deref(),
            Some("abcdef\nghijkl\nmnopqr")
        );
    }

    #[test]
    fn selection_follows_scrolled_view() {
        let mut t = term(10, 3);
        for i in 0..10 {
            t.advance(format!("line{i}\r\n").as_bytes());
        }
        t.scroll_lines(4);
        let top = t.screen_text();
        let first = top.lines().next().unwrap().to_string();
        t.start_selection(SelectionKind::Line, 0, 0, false);
        assert_eq!(t.selection_text(), Some(format!("{first}\n")));
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let mut t = term(20, 2);
        t.advance("a日本b🙂c".as_bytes());
        let frame = t.frame(true, None);
        let wide: Vec<_> = frame.texts.iter().filter(|r| r.wide).collect();
        assert_eq!(wide.len(), 3);
        assert_eq!(
            (wide[0].col, wide[0].cells, wide[0].text.as_str()),
            (1, 2, "日")
        );
        assert_eq!((wide[1].col, wide[1].text.as_str()), (3, "本"));
        assert_eq!((wide[2].col, wide[2].text.as_str()), (6, "🙂"));
        let narrow: Vec<_> = frame
            .texts
            .iter()
            .filter(|r| !r.wide)
            .map(|r| (r.col, r.text.as_str()))
            .collect();
        assert_eq!(narrow, vec![(0, "a"), (5, "b"), (8, "c")]);
        assert_eq!(t.cursor_cell(), Some((9, 0)));
    }

    #[test]
    fn frame_colours_and_attributes() {
        let mut t = term(40, 2);
        let theme = TerminalTheme::dracula();
        t.advance(b"\x1b[31mred\x1b[0m \x1b[1;3;4;9mfancy\x1b[0m \x1b[38;2;1;2;3;48;5;196mrgb\x1b[0m \x1b[7minv\x1b[0m");
        let frame = t.frame(true, None);
        let run = |text: &str| frame.texts.iter().find(|r| r.text == text).unwrap().clone();
        assert_eq!(run("red").style.fg, theme.ansi[1]);
        let fancy = run("fancy").style;
        assert!(fancy.bold && fancy.italic && fancy.strike);
        assert_eq!(fancy.underline, Underline::Single);
        assert_eq!(
            to_rgb(run("rgb").style.fg),
            alacritty_terminal::vte::ansi::Rgb { r: 1, g: 2, b: 3 }
        );
        assert_eq!(run("inv").style.fg, theme.background);
        // Backgrounds: the 256-colour one and the inverse one, merged per run.
        assert_eq!(frame.backgrounds.len(), 2);
        assert_eq!(frame.backgrounds[0].cells, 3);
        assert_eq!(frame.backgrounds[0].color, theme.indexed(196));
        assert_eq!(frame.backgrounds[1].color, theme.foreground);
    }

    #[test]
    fn box_drawing_is_separated_from_text() {
        let mut t = term(10, 2);
        t.advance("┌─┐x".as_bytes());
        let frame = t.frame(true, None);
        assert_eq!(frame.boxes.iter().map(|b| b.ch).collect::<String>(), "┌─┐");
        assert_eq!(frame.texts.len(), 1);
        assert_eq!((frame.texts[0].col, frame.texts[0].text.as_str()), (3, "x"));
    }

    #[test]
    fn options_change_the_cursor_and_the_history_of_an_open_terminal() {
        let mut t = Terminal::new(10, 3, TerminalTheme::dracula());
        t.advance(b"\x1b]0;title\x07");
        t.take_events();
        for line in 0..50 {
            t.advance(format!("{line}\r\n").as_bytes());
        }
        assert_eq!(t.history_size(), 48);
        t.select_all();
        t.set_options(10, CursorShape::Beam, true);
        assert_eq!(t.history_size(), 10);
        assert_eq!(t.selection_text(), None);
        assert!(t.screen_text().contains("49"));
        // The title is not announced once more.
        assert_eq!(t.take_events(), []);
        let cursor = t.frame(true, None).cursor.unwrap();
        assert_eq!((cursor.shape, cursor.blinking), (CursorShape::Beam, true));
        // A program still has its own way, and gives it back.
        t.advance(b"\x1b[4 q");
        let shape = |t: &mut Terminal| t.frame(true, None).cursor.unwrap().shape;
        assert_eq!(shape(&mut t), CursorShape::Underline);
        t.advance(b"\x1b[0 q");
        assert_eq!(shape(&mut t), CursorShape::Beam);
    }

    #[test]
    fn cursor_shape_follows_program_and_focus() {
        let mut t = term(10, 2);
        t.advance(b"ab\x1b[D");
        let cursor = t.frame(true, None).cursor.unwrap();
        assert_eq!(
            (cursor.col, cursor.row, cursor.shape),
            (1, 0, CursorShape::Block)
        );
        assert_eq!(cursor.text, "b");
        t.advance(b"\x1b[5 q"); // blinking bar
        let cursor = t.frame(true, None).cursor.unwrap();
        assert_eq!(cursor.shape, CursorShape::Beam);
        assert!(cursor.blinking);
        t.advance(b"\x1b[4 q"); // steady underline
        assert_eq!(
            t.frame(true, None).cursor.unwrap().shape,
            CursorShape::Underline
        );
        // Without focus the cursor is an outline.
        assert_eq!(
            t.frame(false, None).cursor.unwrap().shape,
            CursorShape::HollowBlock
        );
        t.advance(b"\x1b[?25l");
        assert_eq!(t.frame(true, None).cursor, None);
    }

    #[test]
    fn selection_paints_background() {
        let mut t = term(10, 2);
        t.advance(b"abcdef");
        t.start_selection(SelectionKind::Simple, 1, 0, false);
        t.update_selection(3, 0, true);
        let frame = t.frame(true, None);
        assert_eq!(
            frame.backgrounds,
            vec![BgRect {
                row: 0,
                col: 1,
                cells: 3,
                color: TerminalTheme::dracula().selection
            }]
        );
    }

    #[test]
    fn search_finds_and_steps() {
        let mut t = term(20, 4);
        for i in 0..30 {
            t.advance(format!("row {i} Error here\r\n").as_bytes());
        }
        t.advance(b"last line");
        // Smart case: lowercase query matches any case.
        let status = t.set_search("error");
        assert_eq!(status.total, 30);
        assert_eq!(status.current, Some(30));
        let status = t.search_step(false);
        assert_eq!(status.current, Some(29));
        let status = t.search_step(true);
        assert_eq!(status.current, Some(30));
        // Wraps around to the oldest match and scrolls there.
        let status = t.search_step(true);
        assert_eq!(status.current, Some(1));
        assert!(t.display_offset() > 0);
        assert!(t.screen_text().contains("row 0 Error"));
        let status = t.search_step(false);
        assert_eq!(status.current, Some(30));
        // An uppercase letter makes the search case-sensitive.
        assert_eq!(t.set_search("ERROR").total, 0);
        assert_eq!(t.set_search("").total, 0);
        assert!(!t.has_search());
    }

    #[test]
    fn search_treats_query_literally() {
        let mut t = term(30, 3);
        t.advance(b"a.b a+b (x) [y] axb");
        assert_eq!(t.set_search("a.b").total, 1);
        assert_eq!(t.set_search("(x)").total, 1);
        assert_eq!(t.set_search("[y]").total, 1);
        assert_eq!(t.set_search_regex("a.b").total, 3);
    }

    #[test]
    fn search_highlights_and_tracks_new_output() {
        let mut t = term(20, 3);
        t.advance(b"foo bar foo");
        t.set_search("foo");
        let frame = t.frame(true, None);
        let theme = TerminalTheme::dracula();
        assert_eq!(frame.backgrounds.len(), 2);
        assert_eq!(frame.backgrounds[0].color, theme.search_match);
        assert_eq!(frame.backgrounds[1].color, theme.search_active);
        t.advance(b"\r\nfoo again");
        assert_eq!(t.search_status().total, 3);
        assert_eq!(t.frame(true, None).backgrounds.len(), 3);
        t.clear_search();
        assert!(t.frame(true, None).backgrounds.is_empty());
    }

    #[test]
    fn url_under_pointer() {
        let mut t = term(60, 3);
        t.advance(b"see https://example.com/a?b=1, or (http://example.org/x_(y)).\r\nplain text");
        let link = t.link_at(8, 0).unwrap();
        assert_eq!(link.url, "https://example.com/a?b=1");
        assert_eq!(t.link_at(2, 0), None);
        // The comma after the URL is not part of it.
        assert_eq!(t.link_at(29, 0), None);
        assert_eq!(t.link_at(40, 0).unwrap().url, "http://example.org/x_(y)");
        assert_eq!(t.link_at(3, 1), None);
        assert_eq!(t.link_at(200, 50), None);
    }

    #[test]
    fn url_wrapped_over_two_lines() {
        let mut t = term(20, 3);
        t.advance(b"go https://example.com/long/path ok");
        let first = t.link_at(5, 0).unwrap();
        let second = t.link_at(2, 1).unwrap();
        assert_eq!(first.url, "https://example.com/long/path");
        assert_eq!(first, second);
    }

    const PROMPT: &[u8] = b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07";

    /// Runs a command in a shell that marks its prompts.
    fn run(t: &mut Terminal, command: &str, output: &str, code: i32) {
        t.advance(format!("{command}\r\n\x1b]133;C\x1b\\{output}").as_bytes());
        t.advance(format!("\x1b]133;D;{code}\x07").as_bytes());
        t.advance(PROMPT);
    }

    #[test]
    fn commands_are_told_apart() {
        let mut t = term(30, 10);
        t.advance(b"Welcome\r\n");
        assert!(t.blocks().is_empty() && !t.at_prompt());
        t.advance(PROMPT);
        assert!(t.blocks().is_empty() && t.at_prompt());
        run(&mut t, "echo hi", "hi\r\n", 0);
        t.advance(b"\r\n");
        t.advance(PROMPT);
        run(&mut t, "false", "", 1);
        run(&mut t, "printf x", "x", 0);

        let blocks = t.blocks();
        let look: Vec<_> = blocks.iter().map(|b| (b.rows, b.head)).collect();
        assert_eq!(
            look,
            [
                ((1, 2), Some((1, 9))),
                ((4, 4), Some((4, 7))),
                ((5, 5), Some((5, 10)))
            ]
        );
        let code = |at: usize| match blocks[at].state {
            BlockState::Done { code, .. } => code,
            BlockState::Running => None,
        };
        assert_eq!([code(0), code(1), code(2)], [Some(0), Some(1), Some(0)]);
        let text = |at: usize| t.block_text(blocks[at].id).unwrap();
        assert_eq!(text(0), ("echo hi".into(), "hi".into()));
        assert_eq!(text(1), ("false".into(), String::new()));
        assert_eq!(text(2), ("printf x".into(), "x".into()));

        // A program of the whole screen has no commands; a running one is known.
        t.advance(b"vi\r\n\x1b]133;C\x07");
        assert_eq!(t.blocks().last().unwrap().state, BlockState::Running);
        assert!(!t.at_prompt());
        t.advance(b"\x1b[?1049h");
        assert!(t.blocks().is_empty());
    }

    #[test]
    fn the_folder_is_told_and_forgotten() {
        let mut t = term(30, 4);
        t.advance(PROMPT);
        assert_eq!(t.folder(), None);
        t.advance("\x1b]133;W;/srv/мой; магазин\x07$ ".as_bytes());
        assert_eq!(t.folder(), Some("/srv/мой; магазин"));
        assert!(!t.screen_text().contains("srv"));
        t.advance(b"\x1b]133;W;\x07");
        assert_eq!(t.folder(), None);
    }

    #[test]
    fn lines_are_found_by_colour_however_wrapped() {
        let mut t = term(10, 6);
        t.advance(b"plain\r\n\x1b[31m0123456789abc\x1b[0m\r\n\x1b[31mshort\x1b[0m\r\n");
        t.advance(b"\x1b[33mwarn\x1b[0m");
        assert_eq!(t.colored_lines(NamedColor::Red), [(1, 2), (3, 3)]);
        assert_eq!(t.colored_lines(NamedColor::Yellow), [(4, 4)]);
        t.resize(20, 6);
        assert_eq!(t.colored_lines(NamedColor::Red).len(), 2);
    }

    #[test]
    fn commands_survive_scrolling_wrapping_and_split_marks() {
        let mut t = term(12, 4);
        let mut all = PROMPT.to_vec();
        all.extend(b"echo 1234567890 \\\r\n\x1b]133;P\x07> \x1b]133;B\x07end\r\n\x1b]133;C\x1b\\");
        all.extend(b"1\r\n2\r\n3\r\n4\r\n5\r\n\x1b]133;D;2\x1b\\");
        // The network may cut the stream anywhere.
        for byte in all {
            t.advance(&[byte]);
        }
        let blocks = t.blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!((blocks[0].rows, blocks[0].head), ((0, 3), None));
        let whole = (
            "echo 1234567890 \\\nend".to_string(),
            "1\n2\n3\n4\n5".to_string(),
        );
        assert_eq!(t.block_text(blocks[0].id), Some(whole.clone()));
        t.resize(40, 4);
        assert_eq!(t.block_text(blocks[0].id), Some(whole));
        // What was typed is still searched for links.
        t.advance(PROMPT);
        t.advance(b"curl https://a.example/b");
        let row = t.cursor_cell().unwrap().1;
        assert_eq!(t.link_at(10, row).unwrap().url, "https://a.example/b");
    }

    #[test]
    fn osc8_hyperlink() {
        let mut t = term(40, 2);
        t.advance(b"\x1b]8;;https://example.com/doc\x1b\\click here\x1b]8;;\x1b\\ after");
        assert_eq!(t.link_at(3, 0).unwrap().url, "https://example.com/doc");
        assert_eq!(t.link_at(12, 0), None);
        // Schemes that could run something locally are not offered.
        t.advance(b"\r\n\x1b]8;;file:///etc/passwd\x1b\\bad\x1b]8;;\x1b\\");
        assert_eq!(t.link_at(1, 1), None);
    }

    #[test]
    fn hovered_link_is_underlined() {
        let mut t = term(40, 2);
        t.advance(b"x https://example.com y");
        let link = t.link_at(4, 0).unwrap();
        let frame = t.frame(true, Some(&link));
        let run = frame
            .texts
            .iter()
            .find(|r| r.style.underline == Underline::Single)
            .unwrap();
        assert_eq!(run.text, "https://example.com");
    }

    #[test]
    fn unfinished_synchronized_update_has_a_deadline() {
        let mut t = term(20, 2);
        assert_eq!(t.sync_deadline(), None);
        t.advance(b"\x1b[?2026hhidden");
        assert!(t.sync_deadline().is_some());
        assert_eq!(t.screen_text().trim_end(), "");
        t.advance(b"\x1b[?2026l");
        assert_eq!(t.sync_deadline(), None);
        assert_eq!(t.screen_text().trim_end(), "hidden");
    }
}
