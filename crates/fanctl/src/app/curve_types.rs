//! Editors for parameterized curves. A new curve is always unassigned.
use super::{FanApp, Layout, T, ui};
use fanctl_core::config::{Curve, Operation};
use mdshared_ui::controls::number::NumberField;
use mdshared_ui::dropdown::{Dropdown, draw_dropdown};
use mdshared_ui::gfx::{Face, Painter, Rect};

pub(super) const SENSOR_TYPES: [(usize, &str); 6] = [
    (0, "Time average"),
    (1, "Exponential average"),
    (2, "Mix of sensors"),
    (3, "Offset"),
    (4, "File"),
    (5, "Offset (%)"),
];
const TYPES: [&str; 7] = ["Graph", "Flat", "Linear", "Trigger", "Auto", "Sync", "Mix"];

impl FanApp {
    pub(super) fn new_curve_type(&mut self, choice: usize) {
        let count = self.edit.profiles.len();
        if count >= 128 || choice >= TYPES.len().min(count + 5) {
            return;
        }
        let selected = self.cur_profile.min(count.saturating_sub(1));
        self.add_curve(false);
        let (prior, added) = self.edit.profiles.split_at_mut(count);
        let p = &mut added[0];
        let first = || prior[selected].name.clone();
        let (curve, points) = match choice {
            1 => (Curve::Flat, vec![(0.0, 60)]),
            2 => (Curve::Linear, vec![(35.0, 30), (85.0, 100)]),
            3 => (Curve::Trigger { response: 1, response_down: None }, vec![(45.0, 35), (65.0, 85)]),
            4 => (
                Curve::Load {
                    step: 2,
                    deadband: 3,
                    response: 1,
                },
                vec![(50.0, 35), (75.0, 100)],
            ),
            5 => (
                Curve::Sync {
                    source: first(),
                    offset: 0,
                    proportional: false,
                },
                vec![],
            ),
            6 => (
                Curve::Mix {
                    first: first(),
                    second: prior[usize::from(selected == 0)].name.clone(),
                    operation: Operation::Max,
                    extra: vec![],
                },
                vec![],
            ),
            _ => return,
        };
        if curve.composed() {
            p.sensor.clear();
        }
        p.curve = curve;
        p.speed_profile = points;
        p.function = Default::default();
        self.sync_all();
    }

    pub(super) fn sync_curve_types(&mut self) {
        let kinds = TYPES.into_iter().enumerate().take(self.edit.profiles.len() + 5);
        self.dds[T::AddCurve.dd_slot().unwrap()] = Dropdown::new(kinds, 0).with_placeholder("Add curve");
        let Some(profile) = self.profile().cloned() else { return };
        if profile.curve.is_graph() {
            return;
        }
        for (i, name) in profile.curve.inputs().take(2).enumerate() {
            let options = self.edit.profiles[..self.cur_profile]
                .iter()
                .enumerate()
                .map(|(i, p)| (i, p.name.clone()));
            let index = self.edit.profiles.iter().position(|p| p.name == name).unwrap_or(0);
            let t = [T::CurveFirst, T::CurveSecond][i];
            self.dds[t.dd_slot().unwrap()] = Dropdown::new(options, index);
        }
        if let Curve::Mix {
            operation,
            ref extra,
            ref first,
            ref second,
        } = profile.curve
        {
            let more = self.edit.profiles[..self.cur_profile]
                .iter()
                .enumerate()
                .filter(|(_, p)| &p.name != first && &p.name != second)
                .map(|(i, p)| {
                    (
                        i,
                        format!("{} {}", if extra.contains(&p.name) { "Remove" } else { "Add" }, p.name),
                    )
                });
            self.dds[T::CurveExtra.dd_slot().unwrap()] =
                Dropdown::new(more, 0).with_placeholder(format!("More inputs ({})", extra.len()));
            let index = match operation {
                Operation::Max => 0,
                Operation::Min => 1,
                Operation::Average => 2,
                Operation::Sum => 3,
                Operation::Subtract => 4,
            };
            self.dds[T::CurveOperation.dd_slot().unwrap()] = Dropdown::new(
                [
                    (0, "Maximum"),
                    (1, "Minimum"),
                    (2, "Average"),
                    (3, "Sum"),
                    (4, "Subtract"),
                ],
                index,
            );
        }
        let mut number = |i, low, high, step, value, decimals| {
            self.nums[T::CurveValue(i).num_slot().unwrap()].nf =
                NumberField::new(low, high, step, value).decimals(decimals);
        };
        if let Curve::Trigger { response, .. } | Curve::Load { response, .. } = profile.curve {
            number(4, 0., 60., 1., response.into(), 0);
        }
        if let Curve::Trigger { response, response_down } = profile.curve {
            number(5, 0., 60., 1., response_down.unwrap_or(response).into(), 0);
        }
        if let Curve::Load { step, deadband, .. } = profile.curve {
            number(5, 1., 100., 1., step.into(), 0);
            number(6, 0., 50., 1., deadband.into(), 0);
        }
        if let Curve::Sync {
            offset, proportional, ..
        } = profile.curve
        {
            self.dds[T::CurveOperation.dd_slot().unwrap()] =
                Dropdown::new([(0, "Points"), (1, "Proportional")], usize::from(proportional));
            number(0, -100.0, 100.0, 1.0, f64::from(offset), 0);
        }
        for (i, &(temp, duty)) in profile.speed_profile.iter().take(2).enumerate() {
            number(2 * i, 0.0, 99.9, 0.5, f64::from(temp), 1);
            number(2 * i + 1, 0.0, 100.0, 1.0, f64::from(duty), 0);
        }
    }

    pub(super) fn store_curve_value(&mut self, i: usize, value: f64) {
        let Some(p) = self.edit.profiles.get_mut(self.cur_profile) else {
            return;
        };
        if p.curve.is_graph() {
            return;
        }
        if i >= 4 {
            match (&mut p.curve, i) {
                (Curve::Trigger { response, response_down }, 4 | 5) => {
                    let down = if i == 5 { value as u8 } else { response_down.unwrap_or(*response) };
                    if i == 4 {
                        *response = value as u8;
                    }
                    *response_down = (down != *response).then_some(down);
                }
                (Curve::Load { response, .. }, 4) => *response = value as u8,
                (Curve::Load { step, .. }, 5) => *step = value as u8,
                (Curve::Load { deadband, .. }, 6) => *deadband = value as u8,
                _ => {}
            }
        } else if let Curve::Sync { offset, .. } = &mut p.curve {
            if i == 0 {
                *offset = value as i16;
            }
        } else if let Some(point) = p.speed_profile.get_mut(i / 2) {
            if i.is_multiple_of(2) {
                point.0 = value as f32;
            } else {
                point.1 = value as u8;
            }
        }
    }

    pub(super) fn choose_curve_input(&mut self, t: T, choice: usize) {
        let choice = if t == T::CurveExtra {
            let Some(&index) = self.dds[t.dd_slot().unwrap()].value(choice) else {
                return;
            };
            index
        } else {
            choice
        };
        let (prior, rest) = self.edit.profiles.split_at_mut(self.cur_profile);
        let Some(p) = rest.first_mut() else { return };
        if t == T::CurveExtra {
            if let Curve::Mix {
                first, second, extra, ..
            } = &mut p.curve
                && let Some(input) = prior.get(choice)
                && input.name != *first
                && input.name != *second
            {
                if let Some(i) = extra.iter().position(|name| name == &input.name) {
                    extra.remove(i);
                } else {
                    extra.push(input.name.clone());
                }
            }
        } else if t == T::CurveOperation {
            if let Curve::Sync { proportional, .. } = &mut p.curve {
                *proportional = choice == 1;
            }
            if let Curve::Mix { operation, .. } = &mut p.curve {
                *operation = match choice {
                    0 => Operation::Max,
                    1 => Operation::Min,
                    2 => Operation::Average,
                    3 => Operation::Sum,
                    _ => Operation::Subtract,
                };
            }
        } else if let Some(input) = prior.get(choice) {
            match &mut p.curve {
                Curve::Sync { source, .. } => source.clone_from(&input.name),
                Curve::Mix {
                    first, second, extra, ..
                } => {
                    extra.retain(|n| n != &input.name);
                    if t == T::CurveFirst {
                        first.clone_from(&input.name);
                    } else {
                        second.clone_from(&input.name);
                    }
                }
                _ => {}
            }
        }
        self.sync_curve_types();
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct Fields {
    pub values: [Rect; 7],
    pub extra: Rect,
    pub first: Rect,
    pub second: Rect,
    pub operation: Rect,
}

impl Fields {
    pub fn layout(&mut self, area: Rect, curve: &Curve) {
        let x = area.x + 20.0;
        let y = area.y + 94.0;
        let w = ((area.w - 72.0) / 3.0).min(235.0);
        if curve.composed() {
            self.first = Rect::new(x, y, w, 30.0);
            if matches!(curve, Curve::Sync { .. }) {
                self.operation = Rect::new(x + 2.0 * (w + 16.0), y, w, 30.0);
                self.values[0] = Rect::new(x + w + 16.0, y, 108.0, 30.0);
            } else {
                self.extra = Rect::new(x, y + 72., w + 80., 30.);
                self.second = Rect::new(x + w + 16.0, y, w, 30.0);
                self.operation = Rect::new(x + 2.0 * (w + 16.0), y, w, 30.0);
            }
        } else if matches!(curve, Curve::Flat) {
            self.values[1] = Rect::new(x, y, 108.0, 30.0);
        } else {
            for (i, r) in self.values.iter_mut().take(4).enumerate() {
                *r = Rect::new(x + i as f32 * ((area.w - 40.0) / 4.0).min(170.0), y, 94.0, 30.0);
            }
            if matches!(curve, Curve::Trigger { .. } | Curve::Load { .. }) {
                let n = if matches!(curve, Curve::Load { .. }) { 3 } else { 2 };
                for j in 0..n {
                    self.values[4 + j] = Rect::new(x + j as f32 * 150., y + 68., 100., 30.);
                }
            }
        }
    }
}

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, caret: bool, focused: bool) {
    let pal = app.pal;
    let Some(profile) = app.profile() else { return };
    let curve = &profile.curve;
    let (title, help, low, high) = match curve {
        Curve::Flat => (
            "Flat",
            "Hold a fixed duty until the input is critical or unavailable.",
            "",
            "",
        ),
        Curve::Linear => (
            "Linear",
            "Interpolate between the two points. Hold the end duties outside that range.",
            "Start",
            "End",
        ),
        Curve::Trigger { .. } => (
            "Trigger",
            "Switch up at the upper threshold and back down at the lower one. Start high inside the band.",
            "Switch down",
            "Switch up",
        ),
        Curve::Load { .. } => (
            "Auto",
            "Linear up to the load zone. Follow the temperature trend there, easing down more slowly.",
            "Idle",
            "Load",
        ),
        Curve::Auto => (
            "Auto · legacy",
            "Adjust duty to hold the target temperature. At the upper limit, request the maximum duty.",
            "Target",
            "Upper limit",
        ),
        Curve::Sync { .. } => (
            "Sync",
            "Follow a curve before header floors. Adjust by percentage points or relative to the source duty.",
            "Offset",
            "",
        ),
        Curve::Mix { .. } => (
            "Mix",
            "Combine earlier curves. Subtract takes the others from the first. A missing input overrides even a minimum mix.",
            "",
            "",
        ),
        Curve::Graph => return,
    };
    let composed = curve.composed();
    let linear = matches!(curve, Curve::Linear);
    let trigger = matches!(curve, Curve::Trigger { .. });
    let labels = if trigger {
        [low, "Low duty", high, "High duty"]
    } else {
        [low, "Minimum duty", high, "Maximum duty"]
    };
    let labels = if matches!(curve, Curve::Flat) {
        ["", "Duty", "", ""]
    } else {
        labels
    };
    let sync = matches!(curve, Curve::Sync { .. });
    let area = l.plot_card;
    ui::card(p, &pal, area);
    let x = area.x + 20.0;
    p.text(Face::Semibold, 16.0, x, area.y + 22.0, title, pal.text, area.w - 40.0);
    p.paragraph(Face::Ui, 12.0, x, area.y + 38.0, area.w - 40.0, help, pal.muted);
    let field = |p: &mut Painter, r: Rect, label: &str| {
        p.text(Face::Semibold, 12.0, r.x, r.y - 14.0, label, pal.muted, r.w + 30.0);
    };
    for (i, r) in l.typed.values.into_iter().enumerate().filter(|(_, r)| r.w > 0.0) {
        field(
            p,
            r,
            if i < 4 {
                labels[i]
            } else if trigger {
                ["Delay up", "Delay down"][i - 4]
            } else {
                ["Response", "Step", "Deadband"][i - 4]
            },
        );
        app.draw_number(p, T::CurveValue(i), r, caret, focused, false);
        ui::unit(
            p,
            &pal,
            r,
            if i == 4 || (i == 5 && trigger) {
                "s"
            } else if sync || i % 2 == 1 {
                "%"
            } else {
                "°C"
            },
        );
    }
    for (t, r, label) in [
        (
            T::CurveFirst,
            l.typed.first,
            if sync { "Source curve" } else { "First curve" },
        ),
        (T::CurveSecond, l.typed.second, "Second curve"),
        (
            T::CurveOperation,
            l.typed.operation,
            if sync { "Offset mode" } else { "Combine" },
        ),
        (T::CurveExtra, l.typed.extra, "Additional curves"),
    ] {
        if r.w > 0.0 && (t != T::CurveExtra || app.cur_profile > 2) {
            field(p, r, label);
            draw_dropdown(
                p,
                &pal,
                r,
                &app.dds[t.dd_slot().unwrap()],
                app.dropdown_look(t, r, focused, false),
            );
        }
    }
    if linear {
        super::curves::draw_settings_card(app, p, l, caret, focused);
    } else if !composed {
        field(p, l.input_dd, "Temperature input");
        draw_dropdown(
            p,
            &pal,
            l.input_dd,
            &app.dds[0],
            app.dropdown_look(T::InputDd, l.input_dd, focused, false),
        );
    }
}
