//! Box-drawing and block characters as geometry in device pixels.
//!
//! Font glyphs for these rarely fill the cell exactly, which leaves gaps in frames.
//! Drawing them ourselves on whole pixels makes neighbouring cells join.

/// A filled shape inside one cell; coordinates are device pixels from the cell's top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Prim {
    Rect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        /// Opacity, below 1 for the shade characters.
        alpha: f32,
    },
    /// Quarter circle joining two arms: `right` and `down` tell which ones.
    Arc {
        right: bool,
        down: bool,
        thickness: i32,
    },
}

const NONE: u8 = 0;
const HEAVY: u8 = 2;
const DOUBLE: u8 = 3;

/// Arms of U+2500..=U+257F as nibbles: left, up, right, down. Zero means "handled elsewhere".
#[rustfmt::skip]
const ARMS: [u16; 128] = [
    0x1010, 0x2020, 0x0101, 0x0202, 0, 0, 0, 0, 0, 0, 0, 0, 0x0011, 0x0021, 0x0012, 0x0022,
    0x1001, 0x2001, 0x1002, 0x2002, 0x0110, 0x0120, 0x0210, 0x0220,
    0x1100, 0x2100, 0x1200, 0x2200, 0x0111, 0x0121, 0x0211, 0x0112,
    0x0212, 0x0221, 0x0122, 0x0222, 0x1101, 0x2101, 0x1201, 0x1102,
    0x1202, 0x2201, 0x2102, 0x2202, 0x1011, 0x2011, 0x1021, 0x2021,
    0x1012, 0x2012, 0x1022, 0x2022, 0x1110, 0x2110, 0x1120, 0x2120,
    0x1210, 0x2210, 0x1220, 0x2220, 0x1111, 0x2111, 0x1121, 0x2121,
    0x1211, 0x1112, 0x1212, 0x2211, 0x1221, 0x2112, 0x1122, 0x2221,
    0x2122, 0x2212, 0x1222, 0x2222, 0, 0, 0, 0,
    0x3030, 0x0303, 0x0031, 0x0013, 0x0033, 0x3001, 0x1003, 0x3003,
    0x0130, 0x0310, 0x0330, 0x3100, 0x1300, 0x3300, 0x0131, 0x0313,
    0x0333, 0x3101, 0x1303, 0x3303, 0x3031, 0x1013, 0x3033, 0x3130,
    0x1310, 0x3330, 0x3131, 0x1313, 0x3333, 0, 0, 0,
    0, 0, 0, 0, 0x1000, 0x0100, 0x0010, 0x0001, 0x2000, 0x0200, 0x0020, 0x0002,
    0x1020, 0x0102, 0x2010, 0x0201,
];

/// Whether [`build`] draws this character.
pub(crate) fn supported(c: char) -> bool {
    match c as u32 {
        // Diagonals stay with the font.
        0x2571..=0x2573 => false,
        0x2500..=0x259F => true,
        _ => false,
    }
}

/// Line thickness for a cell of the given height, in device pixels.
pub(crate) fn light_thickness(cell_height: i32) -> i32 {
    ((cell_height as f32 / 18.).round() as i32).max(1)
}

/// Shapes for `c` in a cell of `w` x `h` device pixels with light lines `t` thick.
pub(crate) fn build(c: char, w: i32, h: i32, t: i32) -> Vec<Prim> {
    let code = c as u32;
    let mut out = Vec::new();
    let mut rect = |x0: i32, y0: i32, x1: i32, y1: i32| {
        let (x0, y0, x1, y1) = (
            x0.clamp(0, w),
            y0.clamp(0, h),
            x1.clamp(0, w),
            y1.clamp(0, h),
        );
        if x1 > x0 && y1 > y0 {
            out.push(Prim::Rect {
                x0,
                y0,
                x1,
                y1,
                alpha: 1.,
            });
        }
    };
    let (cx, cy) = (w / 2, h / 2);

    match code {
        0x2504..=0x250B | 0x254C..=0x254F => {
            let (dashes, heavy, vertical) = match code {
                0x2504 => (3, false, false),
                0x2505 => (3, true, false),
                0x2506 => (3, false, true),
                0x2507 => (3, true, true),
                0x2508 => (4, false, false),
                0x2509 => (4, true, false),
                0x250A => (4, false, true),
                0x250B => (4, true, true),
                0x254C => (2, false, false),
                0x254D => (2, true, false),
                0x254E => (2, false, true),
                _ => (2, true, true),
            };
            let th = if heavy { 2 * t } else { t };
            let length = if vertical { h } else { w };
            let gap = t.max(length / (dashes * 4)).max(1);
            for i in 0..dashes {
                let from = length * i / dashes + gap / 2;
                let to = length * (i + 1) / dashes - (gap - gap / 2);
                if vertical {
                    rect(lo(cx, th), from, lo(cx, th) + th, to);
                } else {
                    rect(from, lo(cy, th), to, lo(cy, th) + th);
                }
            }
        }
        0x256D..=0x2570 => {
            let (right, down) = match code {
                0x256D => (true, true),
                0x256E => (false, true),
                0x256F => (false, false),
                _ => (true, false),
            };
            out.push(Prim::Arc {
                right,
                down,
                thickness: t,
            });
        }
        0x2500..=0x257F => {
            let arms = ARMS[(code - 0x2500) as usize];
            let [l, u, r, d] = [
                (arms >> 12) as u8 & 0xf,
                (arms >> 8) as u8 & 0xf,
                (arms >> 4) as u8 & 0xf,
                arms as u8 & 0xf,
            ];
            let thick = |weight: u8| match weight {
                NONE => 0,
                HEAVY => 2 * t,
                _ => t,
            };
            // Edges of the two strokes of a double line around centre `c`.
            let dbl = |c: i32| {
                let mid = lo(c, t);
                (mid - t, mid, mid + t, mid + 2 * t)
            };
            let (xn0, xn1, xp0, xp1) = dbl(cx);
            let (yn0, yn1, yp0, yp1) = dbl(cy);
            let vt = thick(u).max(thick(d));
            let ht = thick(l).max(thick(r));

            // Horizontal arms.
            for (weight, left_arm) in [(l, true), (r, false)] {
                match weight {
                    NONE => {}
                    DOUBLE => {
                        // (stroke top, stroke bottom, arm on the stroke's side, arm on the other side)
                        for (y0, y1, near, far) in [(yn0, yn1, u, d), (yp0, yp1, d, u)] {
                            let (stop_near, stop_far, stop_mid) = if left_arm {
                                (xn1, xp1, lo(cx, t) + t)
                            } else {
                                (xp0, xn0, lo(cx, t))
                            };
                            let stop = if near == DOUBLE {
                                stop_near
                            } else if far == DOUBLE {
                                stop_far
                            } else {
                                stop_mid
                            };
                            if left_arm {
                                rect(0, y0, stop, y1);
                            } else {
                                rect(stop, y0, w, y1);
                            }
                        }
                    }
                    weight => {
                        let th = thick(weight);
                        let (y0, y1) = (lo(cy, th), lo(cy, th) + th);
                        let opposite = if left_arm { r } else { l };
                        // Reach the far stroke of a double vertical when this arm forms a corner.
                        let through = u == DOUBLE && d == DOUBLE;
                        let corner = (u == DOUBLE || d == DOUBLE) && opposite == NONE && !through;
                        if left_arm {
                            let stop = if corner {
                                xp1
                            } else if through && opposite == NONE {
                                xn1
                            } else {
                                lo(cx, vt.max(1)) + vt.max(1)
                            };
                            rect(0, y0, stop, y1);
                        } else {
                            let stop = if corner {
                                xn0
                            } else if through && opposite == NONE {
                                xp0
                            } else {
                                lo(cx, vt.max(1))
                            };
                            rect(stop, y0, w, y1);
                        }
                    }
                }
            }

            // Vertical arms.
            for (weight, up_arm) in [(u, true), (d, false)] {
                match weight {
                    NONE => {}
                    DOUBLE => {
                        for (x0, x1, near, far) in [(xn0, xn1, l, r), (xp0, xp1, r, l)] {
                            let (stop_near, stop_far, stop_mid) = if up_arm {
                                (yn1, yp1, lo(cy, t) + t)
                            } else {
                                (yp0, yn0, lo(cy, t))
                            };
                            let stop = if near == DOUBLE {
                                stop_near
                            } else if far == DOUBLE {
                                stop_far
                            } else {
                                stop_mid
                            };
                            if up_arm {
                                rect(x0, 0, x1, stop);
                            } else {
                                rect(x0, stop, x1, h);
                            }
                        }
                    }
                    weight => {
                        let th = thick(weight);
                        let (x0, x1) = (lo(cx, th), lo(cx, th) + th);
                        let opposite = if up_arm { d } else { u };
                        let through = l == DOUBLE && r == DOUBLE;
                        let corner = (l == DOUBLE || r == DOUBLE) && opposite == NONE && !through;
                        if up_arm {
                            let stop = if corner {
                                yp1
                            } else if through && opposite == NONE {
                                yn1
                            } else {
                                lo(cy, ht.max(1)) + ht.max(1)
                            };
                            rect(x0, 0, x1, stop);
                        } else {
                            let stop = if corner {
                                yn0
                            } else if through && opposite == NONE {
                                yp0
                            } else {
                                lo(cy, ht.max(1))
                            };
                            rect(x0, stop, x1, h);
                        }
                    }
                }
            }
        }
        // Block elements.
        0x2580 => rect(0, 0, w, eighth(h, 4)),
        0x2581..=0x2588 => rect(0, eighth(h, 8 - (code - 0x2580) as i32), w, h),
        0x2589..=0x258F => rect(0, 0, eighth(w, (0x2590 - code) as i32), h),
        0x2590 => rect(eighth(w, 4), 0, w, h),
        0x2591..=0x2593 => {
            out.push(Prim::Rect {
                x0: 0,
                y0: 0,
                x1: w,
                y1: h,
                alpha: 0.25 * (code - 0x2590) as f32,
            });
        }
        0x2594 => rect(0, 0, w, eighth(h, 1)),
        0x2595 => rect(w - eighth(w, 1), 0, w, h),
        0x2596..=0x259F => {
            // Quadrants: bit 0 upper left, 1 upper right, 2 lower left, 3 lower right.
            let bits: u8 = match code {
                0x2596 => 0b0100,
                0x2597 => 0b1000,
                0x2598 => 0b0001,
                0x2599 => 0b1101,
                0x259A => 0b1001,
                0x259B => 0b0111,
                0x259C => 0b1011,
                0x259D => 0b0010,
                0x259E => 0b0110,
                _ => 0b1110,
            };
            let (mx, my) = (eighth(w, 4), eighth(h, 4));
            if bits & 1 != 0 {
                rect(0, 0, mx, my);
            }
            if bits & 2 != 0 {
                rect(mx, 0, w, my);
            }
            if bits & 4 != 0 {
                rect(0, my, mx, h);
            }
            if bits & 8 != 0 {
                rect(mx, my, w, h);
            }
        }
        _ => {}
    }
    out
}

/// Left (or top) edge of a stroke `t` thick centred on `c`.
pub(crate) fn lo(c: i32, t: i32) -> i32 {
    c - t / 2
}

fn eighth(size: i32, n: i32) -> i32 {
    (size as f32 * n as f32 / 8.).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: i32 = 10;
    const H: i32 = 21;

    fn rects(c: char) -> Vec<(i32, i32, i32, i32)> {
        build(c, W, H, 1)
            .into_iter()
            .map(|p| match p {
                Prim::Rect { x0, y0, x1, y1, .. } => (x0, y0, x1, y1),
                Prim::Arc { .. } => panic!("arc"),
            })
            .collect()
    }

    /// Pixels covered on each edge of the cell: left, top, right, bottom.
    fn edges(c: char) -> [Vec<i32>; 4] {
        let mut out: [Vec<i32>; 4] = Default::default();
        for (x0, y0, x1, y1) in rects(c) {
            if x0 == 0 {
                out[0].extend(y0..y1);
            }
            if y0 == 0 {
                out[1].extend(x0..x1);
            }
            if x1 == W {
                out[2].extend(y0..y1);
            }
            if y1 == H {
                out[3].extend(x0..x1);
            }
        }
        for edge in &mut out {
            edge.sort();
            edge.dedup();
        }
        out
    }

    #[test]
    fn table_covers_the_block() {
        assert!(supported('─') && supported('╬') && supported('█') && supported('▟'));
        assert!(!supported('╱') && !supported('a') && !supported('▲'));
        for code in 0x2500..=0x259Fu32 {
            let c = char::from_u32(code).unwrap();
            if supported(c) {
                assert!(!build(c, W, H, 1).is_empty(), "nothing drawn for {c}");
            }
        }
    }

    #[test]
    fn horizontal_and_vertical_lines_span_the_cell() {
        assert_eq!(edges('─')[0], edges('─')[2]);
        assert_eq!(edges('─')[0], vec![10]);
        assert_eq!(edges('│')[1], vec![5]);
        assert_eq!(edges('│')[1], edges('│')[3]);
        assert_eq!(edges('━')[0].len(), 2);
    }

    #[test]
    fn neighbours_join_without_gaps() {
        // Every character that has an arm must touch that edge exactly where the plain line does.
        let h_line = edges('─')[0].clone();
        let v_line = edges('│')[1].clone();
        for (c, [l, u, r, d]) in [
            ('┌', [false, false, true, true]),
            ('┐', [true, false, false, true]),
            ('└', [false, true, true, false]),
            ('┘', [true, true, false, false]),
            ('├', [false, true, true, true]),
            ('┤', [true, true, false, true]),
            ('┬', [true, false, true, true]),
            ('┴', [true, true, true, false]),
            ('┼', [true, true, true, true]),
        ] {
            let e = edges(c);
            assert_eq!(e[0], if l { h_line.clone() } else { vec![] }, "{c} left");
            assert_eq!(e[1], if u { v_line.clone() } else { vec![] }, "{c} up");
            assert_eq!(e[2], if r { h_line.clone() } else { vec![] }, "{c} right");
            assert_eq!(e[3], if d { v_line.clone() } else { vec![] }, "{c} down");
        }
    }

    #[test]
    fn double_lines_join() {
        let h = edges('═')[0].clone();
        let v = edges('║')[1].clone();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1] - h[0], 2);
        for (c, [l, u, r, d]) in [
            ('╔', [false, false, true, true]),
            ('╗', [true, false, false, true]),
            ('╚', [false, true, true, false]),
            ('╝', [true, true, false, false]),
            ('╠', [false, true, true, true]),
            ('╣', [true, true, false, true]),
            ('╦', [true, false, true, true]),
            ('╩', [true, true, true, false]),
            ('╬', [true, true, true, true]),
        ] {
            let e = edges(c);
            assert_eq!(e[0], if l { h.clone() } else { vec![] }, "{c} left");
            assert_eq!(e[1], if u { v.clone() } else { vec![] }, "{c} up");
            assert_eq!(e[2], if r { h.clone() } else { vec![] }, "{c} right");
            assert_eq!(e[3], if d { v.clone() } else { vec![] }, "{c} down");
        }
    }

    #[test]
    fn corner_strokes_meet() {
        // The corner pixel of ┌ is covered, and nothing is drawn towards the missing arms.
        let covered = |c: char, x: i32, y: i32| {
            rects(c)
                .iter()
                .any(|(x0, y0, x1, y1)| (*x0..*x1).contains(&x) && (*y0..*y1).contains(&y))
        };
        assert!(covered('┌', 5, 10));
        assert!(!covered('┌', 4, 10));
        assert!(!covered('┌', 5, 9));
        // Outer corner of the double frame.
        assert!(covered('╔', 4, 9));
        assert!(covered('╔', 6, 11));
        // The gap between the two strokes stays empty.
        assert!(!covered('╔', 5, 10));
        assert!(!covered('═', 3, 10));
    }

    #[test]
    fn blocks_fill_the_right_part() {
        assert_eq!(rects('█'), vec![(0, 0, W, H)]);
        assert_eq!(rects('▀'), vec![(0, 0, W, 11)]);
        assert_eq!(rects('▄'), vec![(0, 11, W, H)]);
        assert_eq!(rects('▌'), vec![(0, 0, 5, H)]);
        assert_eq!(rects('▐'), vec![(5, 0, W, H)]);
        // Upper and lower halves tile the cell.
        assert_eq!(rects('▀')[0].3, rects('▄')[0].1);
        assert_eq!(rects('▚').len(), 2);
        match build('▒', W, H, 1)[0] {
            Prim::Rect { alpha, .. } => assert_eq!(alpha, 0.5),
            _ => panic!(),
        }
    }

    #[test]
    fn rounded_corners_are_arcs() {
        assert_eq!(
            build('╭', W, H, 2),
            vec![Prim::Arc {
                right: true,
                down: true,
                thickness: 2
            }]
        );
    }

    #[test]
    fn thickness_scales_with_cell() {
        assert_eq!(light_thickness(17), 1);
        assert_eq!(light_thickness(26), 1);
        assert_eq!(light_thickness(28), 2);
        assert_eq!(light_thickness(40), 2);
    }
}
