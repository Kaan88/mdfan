use super::*;
use crate::app::T;
use crate::app::question::Leave;
use crate::demo::DemoStatus;
use crate::logic::{MIN_H, MIN_W};
use fanctl_core::board::{BoardIdentity, MSI_MPG_Z790_CARBON_WIFI as BOARD};
use fanctl_core::configurations::Configurations;
use fanctl_core::history::History;
use fanctl_core::status::{AFTER_HOLD, StatusBlock};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// What a test does to the engine, and what the window asked of it.
#[derive(Default)]
struct Wires {
    /// Every hold posted, in order.
    asked: RefCell<Vec<(u8, Option<u8>)>>,
    /// The engine publishes nothing.
    silent: Cell<bool>,
    /// A temperature reached 100 °C: the engine has ended every hold.
    hot: Cell<bool>,
    /// Another program holds fans.
    busy: Cell<bool>,
}

/// The demo's engine on a clock of its own, in a PC whose temperatures follow the fans.
struct Sim {
    demo: DemoStatus,
    ms: u64,
    wires: Rc<Wires>,
}

impl StatusSource for Sim {
    fn board_identity(&self) -> BoardIdentity {
        self.demo.board_identity()
    }

    fn poll(&mut self) -> Option<StatusBlock> {
        self.ms += 1000;
        if self.wires.silent.get() {
            return None;
        }
        let mut block = self.demo.poll()?;
        block.unix_ms = self.ms;
        let slower = |i: usize| (100.0 - block.channels[i].applied_duty) / 100.0;
        let (cpu, gpu) = (68.0 + 14.0 * slower(0) + 6.0 * slower(2) + 3.0 * slower(3), 62.0 + 9.0 * slower(3) + 2.0 * slower(2));
        (block.cpu_package, block.gpu_core) = (cpu, gpu);
        if self.wires.hot.get() {
            for channel in &mut block.channels {
                channel.identify = if channel.held() { AFTER_HOLD } else { channel.identify };
            }
            block.set_message("Holds ended: a temperature reached 100 °C.");
        }
        Some(block)
    }

    fn poll_history(&mut self, _: Option<u32>, _: &mut History) -> bool {
        false
    }

    fn command(&mut self, command: Command) -> Result<(), String> {
        if let Command::Hold(index, duty) = command {
            self.wires.asked.borrow_mut().push((index, duty));
        }
        self.demo.command(command)
    }

    fn turn(&self) -> Result<Option<Exclusive>, String> {
        if self.wires.busy.get() { Err("Another mdfan program is measuring or holding fans.".into()) } else { Ok(None) }
    }

    fn hand_back(&mut self) -> Result<u32, String> {
        Ok(0)
    }
}

struct Bench {
    app: FanApp,
    start: Instant,
    ticks: u64,
    ms: u64,
    wires: Rc<Wires>,
    store: Configurations,
    root: std::path::PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Bench {
    /// On Tune fans' first screen, with the demo's loads and measurements kept in a folder.
    fn new(tag: &str) -> Self {
        Self::at(tag, 1_766_600_000_000)
    }

    /// The same, with the engine's clock at `ms`.
    fn at(tag: &str, ms: u64) -> Self {
        let root = std::env::temp_dir().join(format!("mdfan-tune-fans-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let store = Configurations::new(root.clone());
        let config = Config::example();
        store.initialize(&config).unwrap();
        let wires = Rc::new(Wires::default());
        let sim = Sim { demo: DemoStatus::new(config.clone()), ms, wires: wires.clone() };
        let mut app = FanApp::new(config, false, None, Box::new(sim), None)
            .with_window_settings(None, true)
            .with_configurations(Some(store.clone()), Name::default());
        app.measure.root = Some(root.clone());
        let mut bench = Self { app, start: Instant::now(), ticks: 0, ms, wires, store, root };
        bench.tick();
        bench.app.choose_rail(super::super::RAIL_ID);
        bench.go(FansAction::Open);
        bench
    }

    /// One window tick: a poll, then the run's turn.
    fn tick(&mut self) -> bool {
        self.ticks += 1;
        self.ms += 1000;
        let block = self.app.source.poll();
        self.app.status = block;
        self.app.poll_configurations();
        self.app.step_for_test(block, self.ms);
        self.app.tick_tune_fans(self.start + Duration::from_secs(self.ticks))
    }

    fn ticks(&mut self, count: u32) {
        for _ in 0..count {
            self.tick();
        }
    }

    fn go(&mut self, action: FansAction) {
        assert!(self.app.tune_fans_enabled(action), "{action:?}: {:?}", self.app.tune_fans_ready());
        self.app.configuration_action(T::TuneFans(action));
    }

    fn held(&self) -> usize {
        self.app.status.unwrap().channels.iter().filter(|channel| channel.held()).count()
    }

    fn note(&self) -> String {
        self.app.fans().unwrap().note.as_ref().map_or_else(String::new, |(note, _)| note.clone())
    }

    /// The last thing asked of every header ever held is the end of its hold, and the engine
    /// shows none.
    fn assert_all_ended(&mut self, why: &str) {
        let last: BTreeMap<u8, Option<u8>> = self.wires.asked.borrow().iter().copied().collect();
        assert!(!last.is_empty() && last.values().all(Option::is_none), "{why}: {last:?}");
        self.wires.silent.set(false);
        self.ticks(2);
        assert_eq!(self.held(), 0, "{why}");
    }

    /// Draws the smallest window, and gives the layout it was drawn with.
    fn draw(&mut self) -> crate::app::Layout {
        let mut bmp = Bitmap::new(MIN_W as u32, MIN_H as u32);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        self.app.draw_all(&mut p, (MIN_W, MIN_H), false, true, |_, _| {});
        crate::app::Layout::compute(&mut p, &self.app, MIN_W, MIN_H)
    }
}

/// Hands every screen to `render` with its name, for the headless screenshots.
pub(crate) fn tune_fans_shots(mut render: impl FnMut(&mut FanApp, &str)) {
    let mut bench = Bench::at("shots", crate::logic::unix_now_ms());
    render(&mut bench.app, "tune-fans");
    bench.go(FansAction::Start);
    bench.ticks(400);
    render(&mut bench.app, "tune-fans-running");
    bench.app.configuration_action(T::ConfigCancel);
    assert!(bench.app.question.is_some());
    render(&mut bench.app, "tune-fans-leave");
    bench.app.answer_leave(false);
    while bench.app.tuning_fans() {
        bench.tick();
        assert!(bench.ticks < 40_000, "the run never ended");
    }
    bench.go(FansAction::Save(0));
    render(&mut bench.app, "tune-fans-results");
}

#[test]
fn a_whole_run_maps_every_load_and_offers_three_configurations_to_save() {
    let mut bench = Bench::new("whole");
    bench.draw();
    // One load for the CPU and one for the GPU, until the user chooses others.
    bench.go(FansAction::Load(3));
    assert_eq!(bench.app.chosen_loads().collect::<Vec<_>>(), [1, 2, 3]);
    bench.go(FansAction::Load(3));
    let loads: Vec<usize> = bench.app.chosen_loads().collect();
    assert_eq!(loads, [1, 2]);
    let pump = bench.app.load_plan("x").unwrap().groups.iter().position(|group| group.headers == [1]).expect("the pump is stepped too");
    assert!(bench.app.load_plan("x").unwrap().groups[pump].steps.iter().all(|duty| *duty >= 50));

    bench.go(FansAction::Start);
    assert!(bench.app.tuning_fans());
    assert_eq!(bench.held(), 0, "nothing is held before the load works");
    let mut pages = 0;
    while bench.app.tuning_fans() {
        bench.tick();
        if bench.ticks == 400 {
            assert!(bench.held() > 3);
            bench.draw();
            assert_eq!(super::awake::HELD.get(), 1, "Windows is kept from sleeping");
            // It goes on when another page is shown, and asks nothing.
            bench.app.choose_rail(Page::Overview.index() as u32);
            assert!(bench.app.question.is_none() && !bench.app.configurations_open());
            pages += 1;
        }
        assert!(bench.ticks < 40_000, "the run never ended");
    }
    assert_eq!((pages, super::awake::HELD.get()), (1, 0));
    bench.assert_all_ended("a finished run");
    assert!(bench.app.take_tune_fans_end() && !bench.app.take_tune_fans_end(), "told once");
    assert!(bench.wires.asked.borrow().iter().all(|(index, duty)| *index != 1 || duty.is_none_or(|duty| duty >= 50)), "the pump keeps its minimum");

    // Both maps are on disk, and the results are on the screen.
    assert_eq!(Maps::load(&bench.root, BOARD).unwrap().loads().iter().map(|map| map.load.as_str()).collect::<std::collections::BTreeSet<_>>(),
        loads.iter().map(|load| LOADS[*load]).collect());
    bench.app.choose_rail(super::super::RAIL_ID);
    bench.tick();
    let layout = bench.draw();
    assert!(layout.configurations.scroll_max > 0.0, "the results do not fit the smallest window");
    assert_eq!(bench.app.scroll_tune_fans(&layout, 250.0), Some(true));
    assert_eq!(bench.app.scroll_tune_fans(&layout, 90_000.0), Some(true));
    assert_eq!(bench.app.scroll_tune_fans(&layout, 1.0), Some(false), "at the end");
    bench.draw();

    // Saving adds a configuration under a free name. The active one stays as it was.
    let before = bench.store.contents(&Name::default()).unwrap();
    bench.go(FansAction::Save(0));
    assert!(bench.note().starts_with("Saved Silent."), "{}", bench.note());
    assert!(!bench.app.tune_fans_enabled(FansAction::Save(0)), "once");
    bench.go(FansAction::Save(2));
    let names = |bench: &Bench| bench.store.list().unwrap().iter().map(Name::to_string).collect::<Vec<_>>();
    assert_eq!(names(&bench), ["Cool", "Default", "Silent"]);
    assert_eq!((bench.store.active().unwrap(), bench.store.contents(&Name::default()).unwrap()), (Name::default(), before));
    for name in bench.store.list().unwrap() {
        bench.store.load(&name, Some(BOARD)).unwrap();
    }
    // Opened again, the stored maps give them without a run, and a second save another name.
    bench.app.configuration_action(T::ConfigCancel);
    bench.app.configuration_action(T::ConfigCancel);
    bench.go(FansAction::Open);
    bench.go(FansAction::Results);
    bench.go(FansAction::Save(0));
    assert_eq!(names(&bench), ["Cool", "Default", "Silent", "Silent 2"]);
}

/// A run with its first step under way.
fn running(tag: &str) -> Bench {
    let mut bench = Bench::new(tag);
    bench.go(FansAction::Start);
    bench.ticks(200);
    assert!(bench.held() > 3 && bench.app.tuning_fans());
    assert!(!bench.app.measure_enabled(T::MeasureAll) && !bench.app.identify_busy());
    bench
}

#[test]
fn every_way_out_of_a_run_ends_its_holds() {
    type Out = fn(&mut Bench);
    let ways: [(&str, Out, &str); 9] = [
        ("Stop", |bench| bench.go(FansAction::Stop), "Stopped."),
        ("Back", |bench| {
            // It asks first, and the run goes on until the answer.
            bench.app.configuration_action(T::ConfigCancel);
            assert!(bench.app.question.is_some());
            bench.draw();
            bench.tick();
            bench.app.answer_leave(false);
            assert!(bench.app.tuning_fans());
            bench.app.configuration_action(T::ConfigCancel);
            bench.app.answer_leave(true);
        }, "Stopped."),
        ("closing the window", |bench| {
            bench.app.go_to_page(Page::Curves);
            assert!(bench.app.ask_before_close(false));
            bench.draw();
            assert!(bench.app.answer_leave(true), "the window may close");
            bench.app.stop_tune_fans();
        }, "Stopped."),
        ("Pause", |bench| {
            bench.app.source.command(Command::Pause).unwrap();
            bench.ticks(3);
        }, "the engine ended the hold"),
        ("another configuration", |bench| {
            let other = Name::parse("Other").unwrap();
            bench.store.create(&other, &Config { poll_interval_ms: 1500, ..Config::example() }).unwrap();
            bench.store.select(&other, None).unwrap();
            bench.tick();
        }, "The active configuration changed."),
        ("applying an edit", |bench| {
            bench.app.go_to_page(Page::Curves);
            bench.app.edit.poll_interval_ms = 1700;
            bench.app.after_edit();
            assert!(bench.app.ask_to_leave(Leave::Apply));
            bench.app.answer_leave(true);
            assert!(bench.app.pending.is_empty());
        }, "Stopped."),
        ("an import", |bench| {
            let json = br#"{"FanControl":{"FanCurves":[],"Controls":[]}}"#;
            bench.app.show_import(fanctl_core::fancontrol_import::from_json(json, Some(BOARD)));
            bench.app.finish_import(true);
            assert!(bench.app.question.is_some() && bench.app.tuning_fans(), "it asks first");
            bench.draw();
            bench.app.answer_leave(true);
            assert_eq!(bench.app.page, Page::Curves, "the import is there to review, and Tune fans is closed");
        }, ""),
        ("a silent engine", |bench| {
            bench.wires.silent.set(true);
            bench.ticks(7);
            assert!(bench.app.tuning_fans(), "a torn status is no reason yet");
            bench.ticks(3);
        }, "publishes no status"),
        ("100 °C", |bench| {
            bench.wires.hot.set(true);
            bench.tick();
            bench.wires.hot.set(false);
        }, "a temperature reached 100 °C"),
    ];
    for (at, (why, out, note)) in ways.into_iter().enumerate() {
        let mut bench = running(&format!("out{at}"));
        out(&mut bench);
        assert!(!bench.app.tuning_fans(), "{why}: no other load starts");
        assert_eq!(super::awake::HELD.get(), 0, "{why}");
        assert!(bench.app.question.is_none(), "{why}");
        assert!(bench.note().contains(note), "{why}: {}", bench.note());
        bench.assert_all_ended(why);
    }
}

#[test]
fn a_load_that_fails_gives_way_to_the_next_one() {
    struct Bad;
    impl Load for Bad {
        fn check(&mut self) -> Result<u64, &'static str> {
            Err("The load ended early.")
        }
    }
    let mut bench = running("loads");
    let count = bench.app.fans().unwrap().active.as_ref().unwrap().items.len();
    assert!(count >= 2);
    for left in (0..count).rev() {
        bench.app.fans_mut().unwrap().active.as_mut().unwrap().current.as_mut().unwrap().load = Box::new(Bad);
        bench.tick();
        assert_eq!(bench.app.tuning_fans(), left > 0);
        if left > 0 {
            bench.ticks(20);
        }
        bench.draw();
    }
    assert_eq!(bench.note().matches("was not measured: The load ended early.").count(), count, "{}", bench.note());
    bench.assert_all_ended("no load worked");
    assert!(bench.app.fans().unwrap().results.is_none(), "nothing was measured");
}

#[test]
fn a_run_waits_for_its_turn_and_for_fans_on_their_curves() {
    let mut bench = Bench::new("turn");
    bench.wires.busy.set(true);
    bench.go(FansAction::Start);
    assert!(!bench.app.tuning_fans());
    assert!(bench.note().starts_with("Another mdfan program"), "{}", bench.note());
    bench.wires.busy.set(false);
    bench.app.status.as_mut().unwrap().channels[2].identify = AFTER_HOLD;
    assert!(bench.app.tune_fans_ready().unwrap_err().contains("held"));
    bench.tick();
    bench.go(FansAction::Start);
    assert!(bench.app.tuning_fans());
    bench.app.stop_tune_fans();
}

#[test]
fn a_map_that_cannot_be_stored_is_news_and_leaves_the_file() {
    let mut bench = Bench::new("store");
    let path = bench.root.join(fanctl_core::cooling_map::FILE);
    std::fs::write(&path, "not json").unwrap();
    let readings = vec![fanctl_core::cooling_map::Reading { duty: 100, cpu: 70.0, gpu: None, rpm: None, settled: true, seconds: 90 }];
    let group = fanctl_core::cooling_map::GroupMap { name: "Rear".into(), headers: vec![2], readings, limited: false };
    let map = LoadMap { load: "CPU load".into(), unix_s: 5, limit_c: 90.0, groups: vec![group] };
    assert!(bench.app.store_map(map.clone()).unwrap().contains("lasts until mdfan closes"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    assert_eq!(bench.app.fans().unwrap().maps.get("CPU load"), Some(&map));
    // Opening the page again keeps it, and the next map that can be stored takes it along.
    bench.app.load_maps();
    assert_eq!(bench.app.fans().unwrap().maps.get("CPU load"), Some(&map));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(bench.app.store_map(LoadMap { load: "GPU load".into(), ..map.clone() }), None);
    let stored = Maps::load(&bench.root, bench.app.description().unwrap()).unwrap();
    assert_eq!(stored.loads().iter().map(|map| map.load.as_str()).collect::<Vec<_>>(), ["CPU load", "GPU load"]);
    // A newer one of the same load in the file wins over one that was never stored.
    std::fs::write(&path, "not json").unwrap();
    assert!(bench.app.store_map(LoadMap { unix_s: 6, ..map.clone() }).is_some());
    std::fs::remove_file(&path).unwrap();
    let newer = LoadMap { unix_s: 7, ..map };
    Maps::update(&bench.root, bench.app.description().unwrap(), |maps| maps.set(newer.clone())).unwrap();
    bench.app.load_maps();
    assert_eq!(bench.app.fans().unwrap().maps.get("CPU load"), Some(&newer));
}

#[test]
fn a_missing_tool_leaves_the_other_loads_as_they_were_chosen() {
    let tool = || Some(std::path::PathBuf::from("tool"));
    let planned = |tools: Tools, gpu: bool, [rust_build, cpu_render, gpu_render, combined]: [bool; 4]| {
        tools.plan(gpu, &Tuning { rust_build, cpu_render, gpu_render, combined, ..Tuning::default() }).map(|task| task.is_some())
    };
    for choice in 0..16_u8 {
        let chosen = [0, 1, 2, 3].map(|i| choice >> i & 1 == 1);
        for (rustc, blender, gpu) in [(true, true, true), (false, true, true), (true, false, true), (false, false, true), (true, true, false)] {
            let tools = Tools { rustc: tool().filter(|_| rustc), blender: tool().filter(|_| blender) };
            let can = [rustc, true, blender && gpu, blender && gpu];
            assert_eq!(planned(tools, gpu, chosen), [0, 1, 2, 3].map(|i| chosen[i] && can[i]), "{chosen:?} rustc {rustc} blender {blender} gpu {gpu}");
        }
    }
}

#[test]
fn the_question_goes_away_with_the_run_and_an_accepted_import_is_kept() {
    let mut bench = running("question");
    assert!(bench.app.ask_to_leave(Leave::Close));
    bench.wires.hot.set(true);
    bench.tick();
    bench.wires.hot.set(false);
    assert!(!bench.app.tuning_fans() && bench.app.question.is_none());
    assert!(bench.app.take_tune_fans_end(), "a run that ended by itself is announced");

    let mut bench = running("question-import");
    let json = br#"{"FanControl":{"FanCurves":[{"Name":"Flat","Percent":42}],"Controls":[]}}"#;
    bench.app.show_import(fanctl_core::fancontrol_import::from_json(json, Some(BOARD)));
    bench.app.finish_import(true);
    assert!(bench.app.question.is_some() && bench.app.pending.is_empty(), "nothing is staged yet");
    bench.wires.hot.set(true);
    bench.tick();
    assert!(bench.app.question.is_none() && bench.app.import_dialog.is_some(), "the import is back for review");
    bench.app.finish_import(true);
    assert_eq!((bench.app.page, bench.app.edit.profiles[0].name.as_str()), (Page::Curves, "Flat"));

    // One the user stops is not announced.
    let mut bench = running("question-stop");
    bench.go(FansAction::Stop);
    assert!(!bench.app.take_tune_fans_end());
}

#[test]
fn the_question_draws_two_reachable_buttons_in_the_smallest_window() {
    let mut bench = running("question-buttons");
    bench.app.configuration_action(T::ConfigCancel);
    bench.draw();
    let [keep, stop] = bench.app.question.as_ref().unwrap().buttons();
    assert!(keep.w > 0.0 && stop.w > 0.0 && !crate::logic::overlaps(keep, stop));
    assert!(keep.right() <= MIN_W && keep.bottom() <= MIN_H);
    // The keyboard stays inside.
    for expected in [T::LeaveKeep, T::LeaveStop, T::LeaveKeep] {
        assert_eq!(bench.app.focus.focused(), Some(expected));
        bench.app.focus.tab(false);
    }
}

#[test]
fn times_and_limits_read_as_the_user_expects() {
    assert_eq!([60, 301, 3_600, 5_700].map(about), ["about 5 min", "about 10 min", "about 1 h", "about 1 h 35 min"]);
    let (min, max) = STEP_LIMITS;
    assert_eq!((limit_after(min, FansAction::Less), limit_after(max, FansAction::More)), (None, None));
    assert_eq!((limit_after(90, FansAction::Less), limit_after(90, FansAction::More)), (Some(85), Some(95.min(max))));
    let names = ["Silent", "Silent 2"].map(|name| Name::parse(name).unwrap());
    assert_eq!(free_name("Silent", &names).unwrap().as_str(), "Silent 3");
}
