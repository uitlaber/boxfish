//! Writes `assets/logo/boxfish.ico` from the two SVG files next to it, and
//! `menu-bar.png`, the icon of the macOS menu bar, from its own SVG:
//! `cargo run -p boxfish --example make_icon`.
//!
//! Every size is rendered from its SVG on its own. Sizes below 256 are stored
//! as 32-bit bitmaps, which every Windows icon reader takes, and 256 as PNG.
//!
//! With a folder, `-- <name>.iconset`, writes the pictures of the macOS icon
//! there instead; `iconutil` makes an .icns of them. See scripts/macos-app.sh.

use resvg::{tiny_skia, usvg};

const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
/// Up to this size the drawing made for small icons is used.
const SMALL: u32 = 24;

fn render(svg: &str, size: u32) -> tiny_skia::Pixmap {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).expect("the logo parses");
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("the size is not zero");
    let scale = size as f32 / tree.size().width();
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap
}

/// An icon image without a file header: rows go bottom up, in BGRA with
/// straight alpha, followed by the 1-bit mask of transparent pixels.
fn bitmap(pixmap: &tiny_skia::Pixmap) -> Vec<u8> {
    let size = pixmap.width();
    let mut out = Vec::new();
    // BITMAPINFOHEADER; the height counts the picture and the mask.
    for field in [40, size, size * 2] {
        out.extend(field.to_le_bytes());
    }
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend([0; 24]);
    let rows = pixmap.pixels().chunks(size as usize);
    for pixel in rows.clone().rev().flatten() {
        let color = pixel.demultiply();
        out.extend([color.blue(), color.green(), color.red(), color.alpha()]);
    }
    let stride = size.div_ceil(32) as usize * 4;
    for row in rows.rev() {
        let mut mask = vec![0u8; stride];
        for (x, pixel) in row.iter().enumerate() {
            if pixel.alpha() == 0 {
                mask[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend(mask);
    }
    out
}

/// The part of a macOS icon the logo takes: the system leaves a margin around
/// its own icons too.
const MAC_SHARE: f32 = 0.86;

fn iconset(folder: &std::path::Path, large: &str, small: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    for side in [16, 32, 128, 256, 512] {
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let size = side * scale;
            let logo = (size as f32 * MAC_SHARE).round() as u32;
            let logo = render(if size <= SMALL { small } else { large }, logo);
            let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("the size is not zero");
            let margin = ((size - logo.width()) / 2) as i32;
            pixmap.draw_pixmap(
                margin,
                margin,
                logo.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                tiny_skia::Transform::identity(),
                None,
            );
            let png = pixmap.encode_png().expect("a PNG in memory");
            std::fs::write(folder.join(format!("icon_{side}x{side}{suffix}.png")), png)?;
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/logo");
    let large = std::fs::read_to_string(folder.join("boxfish.svg"))?;
    let small = std::fs::read_to_string(folder.join("boxfish-small.svg"))?;
    if let Some(folder) = std::env::args_os().nth(1) {
        return iconset(std::path::Path::new(&folder), &large, &small);
    }
    // 18 points on a Retina screen.
    let menu_bar = std::fs::read_to_string(folder.join("menu-bar.svg"))?;
    let png = render(&menu_bar, 36).encode_png().expect("a PNG in memory");
    std::fs::write(folder.join("menu-bar.png"), png)?;
    let images: Vec<(u32, Vec<u8>)> = SIZES
        .iter()
        .map(|&size| {
            let pixmap = render(if size <= SMALL { &small } else { &large }, size);
            let data = if size < 256 {
                bitmap(&pixmap)
            } else {
                pixmap.encode_png().expect("a PNG in memory")
            };
            (size, data)
        })
        .collect();

    // ICONDIR, one ICONDIRENTRY per image, then the images.
    let mut ico = Vec::new();
    for field in [0, 1, images.len() as u16] {
        ico.extend(field.to_le_bytes());
    }
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, data) in &images {
        // 0 stands for 256.
        let side = (size % 256) as u8;
        ico.extend([side, side, 0, 0]);
        ico.extend(1u16.to_le_bytes());
        ico.extend(32u16.to_le_bytes());
        ico.extend((data.len() as u32).to_le_bytes());
        ico.extend(offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in images {
        ico.extend(data);
    }
    std::fs::write(folder.join("boxfish.ico"), ico)
}
