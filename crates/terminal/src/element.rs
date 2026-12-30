//! Painting of the cell grid.

use std::collections::HashMap;

use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::CursorShape;
use gpui_kit::{
    App, BorderStyle, Bounds, ContentMask, CursorStyle, DispatchPhase, Element, ElementId,
    ElementInputHandler, Entity, FocusHandle, Font, FontFallbacks, FontStyle, FontWeight,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Rgba, ScrollEvent, ShapedLine, SharedString,
    Style, TextAlign, TextRun, UnderlineStyle, Window, fill, font, point, px, quad, relative, size,
    transparent_black,
};

use crate::boxdraw::{self, Prim};
use crate::core::{Frame, Underline};
use crate::view::{Geometry, SCROLLBAR_GUTTER, TerminalView, scrollbar_thumb};

/// Tried when the chosen font is missing.
const FALLBACK_FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

pub(crate) struct TerminalElement {
    view: Entity<TerminalView>,
    focus: FocusHandle,
    focused: bool,
}

impl TerminalElement {
    pub(crate) fn new(view: Entity<TerminalView>, focus: FocusHandle, focused: bool) -> Self {
        Self {
            view,
            focus,
            focused,
        }
    }
}

/// Everything computed in prepaint and drawn in paint.
pub(crate) struct Layout {
    hitbox: Hitbox,
    geometry: Geometry,
    frame: Frame,
    /// Shaped text of `frame.texts`, with the x offset inside the run's first cell.
    texts: Vec<(Pixels, ShapedLine)>,
    cursor_text: Option<ShapedLine>,
    marked: Option<ShapedLine>,
    cursor_visible: bool,
    cursor_color: Rgba,
    background: Rgba,
    foreground: Rgba,
    scrollbar_color: Rgba,
    scrollbar_hot: bool,
    link_hovered: bool,
    /// Distance from a row's top to the text baseline.
    baseline: Pixels,
    descent: Pixels,
    x_height: Pixels,
    font_size: Pixels,
    scale: f32,
}

fn styled_font(base: &Font, bold: bool, italic: bool) -> Font {
    let mut font = base.clone();
    if bold {
        font.weight = FontWeight::BOLD;
    }
    if italic {
        font.style = FontStyle::Italic;
    }
    font
}

fn shape(
    window: &Window,
    text: &str,
    font: Font,
    font_size: Pixels,
    color: Rgba,
    force_width: Option<Pixels>,
) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font,
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(
        SharedString::from(text.to_string()),
        font_size,
        &[run],
        force_width,
    )
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Layout;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Layout {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let scale = window.scale_factor();
        // Everything sits on whole device pixels, at any display scale: cells then tile
        // without seams and line drawing stays crisp.
        let snap = |v: f32| (v * scale).round() / scale;
        let device_px = 1. / scale;

        let (force_focused, config, marked_text, hovered_link, blink_visible, scrollbar_hot) = {
            let view = self.view.read(cx);
            (
                view.force_focused,
                view.config.clone(),
                view.marked_text.clone(),
                view.hovered_link.clone(),
                view.blink_visible,
                view.scrollbar_hot,
            )
        };

        let font_size = px(config.font_size);
        let mut base_font = font(config.font_family.clone());
        base_font.fallbacks = Some(FontFallbacks::from_fonts(vec![
            FALLBACK_FONT.to_string(),
            "Courier New".to_string(),
        ]));
        let text_system = window.text_system().clone();
        let font_id = text_system.resolve_font(&base_font);
        let advance = text_system
            .advance(font_id, font_size, 'm')
            .map(|advance| f32::from(advance.width))
            .unwrap_or(config.font_size * 0.6);
        let cell_width = snap(advance).max(device_px);
        let cell_height = snap(config.font_size * config.line_height).max(device_px);
        let cell = size(px(cell_width), px(cell_height));

        let padding = snap(config.padding.max(0.));
        let right = padding.max(SCROLLBAR_GUTTER);
        let origin = point(
            px(snap(f32::from(bounds.left()) + padding)),
            px(snap(f32::from(bounds.top()) + padding)),
        );
        let usable_width = f32::from(bounds.size.width) - padding - right;
        let usable_height = f32::from(bounds.size.height) - 2. * padding;
        let geometry = Geometry {
            bounds,
            origin,
            cell,
            cols: ((usable_width / cell_width).floor().max(2.)) as usize,
            rows: ((usable_height / cell_height).floor().max(1.)) as usize,
        };

        let focused = force_focused || (self.focused && window.is_window_active());
        let frame = self.view.update(cx, |view, cx| {
            view.set_geometry(geometry, cx);
            let frame = view.term.lock().frame(focused, hovered_link.as_ref());
            let blinking = focused && frame.cursor.as_ref().is_some_and(|c| c.blinking);
            view.set_blinking(blinking, cx);
            view.frames += 1;
            frame
        });

        let texts = frame
            .texts
            .iter()
            .map(|run| {
                let font = styled_font(&base_font, run.style.bold, run.style.italic);
                if !run.wide {
                    let line = shape(
                        window,
                        &run.text,
                        font,
                        font_size,
                        run.style.fg,
                        Some(cell.width),
                    );
                    return (px(0.), line);
                }
                // Double-width glyphs come from fallback fonts with their own widths:
                // shrink what does not fit two cells, centre what is narrower.
                let room = cell.width * 2.;
                let mut line = shape(
                    window,
                    &run.text,
                    font.clone(),
                    font_size,
                    run.style.fg,
                    None,
                );
                if line.width() > room + px(0.5) {
                    let smaller = font_size * (f32::from(room) / f32::from(line.width()));
                    line = shape(window, &run.text, font, smaller, run.style.fg, None);
                }
                (((room - line.width()) / 2.).max(px(0.)), line)
            })
            .collect();

        let theme = &config.theme;
        let cursor_text = frame
            .cursor
            .as_ref()
            .filter(|c| !c.text.is_empty())
            .map(|cursor| {
                let font = styled_font(&base_font, cursor.bold, cursor.italic);
                let width = (!cursor.wide).then_some(cell.width);
                shape(
                    window,
                    &cursor.text,
                    font,
                    font_size,
                    frame.background,
                    width,
                )
            });
        let marked = marked_text.as_deref().map(|text| {
            shape(
                window,
                text,
                base_font.clone(),
                font_size,
                theme.foreground,
                None,
            )
        });
        let cursor_visible =
            blink_visible || !frame.cursor.as_ref().is_some_and(|c| c.blinking && focused);

        Layout {
            hitbox,
            geometry,
            texts,
            cursor_text,
            marked,
            cursor_visible,
            cursor_color: theme.cursor,
            background: frame.background,
            foreground: theme.foreground,
            scrollbar_color: theme.scrollbar,
            scrollbar_hot,
            link_hovered: hovered_link.is_some(),
            baseline: text_system.baseline_offset(font_id, font_size, cell.height),
            descent: text_system.descent(font_id, font_size),
            x_height: text_system.x_height(font_id, font_size),
            font_size,
            scale,
            frame,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        layout: &mut Layout,
        window: &mut Window,
        cx: &mut App,
    ) {
        let geometry = layout.geometry;
        let cell = geometry.cell;
        let scale = layout.scale;
        let device_px = px(1. / scale);
        let snap = |v: Pixels| px((f32::from(v) * scale).round() / scale);
        let hsla = |c: Rgba| Hsla::from(c);

        window.paint_quad(fill(bounds, hsla(layout.background)));

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for rect in &layout.frame.backgrounds {
                let area = geometry.cell_bounds(rect.col, rect.row, rect.cells);
                window.paint_quad(fill(area, hsla(rect.color)));
            }

            // Frames and blocks, drawn on whole pixels so that neighbours touch.
            let cell_w = (f32::from(cell.width) * scale).round() as i32;
            let cell_h = (f32::from(cell.height) * scale).round() as i32;
            let thickness = boxdraw::light_thickness(cell_h);
            let mut cache: HashMap<char, Vec<Prim>> = HashMap::new();
            for glyph in &layout.frame.boxes {
                let prims = cache
                    .entry(glyph.ch)
                    .or_insert_with(|| boxdraw::build(glyph.ch, cell_w, cell_h, thickness));
                let at = geometry.cell_bounds(glyph.col, glyph.row, 1).origin;
                let dev = |v: f32| px(v / scale);
                for prim in prims.iter() {
                    match *prim {
                        Prim::Rect {
                            x0,
                            y0,
                            x1,
                            y1,
                            alpha,
                        } => {
                            let area = Bounds::new(
                                point(at.x + dev(x0 as f32), at.y + dev(y0 as f32)),
                                size(dev((x1 - x0) as f32), dev((y1 - y0) as f32)),
                            );
                            let mut color = hsla(glyph.fg);
                            color.a *= alpha;
                            window.paint_quad(fill(area, color));
                        }
                        Prim::Arc {
                            right,
                            down,
                            thickness,
                        } => {
                            let t = thickness as f32;
                            let cx_line = boxdraw::lo(cell_w / 2, thickness) as f32 + t / 2.;
                            let cy_line = boxdraw::lo(cell_h / 2, thickness) as f32 + t / 2.;
                            let radius = (cell_w.min(cell_h) / 2) as f32;
                            let (sx, sy) =
                                (if right { 1. } else { -1. }, if down { 1. } else { -1. });
                            let x_end = if right { cell_w as f32 } else { 0. };
                            let y_end = if down { cell_h as f32 } else { 0. };
                            let p = |x: f32, y: f32| point(at.x + dev(x), at.y + dev(y));
                            let mut path = PathBuilder::stroke(dev(t));
                            path.move_to(p(cx_line, y_end));
                            path.line_to(p(cx_line, cy_line + sy * radius));
                            path.curve_to(p(cx_line + sx * radius, cy_line), p(cx_line, cy_line));
                            path.line_to(p(x_end, cy_line));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, hsla(glyph.fg));
                            }
                        }
                    }
                }
            }

            // Text, then the lines that decorate it.
            let line_thickness = snap(layout.font_size / 14.).max(device_px);
            for (run, (offset, line)) in layout.frame.texts.iter().zip(&layout.texts) {
                let area = geometry.cell_bounds(run.col, run.row, run.cells);
                let origin = point(area.origin.x + *offset, area.origin.y);
                let _ = line.paint(origin, cell.height, TextAlign::Left, None, window, cx);

                let color = hsla(run.style.underline_color);
                let bottom = area.bottom();
                let below = snap(layout.baseline + (layout.descent * 0.35).max(device_px));
                let y = (area.top() + below).min(bottom - line_thickness);
                let stroke =
                    |window: &mut Window, x: Pixels, y: Pixels, width: Pixels, color: Hsla| {
                        window.paint_quad(fill(
                            Bounds::new(point(x, y), size(width, line_thickness)),
                            color,
                        ));
                    };
                match run.style.underline {
                    Underline::None => {}
                    Underline::Single => stroke(window, area.left(), y, area.size.width, color),
                    Underline::Double => {
                        let second = (y + line_thickness * 2.).min(bottom - line_thickness);
                        stroke(
                            window,
                            area.left(),
                            second - line_thickness * 2.,
                            area.size.width,
                            color,
                        );
                        stroke(window, area.left(), second, area.size.width, color);
                    }
                    Underline::Curly => {
                        let style = UnderlineStyle {
                            thickness: line_thickness,
                            color: Some(color),
                            wavy: true,
                        };
                        window.paint_underline(point(area.left(), y), area.size.width, &style);
                    }
                    Underline::Dotted | Underline::Dashed => {
                        // Per cell, so the pattern does not shift when text changes.
                        let (parts, filled) = if run.style.underline == Underline::Dotted {
                            (4, 0.5)
                        } else {
                            (2, 0.6)
                        };
                        let step = cell.width / parts as f32;
                        for i in 0..run.cells * parts {
                            let x = snap(area.left() + step * i as f32);
                            stroke(window, x, y, snap(step * filled).max(device_px), color);
                        }
                    }
                }
                if run.style.strike {
                    let y = snap(area.top() + layout.baseline - layout.x_height / 2.);
                    stroke(window, area.left(), y, area.size.width, hsla(run.style.fg));
                }
            }

            // Cursor, or the text an input method is composing in its place.
            if let Some(cursor) = &layout.frame.cursor {
                let cells = if cursor.wide { 2 } else { 1 };
                let area = geometry.cell_bounds(cursor.col, cursor.row, cells);
                let color = hsla(layout.cursor_color);
                let bar = snap(layout.font_size / 7.).max(device_px);
                if let Some(marked) = &layout.marked {
                    let width = marked.width().max(cell.width);
                    let over = Bounds::new(area.origin, size(width, cell.height));
                    window.paint_quad(fill(over, hsla(layout.background)));
                    let _ =
                        marked.paint(area.origin, cell.height, TextAlign::Left, None, window, cx);
                    let under = Bounds::new(
                        point(area.left(), area.bottom() - line_thickness),
                        size(width, line_thickness),
                    );
                    window.paint_quad(fill(under, hsla(layout.foreground)));
                } else if layout.cursor_visible {
                    match cursor.shape {
                        CursorShape::Block => {
                            window.paint_quad(fill(area, color));
                            if let Some(text) = &layout.cursor_text {
                                let _ = text.paint(
                                    area.origin,
                                    cell.height,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        }
                        CursorShape::Beam => {
                            window.paint_quad(fill(
                                Bounds::new(area.origin, size(bar, cell.height)),
                                color,
                            ));
                        }
                        CursorShape::Underline => {
                            let origin = point(area.left(), area.bottom() - bar);
                            window.paint_quad(fill(
                                Bounds::new(origin, size(area.size.width, bar)),
                                color,
                            ));
                        }
                        CursorShape::HollowBlock => {
                            window.paint_quad(quad(
                                area,
                                px(0.),
                                transparent_black(),
                                device_px.max(px(1.)),
                                color,
                                BorderStyle::Solid,
                            ));
                        }
                        CursorShape::Hidden => {}
                    }
                }
            }

            // Scrollbar: only when there is history to scroll through.
            let frame = &layout.frame;
            if frame.history > 0 {
                let track = geometry.scrollbar_track();
                let (top, height) = scrollbar_thumb(
                    f32::from(track.size.height),
                    frame.rows,
                    frame.history,
                    frame.display_offset,
                );
                let width = px(if layout.scrollbar_hot { 6. } else { 4. });
                let thumb = Bounds::new(
                    point(
                        track.right() - width - px(2.),
                        track.top() + px(top) + px(2.),
                    ),
                    size(width, (px(height) - px(4.)).max(px(8.))),
                );
                let mut color = hsla(layout.scrollbar_color);
                color.a = if layout.scrollbar_hot {
                    1.
                } else if frame.display_offset > 0 {
                    0.8
                } else {
                    0.45
                };
                window.paint_quad(quad(
                    thumb,
                    width / 2.,
                    color,
                    px(0.),
                    transparent_black(),
                    BorderStyle::Solid,
                ));
            }
        });

        // Typed text and input-method composition reach the view through this handler.
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        let mouse_free = !layout.frame.mode.intersects(TermMode::MOUSE_MODE);
        let style = if layout.link_hovered {
            CursorStyle::PointingHand
        } else if layout.scrollbar_hot || !mouse_free {
            CursorStyle::Arrow
        } else {
            CursorStyle::IBeam
        };
        window.set_cursor_style(style, &layout.hitbox);

        let (view, hitbox) = (self.view.clone(), layout.hitbox.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                view.update(cx, |view, cx| view.mouse_down(event, window, cx));
            }
        });
        let view = self.view.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                view.update(cx, |view, cx| view.mouse_move(event, window, cx));
            }
        });
        let view = self.view.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                view.update(cx, |view, cx| view.mouse_up(event, window, cx));
            }
        });
        let (view, hitbox) = (self.view.clone(), layout.hitbox.clone());
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                view.update(cx, |view, cx| view.scroll_wheel(event, window, cx));
            }
        });
    }
}
