//! Several terminals on one tab: up to two columns of up to two panes.

use crate::{
    app::Boxfish,
    session::{Phase, SessionTab, Tile},
    tabs::state_dot,
};
use boxfish_core::model::Environment;
use gpui_kit::{
    assets::IconName,
    component::{ActiveTheme as _, Icon, h_flex, v_flex},
    prelude::FluentBuilder as _,
    *,
};

const MOST: usize = 2;
/// Neither side of a divider gets less than this share.
const LEAST_SHARE: f32 = 0.2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    Right,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, PartialEq)]
struct Column<T> {
    panes: Vec<T>,
    /// The share of the upper pane.
    share: f32,
}

/// Where the panes of one tab stand. Never empty.
#[derive(Debug, PartialEq)]
pub struct Grid<T> {
    columns: Vec<Column<T>>,
    /// The share of the left column.
    share: f32,
    /// The pane worked in last: shown when the person returns to the tab.
    pub last: T,
}

impl<T: Copy + PartialEq> Grid<T> {
    pub fn new(pane: T) -> Self {
        Self {
            columns: vec![Column::new(pane)],
            share: 0.5,
            last: pane,
        }
    }

    pub fn panes(&self) -> impl Iterator<Item = T> + '_ {
        self.columns
            .iter()
            .flat_map(|column| &column.panes)
            .copied()
    }

    pub fn len(&self) -> usize {
        self.panes().count()
    }

    pub fn contains(&self, pane: T) -> bool {
        self.panes().any(|other| other == pane)
    }

    fn place(&self, pane: T) -> Option<(usize, usize)> {
        self.columns.iter().enumerate().find_map(|(at, column)| {
            let row = column.panes.iter().position(|other| *other == pane)?;
            Some((at, row))
        })
    }

    pub fn can_split(&self, pane: T, split: Split) -> bool {
        match (self.place(pane), split) {
            (None, _) => false,
            (Some(_), Split::Right) => self.columns.len() < MOST,
            (Some((column, _)), Split::Down) => self.columns[column].panes.len() < MOST,
        }
    }

    /// Puts `new` beside `pane`. Returns whether there was room.
    pub fn split(&mut self, pane: T, new: T, split: Split) -> bool {
        let Some((column, row)) = self.place(pane).filter(|_| self.can_split(pane, split)) else {
            return false;
        };
        match split {
            Split::Right => self.columns.insert(column + 1, Column::new(new)),
            Split::Down => self.columns[column].panes.insert(row + 1, new),
        }
        true
    }

    /// The pane that takes over when `pane` goes: the one above or below it,
    /// then the one beside it.
    pub fn heir(&self, pane: T) -> Option<T> {
        [Side::Up, Side::Down, Side::Left, Side::Right]
            .into_iter()
            .find_map(|side| self.beside(pane, side))
    }

    pub fn beside(&self, pane: T, side: Side) -> Option<T> {
        let (column, row) = self.place(pane)?;
        let (column, row) = match side {
            Side::Left => (column.checked_sub(1)?, row),
            Side::Right => (column + 1, row),
            Side::Up => (column, row.checked_sub(1)?),
            Side::Down => (column, row + 1),
        };
        let panes = &self.columns.get(column)?.panes;
        match side {
            // The column beside may be a single tall pane.
            Side::Left | Side::Right => panes.get(row).or(panes.last()).copied(),
            Side::Up | Side::Down => panes.get(row).copied(),
        }
    }

    pub fn remove(&mut self, pane: T) {
        if let Some(heir) = self.heir(pane).filter(|_| self.last == pane) {
            self.last = heir;
        }
        for column in &mut self.columns {
            column.panes.retain(|other| *other != pane);
        }
        self.columns.retain(|column| !column.panes.is_empty());
    }
}

impl<T> Column<T> {
    fn new(pane: T) -> Self {
        Self {
            panes: vec![pane],
            share: 0.5,
        }
    }
}

/// The dividers while they are dragged; a row divider knows its column.
struct ColumnEdge;
struct RowEdge(usize);

impl Render for ColumnEdge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl Render for RowEdge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A flex item that takes `share` of the room, whatever its content.
fn share_of(mut item: Div, share: f32) -> Div {
    let style = item.style();
    style.flex_grow = Some(share);
    style.flex_shrink = Some(1.);
    style.flex_basis = Some(relative(0.).into());
    item.min_w_0().min_h_0()
}

fn share_at(at: Pixels, from: Pixels, room: Pixels) -> f32 {
    (f32::from(at - from) / f32::from(room).max(1.)).clamp(LEAST_SHARE, 1. - LEAST_SHARE)
}

impl Boxfish {
    fn index_of(&self, id: EntityId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.entity_id() == id)
    }

    /// The grid a session stands in; a session alone on its tab has none.
    pub fn grid_of(&self, id: EntityId) -> Option<&Grid<EntityId>> {
        self.grids.iter().find(|grid| grid.contains(id))
    }

    fn current_id(&self) -> Option<EntityId> {
        Some(self.current_tab()?.entity_id())
    }

    /// One session of every tab in the strip: the one the tab shows first.
    pub fn strip(&self) -> Vec<usize> {
        let mut strip = Vec::new();
        for (at, tab) in self.tabs.iter().enumerate() {
            let shown = match self.grid_of(tab.entity_id()) {
                Some(grid) => self.index_of(grid.last).unwrap_or(at),
                None => at,
            };
            if !strip.contains(&shown) {
                strip.push(shown);
            }
        }
        strip
    }

    /// The sessions of the tab that shows this one, itself included.
    pub fn mates(&self, at: usize) -> Vec<Entity<SessionTab>> {
        let Some(tab) = self.tabs.get(at) else {
            return Vec::new();
        };
        match self.grid_of(tab.entity_id()) {
            Some(grid) => grid
                .panes()
                .filter_map(|id| self.tabs.get(self.index_of(id)?).cloned())
                .collect(),
            None => vec![tab.clone()],
        }
    }

    pub fn can_split(&self, split: Split, cx: &App) -> bool {
        let Some(tab) = self.current_tab() else {
            return false;
        };
        matches!(tab.read(cx).phase, Phase::Live | Phase::Ended(_))
            && self
                .grid_of(tab.entity_id())
                .is_none_or(|grid| grid.can_split(tab.entity_id(), split))
    }

    /// Stands a new session beside the one on the screen. Returns where it
    /// went in the list of sessions: right after the others of its tab.
    pub fn place_beside(&mut self, tab: &Entity<SessionTab>, split: Split) -> Option<usize> {
        let current = self.current_id()?;
        let grid = match self.grids.iter().position(|grid| grid.contains(current)) {
            Some(at) => &mut self.grids[at],
            None => {
                self.grids.push(Grid::new(current));
                self.grids.last_mut()?
            }
        };
        if !grid.split(current, tab.entity_id(), split) {
            return None;
        }
        let mates: Vec<EntityId> = grid.panes().collect();
        let at = mates.iter().filter_map(|id| self.index_of(*id)).max()? + 1;
        self.tabs.insert(at, tab.clone());
        Some(at)
    }

    /// Takes a closed session out of its grid. Returns who takes its place.
    pub fn leave_grid(&mut self, id: EntityId) -> Option<EntityId> {
        let at = self.grids.iter().position(|grid| grid.contains(id))?;
        let heir = self.grids[at].heir(id);
        self.grids[at].remove(id);
        if self.grids[at].len() < 2 {
            self.grids.remove(at);
        }
        heir
    }

    /// Tells the sessions how they stand: what each may draw and split.
    pub fn sync_tiles(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.current_id()
            && let Some(grid) = self.grids.iter_mut().find(|grid| grid.contains(id))
        {
            grid.last = id;
        }
        for tab in &self.tabs {
            let id = tab.entity_id();
            let tile = match self.grid_of(id) {
                Some(grid) => Tile {
                    beside: true,
                    right: grid.can_split(id, Split::Right),
                    down: grid.can_split(id, Split::Down),
                },
                None => Tile::default(),
            };
            tab.update(cx, |tab, cx| {
                if tab.tile != tile {
                    tab.tile = tile;
                    if let Some(log) = &tab.side.container {
                        log.update(cx, |log, cx| log.set_room(tile.right, tile.down, cx));
                    }
                    cx.notify();
                }
            });
        }
    }

    /// Ctrl+Alt+arrow. Returns whether there was a pane on that side.
    pub fn go_beside(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let next = self.current_id().and_then(|id| {
            let next = self.grid_of(id)?.beside(id, side)?;
            self.index_of(next)
        });
        if next.is_some() {
            self.show_tab(next, window, cx);
        }
        next.is_some()
    }

    /// The person works in this pane now; the keyboard is already there.
    pub fn pane_focused(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let on_screen = self
            .current_id()
            .and_then(|current| self.grid_of(current))
            .is_some_and(|grid| grid.contains(id));
        if !on_screen || self.current_id() == Some(id) {
            return;
        }
        self.current = self.index_of(id);
        for tab in &self.tabs {
            let on = tab.entity_id() == id;
            tab.update(cx, |tab, _| tab.active = on);
        }
        self.sync_tiles(cx);
        cx.notify();
    }

    fn tile(&self, id: EntityId, cx: &Context<Self>) -> Option<AnyElement> {
        let at = self.index_of(id)?;
        let tab = self.tabs[at].read(cx);
        let theme = cx.theme();
        let on = self.current == Some(at);
        let production = tab.host.environment == Environment::Production;
        let (state, dot) = state_dot(&tab.phase, cx);
        let name = match &tab.inside {
            Some(inside) => inside.name.clone(),
            None => tab.host.name.clone(),
        };
        let within = tab
            .inside
            .as_ref()
            .map(|_| SharedString::from(t!("контейнер на {host}", host = tab.host.name)));
        let spoken = match &within {
            Some(within) => format!("{name}, {within}, {state}"),
            None => format!("{name}, {state}"),
        };
        let bar = h_flex()
            .flex_none()
            .h(px(26.))
            .pl(px(10.))
            .pr(px(4.))
            .gap_2()
            .text_size(px(12.5))
            .bg(theme.sidebar)
            .text_color(if on {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .child(dot)
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w(px(40.))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .children(within.map(|within| {
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(within)
            }))
            .when(production, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_color(theme.danger)
                        .child(t!("боевой")),
                )
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("tile-close")
                    .test_support()
                    .role(Role::Button)
                    .aria_label(t!("Закрыть терминал"))
                    .flex_none()
                    .size(px(18.))
                    .justify_center()
                    .rounded(px(4.))
                    .hover(|this| this.bg(theme.accent).text_color(theme.foreground))
                    .child(Icon::new(IconName::X).size(px(13.)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(at) = this.index_of(id) {
                            this.close_tab(at, window, cx);
                        }
                    })),
            );
        Some(
            v_flex()
                .id(SharedString::from(format!("tile-{at}")))
                .test_support()
                .role(Role::Group)
                .aria_label(spoken)
                .size_full()
                .overflow_hidden()
                .border_1()
                .border_color(match (on, production) {
                    (true, true) => theme.danger,
                    (true, false) => theme.primary,
                    _ => theme.border,
                })
                // Before the click itself, which may put the keyboard on a
                // field of the pane.
                .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                    let at = this.index_of(id);
                    if at.is_some() && this.current != at {
                        this.show_tab(at, window, cx);
                    }
                }))
                .child(bar)
                .child(self.tabs[at].clone())
                .into_any_element(),
        )
    }

    /// The panes of the tab on the screen, when there are several.
    pub fn grid_view(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let grid = self.grid_of(self.current_id()?)?;
        let line = cx.theme().border;
        let columns = grid.columns.iter().enumerate().map(|(at, column)| {
            let mut panes = column.panes.iter().filter_map(|id| self.tile(*id, cx));
            let share = match (grid.columns.len(), at) {
                (1, _) => 1.,
                (_, 0) => grid.share,
                _ => 1. - grid.share,
            };
            let first = panes.next();
            let second = panes.next();
            let upper = if second.is_some() { column.share } else { 1. };
            share_of(v_flex(), share)
                .h_full()
                .on_drag_move(
                    cx.listener(move |this, event: &DragMoveEvent<RowEdge>, _, cx| {
                        if event.drag(cx).0 != at {
                            return;
                        }
                        let bounds = event.bounds;
                        let share =
                            share_at(event.event.position.y, bounds.top(), bounds.size.height);
                        this.change_grid(|grid| grid.columns[at].share = share, cx);
                    }),
                )
                .child(share_of(div(), upper).w_full().children(first))
                .when_some(second, |this, second| {
                    this.child(
                        div()
                            .id(("row-edge", at))
                            .test_support()
                            .flex_none()
                            .w_full()
                            .h(px(5.))
                            .cursor_row_resize()
                            .hover(|this| this.bg(line))
                            .on_drag(RowEdge(at), |edge, _, _, cx| {
                                let column = edge.0;
                                cx.new(|_| RowEdge(column))
                            }),
                    )
                    .child(share_of(div(), 1. - upper).w_full().child(second))
                })
                .into_any_element()
        });
        let mut row = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_stretch()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ColumnEdge>, _, cx| {
                    let bounds = event.bounds;
                    let share = share_at(event.event.position.x, bounds.left(), bounds.size.width);
                    this.change_grid(|grid| grid.share = share, cx);
                }),
            );
        for (at, column) in columns.enumerate() {
            row = row
                .when(at > 0, |this| {
                    this.child(
                        div()
                            .id("column-edge")
                            .test_support()
                            .flex_none()
                            .h_full()
                            .w(px(5.))
                            .cursor_col_resize()
                            .hover(|this| this.bg(line))
                            .on_drag(ColumnEdge, |_, _, _, cx| cx.new(|_| ColumnEdge)),
                    )
                })
                .child(column);
        }
        Some(row.into_any_element())
    }

    fn change_grid(&mut self, change: impl FnOnce(&mut Grid<EntityId>), cx: &mut Context<Self>) {
        if let Some(id) = self.current_id()
            && let Some(grid) = self.grids.iter_mut().find(|grid| grid.contains(id))
        {
            change(grid);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    // Not `*`: GPUI has a `test` of its own.
    use super::{Grid, Side, Split};

    #[test]
    fn splits_up_to_two_by_two() {
        let mut grid = Grid::new(1);
        assert!(grid.split(1, 2, Split::Right));
        assert!(!grid.split(2, 9, Split::Right));
        assert!(grid.split(1, 3, Split::Down));
        assert!(!grid.split(3, 9, Split::Down));
        assert!(grid.split(2, 4, Split::Down));
        // Left column first, each from the top.
        assert_eq!(grid.panes().collect::<Vec<_>>(), [1, 3, 2, 4]);
        for pane in 1..=4 {
            assert!(!grid.can_split(pane, Split::Right) && !grid.can_split(pane, Split::Down));
        }
        assert!(!grid.can_split(7, Split::Down));
    }

    #[test]
    fn finds_neighbours_beside_a_tall_pane() {
        let mut grid = Grid::new(1);
        grid.split(1, 2, Split::Right);
        grid.split(2, 3, Split::Down);
        assert_eq!(grid.beside(3, Side::Left), Some(1));
        assert_eq!(grid.beside(1, Side::Right), Some(2));
        assert_eq!(grid.beside(1, Side::Down), None);
        assert_eq!(grid.beside(3, Side::Up), Some(2));
        assert_eq!(grid.beside(1, Side::Left), None);
    }

    #[test]
    fn a_closed_pane_leaves_its_room_to_a_neighbour() {
        let mut grid = Grid::new(1);
        grid.split(1, 2, Split::Right);
        grid.split(2, 3, Split::Down);
        grid.last = 3;
        grid.remove(3);
        assert_eq!(grid.last, 2);
        grid.remove(1);
        assert_eq!(grid.panes().collect::<Vec<_>>(), [2]);
        assert!(grid.can_split(2, Split::Right));
        // The person was elsewhere: closing another pane does not move them.
        assert_eq!(grid.last, 2);
    }
}
