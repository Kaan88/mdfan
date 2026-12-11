//! Still-picture mockups of mdfan, drawn with the owner's UI toolkit (`markdown-shared-rs` at
//! the pin the app uses): a design proposal for a rebuilt interface, not a working program.
//!
//! `cargo run --release` (inside `mockups/`) draws every screen into a [`Bitmap`], with no
//! window, and writes `out/<screen>-<theme><scale>.png`, light and dark, at scale 1 and 1.5.
//! The model is the toolkit's own Purge mockup (`docs/PURGE-MOCKUP.md` there).
//!
//! Nothing here runs: no fan is read or set, no engine is started, and every value is made up.

mod data;
mod screens;
mod ui;

use std::path::{Path, PathBuf};

use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter};
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::tokens;

use crate::data::{H, MIN, W};
use crate::screens::State;
use mdshared_ui::picture::Picture;

/// One screen: its file name, its window size, and what draws it.
type Screen = (
    &'static str,
    (f32, f32),
    fn(&mut Painter, &Palette, f32, f32, Option<&mut Picture>),
);

const SCREENS: [Screen; 12] = [
    ("overview", (W, H), |p, pal, w, h, logo| screens::overview(p, pal, w, h, State::Running, logo)),
    ("overview-stopped", (W, H), |p, pal, w, h, logo| screens::overview(p, pal, w, h, State::Stopped, logo)),
    ("overview-sensor-missing", (W, H), |p, pal, w, h, logo| screens::overview(p, pal, w, h, State::SensorMissing, logo)),
    ("curves", (W, H), screens::curves),
    ("sensors", (W, H), |p, pal, w, h, logo| screens::sensors(p, pal, w, h, false, logo)),
    ("sensors-mix", (W, H), |p, pal, w, h, logo| screens::sensors(p, pal, w, h, true, logo)),
    ("channels", (W, H), screens::channels),
    // The tray flyout is its own small window.
    ("tray", (320.0, 344.0), screens::tray),
    // The same pages at the host's minimum window size.
    ("overview-min", MIN, |p, pal, w, h, logo| screens::overview(p, pal, w, h, State::Running, logo)),
    ("curves-min", MIN, screens::curves),
    ("sensors-min", MIN, |p, pal, w, h, logo| screens::sensors(p, pal, w, h, false, logo)),
    ("channels-min", MIN, screens::channels),
];

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("out")
}

fn main() -> std::io::Result<()> {
    let dir = out_dir();
    std::fs::create_dir_all(&dir)?;
    let mut gfx = Gfx::new();
    // The real app icon; the drawn mark stands in when the asset is missing.
    let mut logo = ui::load_logo();
    if logo.is_none() {
        eprintln!("note: assets/logo/mdfan.png not found; drawing the brand mark instead");
    }
    for (name, (w, h), draw) in SCREENS {
        // The brand teal as the accent, made legible the toolkit's way.
        for (theme, base) in [("light", &LIGHT), ("dark", &DARK)] {
            let pal = tokens::accented(base, ui::TEAL);
            for (suffix, scale) in [("", 1.0_f32), ("-150", 1.5)] {
                let mut bmp = Bitmap::new((w * scale) as u32, (h * scale) as u32);
                let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                draw(&mut p, &pal, w, h, logo.as_mut());
                let path = dir.join(format!("mdfan-{name}-{theme}{suffix}.png"));
                bmp.write_png(&path)?;
                println!("{}", path.display());
            }
        }
    }
    Ok(())
}
