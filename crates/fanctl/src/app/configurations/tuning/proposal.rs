//! Share only board-defined names and numeric IDs. The model can propose point edits,
//! never a whole configuration. Prompt and validator use the same allowed ranges.
use super::Round;
use super::options::Options;
use fanctl_core::board::BoardDescription;
use fanctl_core::config::{Config, Curve, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE};
use serde::Deserialize;
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};

fn source(cfg: &Config, name: &str) -> String {
    match name {
        SOURCE_CPU_PACKAGE | SOURCE_GPU_CORE => name.into(),
        _ => cfg
            .sensors
            .iter()
            .position(|s| s.name == name)
            .map_or_else(|| "none".into(), |i| format!("S{i}")),
    }
}

// Walk backwards through the validated, dependency-ordered configuration.
// Include unassigned inputs to Mix/Sync and the optional NVIDIA curve.
pub(super) fn active(cfg: &Config) -> Vec<bool> {
    let mut used: Vec<bool> = cfg
        .profiles
        .iter()
        .map(|p| {
            cfg.nvidia_profile.as_ref() == Some(&p.name)
                || cfg
                    .channels
                    .iter()
                    .any(|c| cfg.profile_for(c) == Some(&p.name))
        })
        .collect();
    for (i, p) in cfg.profiles.iter().enumerate().rev() {
        if used[i] {
            for input in p.curve.inputs() {
                if let Some(j) = cfg.profiles[..i].iter().position(|p| p.name == input) {
                    used[j] = true;
                }
            }
        }
    }
    used
}

fn sensors(cfg: &Config) -> Vec<Value> {
    use fanctl_core::config::SensorKind::*;
    cfg.sensors.iter().enumerate().map(|(id,s)| {
        // Allow-list only typed parameters. Never serialize names, paths or file slots.
        let details=match &s.kind {
            Offset{source:_,degrees,proportional}=>json!({"kind":"offset","degrees":degrees,"proportional":proportional}),
            File{slot:_}=>json!({"kind":"file"}),
            BoardTemperature{input}=>json!({"kind":"board_temperature","input":input}),
            TimeAverage{source:_,time_window_seconds}=>json!({"kind":"time_average","time_window_seconds":time_window_seconds}),
            ExponentialMovingAvg{source:_,time_window_seconds}=>json!({"kind":"exponential_moving_avg","time_window_seconds":time_window_seconds}),
            Mix{mix_function,sources:_}=>json!({"kind":"mix","mix_function":mix_function}),
        };
        json!({"id":format!("S{id}"), "details":details,
          "inputs":s.kind.sources().iter().map(|n| source(cfg,n)).collect::<Vec<_>>()})
    }).collect()
}

const MAX_EDITS: usize = 4;
const MAX_DELTA: u8 = 5;
const LOCK_AT: f32 = 75.;
/// Room for a long answer around the block, but not for a whole chat.
pub(super) const MAX_REPLY: usize = 64 * 1024;
const PROMPT_START: &str = "Help tune this mdfan configuration.";
const PUMP: &str = "pump and dual-purpose headers are locked";

struct Allowed {
    range: [u8; 2],
    /// Why the range has no lower duty.
    held: Option<&'static str>,
}

/// The one rule for the prompt, the validator and the window's note. `Err` says why a point
/// is locked.
fn bounds(
    cfg: &Config,
    board: &BoardDescription,
    id: usize,
    point: usize,
) -> Result<Allowed, &'static str> {
    use fanctl_core::board::HeaderRole;
    let p = cfg.profiles.get(id).ok_or("unknown curve")?;
    let &(temp, old) = p.speed_profile.get(point).ok_or("unknown point")?;
    if !matches!(p.curve, Curve::Graph | Curve::Linear) {
        return Err("only Graph and Linear curves can change");
    }
    if cfg.nvidia_profile.as_ref() == Some(&p.name) {
        return Err("the GPU fan curve is locked");
    }
    if cfg
        .profiles
        .iter()
        .any(|other| other.curve.inputs().any(|name| name == p.name))
    {
        return Err("curves used by another curve are locked");
    }
    if p.speed_profile.windows(2).any(|w| w[0].1 > w[1].1) {
        return Err("curves that fall as temperature rises are locked");
    }
    let mut floor = None;
    for c in cfg
        .channels
        .iter()
        .filter(|c| cfg.profile_for(c) == Some(&p.name))
    {
        let header = board
            .headers
            .get(usize::from(c.index))
            .ok_or("unknown header")?;
        // Even a dual-purpose header marked as a case fan stays outside AI tuning.
        if !matches!(header.role, HeaderRole::Cpu | HeaderRole::System) || header.min_duty() > 0 {
            return Err(PUMP);
        }
        // The engine applies the minimum after the stop threshold, so a minimum above the
        // threshold always wins and the threshold has no effect.
        if c.min_duty == 0 || c.stop_duty >= c.min_duty {
            return Err("fans that may stop are locked");
        }
        floor = Some(floor.map_or(c.min_duty, |f: u8| f.min(c.min_duty)));
    }
    let floor = floor.ok_or("curves without a fan are locked")?;
    if old == 0 || old == 100 {
        return Err("0% and 100% points are fixed");
    }
    let high = (old + MAX_DELTA).min(100);
    if high <= floor {
        return Err("points are below the fan minimum");
    }
    // A reduction affects interpolation all the way up to the next anchor.
    let hot = temp >= LOCK_AT || p.speed_profile.get(point + 1).is_none_or(|v| v.0 > LOCK_AT);
    let low = if hot {
        old
    } else {
        old.saturating_sub(MAX_DELTA).max(floor).min(old)
    };
    let held = (low == old).then_some(if hot {
        "cooling from 75 °C up may only rise"
    } else {
        "points are at the fan minimum"
    });
    Ok(Allowed {
        range: [low, high],
        held,
    })
}

/// Says when no point can be lowered, or none can change at all, with the main reasons. Every
/// range allows an increase, so a curve set that can be lowered can also be raised.
pub(super) fn note(cfg: &Config, board: &BoardDescription) -> Option<String> {
    let mut reasons: Vec<(&str, usize)> = Vec::new();
    let mut raise = false;
    for (id, used) in active(cfg).into_iter().enumerate() {
        for point in 0..cfg.profiles[id].speed_profile.len() {
            if !used {
                continue;
            }
            let reason = match bounds(cfg, board, id, point) {
                Err(reason) => reason,
                Ok(Allowed { held, .. }) => {
                    raise = true;
                    held? // this point can be lowered, and raised
                }
            };
            match reasons.iter_mut().find(|r| r.0 == reason) {
                Some(r) => r.1 += 1,
                None => reasons.push((reason, 1)),
            }
        }
    }
    // Nearly every board has a locked pump, which rarely explains the other fans.
    reasons.sort_by_key(|&(reason, count)| (reason == PUMP, std::cmp::Reverse(count)));
    let why: Vec<_> = reasons.iter().take(2).map(|r| r.0).collect();
    let what = if raise {
        "No curve point can be lowered"
    } else {
        "No curve point can be lowered or raised"
    };
    (!why.is_empty()).then(|| format!("{what}: {}.", why.join("; ")))
}

fn curves(cfg: &Config, board: &BoardDescription) -> Vec<Value> {
    let active = active(cfg);
    cfg.profiles
        .iter()
        .enumerate()
        .filter_map(|(id, p)| {
            if !active[id] {return None;}
            let headers: Vec<_> = cfg
                .channels
                .iter()
                .filter(|c| cfg.profile_for(c) == Some(&p.name))
                .map(|c| {
                    let h = board.headers[usize::from(c.index)];
                    json!({"header":h.name, "board_role":format!("{:?}",h.role), "role":format!("{:?}",h.configured(Some(c)).role), "floor":c.min_duty,
                    "tach":h.has_speed_signal(Some(c)), "start":c.start_duty,
                    "boost_ms":c.start_duration_ms,"stop":c.stop_duty})
                })
                .collect();

            let points: Vec<_> = p
                .speed_profile
                .iter()
                .enumerate()
                .map(|(i, (t, d))| json!([i, t, d, bounds(cfg, board, id, i).ok().map(|a| a.range)]))
                .collect();
            let details = match &p.curve {
                Curve::Graph => json!({"kind":"graph"}),
                Curve::Linear => json!({"kind":"linear"}),
                Curve::Flat => json!({"kind":"flat"}),
                Curve::Trigger {response,response_down} => json!({"kind":"trigger","response":response,"response_down":response_down}),
                Curve::Auto => json!({"kind":"legacy_auto"}),
                Curve::Load {step,deadband,response} => json!({"kind":"auto_load","step":step,"deadband":deadband,"response":response}),
                Curve::Mix {operation,first:_,second:_,extra:_} => json!({"kind":"mix","operation":operation}),
                Curve::Sync {source:_,offset,proportional} => json!({"kind":"sync","offset":offset,"proportional":proportional}),
            };
            let inputs:Vec<_>=p.curve.inputs().map(|name|cfg.profiles.iter().position(|p|p.name==name)).collect();
            Some(json!({"id":id,"curve":details,"curve_inputs":inputs,"input":source(cfg,&p.sensor),"headers":headers,
            "nvidia_gpu0":cfg.nvidia_profile.as_ref()==Some(&p.name),"points":points,"function":p.function}))
        })
        .collect()
}

/// Allow-listed. Stop limits are the user's own and appear only as a skipped load.
fn timing(options: &Options) -> Value {
    json!({"warmup_seconds":options.warmup_seconds,"measure_seconds":options.measure_seconds,
        "cooldown_seconds":options.cooldown_seconds})
}

pub(super) fn prompt(round: &Round, cfg: &Config, board: &BoardDescription) -> (String, String) {
    let data = json!({
        "mdfan":env!("CARGO_PKG_VERSION"),"schema":1,
        "board":board.name, "engine_interval_ms":cfg.poll_interval_ms,
        "sensors":sensors(cfg), "curves":curves(cfg,board), "timing":timing(&round.options), "current":round.results,
        "previous":round.parent.as_ref().map(|p| json!({"timing":timing(&p.options),"measurements":p.results,"edits_applied":p.edits})),
        "skipped":round.skipped,
    });
    let mut hash = DefaultHasher::new();
    round.key.hash(&mut hash);
    data.to_string().hash(&mut hash);
    let trial = format!("{:016x}", hash.finish());
    let template = serde_json::to_string(&Reply {
        trial: trial.clone(),
        silent: vec![],
        balanced: vec![],
        cool: vec![],
    })
    .unwrap();
    let limits = note(cfg, board).map_or_else(String::new, |note| {
        format!("{note} Do not promise that goal, and use [] where it needs such a change.\n")
    });
    let text = format!(
        r#"{PROMPT_START} Propose three independent alternatives to the current curve set.
Silent: reduce audible speeds and surges where thermal headroom permits.
Balanced: smooth needless changes without sacrificing sustained cooling.
Cool: prioritize lower load temperatures over noise. Never stack alternatives.

These are automated workloads, not verified utilization. Compare only matching workloads,
timing and ambient conditions. Measurements exclude the warm-up. cooldown_seconds is the pause
between workloads. The user chooses the workloads; "Turned off in Options" is not a failure.
"Stopped at your limit" means the load reached a stop temperature the user chose.
CPUs and GPUs throttle themselves near their limits, and this suite does not stop them there.
A component held at its limit stops getting hotter while throughput falls. When a reading
plateaus there, compare completed_units per second, treat cooling as already insufficient for
that load, and do not propose lower duties for it.
Completed units are compiled libraries, CPU frames, or fixed blocks of render samples for the GPU
render and Combined loads. Never compare them between different loads. Combined
reports about every 15 seconds, so differences there of up to 15 / measure_seconds of the count mean nothing. Combined is not a game.
Window observations, not every engine tick. CPU, GPU and input_c are Celsius; duty is
commanded percent. swing_per_min is total absolute sample change per minute. Null means
unavailable. Noise is subjective. RPM and duty are not sound levels. No fan calibration
or throttling data is available. Never infer safe limits, dB, or a temperature prediction.
Compare CPU/GPU p95 and peaks, noise ratings, RPM and duty variation. If temperatures
regressed, prefer rolling back. If evidence is weak, measurements are incomparable, or
gains have plateaued, recommend keeping the better measured configuration. Previous edits
are [curve_id,point_id,old_duty,current_duty]. Do not keep
ratcheting duty down. Explain the evidence, tradeoff and what to repeat in two sentences.

I paste your whole reply into mdfan, which accepts exactly one such JSON block. Do not repeat
or draft it elsewhere. End with ONE JSON code block, no other keys:
{template}
For each alternative use [] to keep the current settings. Otherwise give 1 to {MAX_EDITS} unique triples
[curve_id, point_id, new_integer_duty]. Each point is [id, Celsius, current_duty,
allowed_inclusive_range]. Null range = locked. Change only within ranges, keep duties
nondecreasing and change each selected duty by 1 to {MAX_DELTA} percentage points.
Only Graph and Linear points may have editable ranges. A point at or above {LOCK_AT} °C of its own
input, or leading to a point above it, can only be raised.
{limits}Use input_c, not raw CPU/GPU temperature, to locate those points. Offsets, averaging and
mixing can hide hotter components. Never reduce cooling when peak CPU/GPU data is concerning.
curve_inputs lists curve IDs in evaluation order. Fan floors clamp each header independently.
board_role is the physical connector role; role is its configured use. FanOrPump connectors
stay locked even when configured as System. Raw points describe targets; response, steps and startup boost affect actual commands.
Only edit points relevant to measured inputs.
Do not change any other settings or provide commands.

{data}"#
    );
    (trial, text)
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    trial: String,
    silent: Vec<(usize, usize, u8)>,
    balanced: Vec<(usize, usize, u8)>,
    cool: Vec<(usize, usize, u8)>,
}

pub(super) struct Preview {
    pub config: Config,
    pub edits: Vec<[usize; 4]>,
}

/// The one block in a whole reply that is meant for mdfan. Other braces, such as {this}, and
/// JSON without any of its keys are prose. A broken block still counts, so a draft next to
/// the final answer is never settled by a guess.
fn block(text: &str) -> Result<&str, &'static str> {
    const KEYS: [&str; 4] = ["trial", "silent", "balanced", "cool"];
    let mut found = None;
    let mut at = 0;
    while let Some(start) = text[at..].find('{').map(|i| at + i) {
        let rest = &text[start..];
        let mut values = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let (candidate, end) = match values.next() {
            Some(Ok(value)) => (
                KEYS.iter().any(|key| value.get(key).is_some()),
                values.byte_offset(),
            ),
            _ => {
                let first = rest[1..].trim_start();
                let broken = KEYS.iter().any(|key| {
                    first
                        .strip_prefix('"')
                        .and_then(|s| s.strip_prefix(key))
                        .is_some_and(|s| s.starts_with('"'))
                });
                (broken, 1)
            }
        };
        if candidate {
            // A broken block reaches to the end, so it cannot pass as a valid one.
            let whole = if end == 1 { rest } else { &rest[..end] };
            if found.replace(whole).is_some() {
                return Err(
                    "The reply has more than one JSON block for mdfan. Copy only the final one, or ask for a single block.",
                );
            }
        }
        at = start + end;
    }
    found.ok_or(
        "No JSON block with trial, silent, balanced and cool was found. Copy the AI's whole reply.",
    )
}

pub(super) fn preview(
    text: &str,
    trial: &str,
    cfg: &Config,
    board: &BoardDescription,
) -> Result<[Option<Preview>; 3], &'static str> {
    // The clipboard still holds the prompt until the user copies the answer.
    if text.contains(PROMPT_START) {
        return Err("The clipboard holds the prompt. Copy only the AI's reply to it.");
    }
    if text.len() > MAX_REPLY {
        return Err("The copied text is too long (64 KB maximum). Copy only the AI's last reply.");
    }
    let reply: Reply = serde_json::from_str(block(text)?).map_err(
        |_| "The JSON block is not valid. It needs exactly trial, silent, balanced and cool. Ask for it again.",
    )?;
    if reply.trial != trial {
        return Err("This reply belongs to another prompt. Copy a fresh prompt.");
    }
    Ok([
        candidate(reply.silent, cfg, board)?,
        candidate(reply.balanced, cfg, board)?,
        candidate(reply.cool, cfg, board)?,
    ])
}

fn candidate(
    changes: Vec<(usize, usize, u8)>,
    cfg: &Config,
    board: &BoardDescription,
) -> Result<Option<Preview>, &'static str> {
    if changes.is_empty() {
        return Ok(None);
    }
    if changes.len() > MAX_EDITS {
        return Err("Ask for at most four point changes per alternative.");
    }
    let mut config = cfg.clone();
    let mut edits = Vec::new();
    for (id, i, duty) in changes {
        let [low, high] = bounds(cfg, board, id, i)
            .map(|a| a.range)
            .map_err(|_| "Unknown or protected curve point. Ask for a revised reply.")?;
        if duty < low || duty > high {
            return Err("Duty outside the allowed range. Ask for a revised reply.");
        }
        let p = &mut config.profiles[id];
        let (_, old) = p.speed_profile[i];
        if old == duty || old != cfg.profiles[id].speed_profile[i].1 {
            return Err("Each point must change exactly once.");
        }
        p.speed_profile[i].1 = duty;
        edits.push([id, i, old.into(), duty.into()]);
    }
    if edits.iter().any(|e| {
        config.profiles[e[0]]
            .speed_profile
            .windows(2)
            .any(|w| w[0].1 > w[1].1)
    }) {
        return Err("The proposed duties decrease as temperature rises. Ask for a revised reply.");
    }
    config
        .validate_for_board(Some(board))
        .map_err(|_| "This proposal failed board validation.")?;
    Ok(Some(Preview { config, edits }))
}
