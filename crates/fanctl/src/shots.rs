//! Renders the sections to PNGs, headless: `cargo test -p fanctl -- --ignored shots`. The same
//! `draw_all` a live frame uses, on a bare `Bitmap` + `Painter`, with a demo status block
//! filled in, light and dark, at the default and the minimum window size. No window, no clock,
//! nothing elevated.

#[cfg(test)]
mod render {
    use crate::app::{H, W, FanApp};
    use crate::demo::DemoStatus;
    use crate::shm::StatusSource;
    use fanctl_core::config::Config;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};

    /// A plausible demo status, some ticks in, for the live cells and the graph's markers.
    fn demo_status(app: &mut FanApp) {
        let mut demo = DemoStatus::new(app.edit.clone());
        let mut block = demo.poll().unwrap();
        for _ in 0..12 {
            block = demo.poll().unwrap();
        }
        app.status = Some(block);
    }

    fn render(app: &mut FanApp, section: usize, name: &str, dark: bool, dir: &std::path::Path, size: (f32, f32)) {
        app.section = section;
        demo_status(app);
        app.pal = if dark { mdshared_ui::theme::DARK } else { mdshared_ui::theme::LIGHT };
        let (w, h) = size;
        let mut bmp = Bitmap::new((w * 1.5) as u32, (h * 1.5) as u32);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.5);
        app.draw_all(&mut p, w, h, false, true);
        let path = dir.join(format!("{name}.png"));
        bmp.write_png(&path).unwrap();
        println!("{}", path.display());
    }

    fn app() -> FanApp {
        FanApp::new(
            Config::balanced(),
            false,
            None,
            Box::new(DemoStatus::new(Config::balanced())),
            None,
        )
    }

    #[test]
    #[ignore = "writes the sections' PNGs for visual review"]
    fn shots() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        let min = (760.0, 600.0); // the host's minimum window size
        for (dark, suffix) in [(false, ""), (true, "-dark")] {
            // A fresh app per palette: the widgets' text is synced at construction.
            let mut a = app();
            render(&mut a, 0, &format!("overview{suffix}"), dark, &dir, (W, H));
            render(&mut a, 1, &format!("curves{suffix}"), dark, &dir, (W, H));
            render(&mut a, 2, &format!("sensors{suffix}"), dark, &dir, (W, H));
            // The mix sensor's editor: kind, mix function, source chips, add-source dropdown.
            a.select_sensor(2); // "CPU+GPU Avg", a mix
            render(&mut a, 2, &format!("sensors-mix{suffix}"), dark, &dir, (W, H));
            render(&mut a, 3, &format!("channels{suffix}"), dark, &dir, (W, H));
            // The minimum window size: everything still laid out, nothing over the footer.
            let mut m = app();
            render(&mut m, 0, &format!("overview-min{suffix}"), dark, &dir, min);
            render(&mut m, 1, &format!("curves-min{suffix}"), dark, &dir, min);
            render(&mut m, 2, &format!("sensors-min{suffix}"), dark, &dir, min);
            render(&mut m, 3, &format!("channels-min{suffix}"), dark, &dir, min);
        }
    }
}
