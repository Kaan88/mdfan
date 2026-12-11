//! Parity check: replay a `fanctl-poc log` trace of Fan Control through this engine and compare
//! the duty we would apply with the PWM Fan Control actually set, channel by channel.
//!
//!   cargo run --release -p fanctl-engine --example replay -- <trace.csv> [--config <file.toml>]
//!            [--out <merged.csv>]
//!
//! Without `--config` the built-in balanced profile is used. Rows where Fan Control was not
//! running, or a channel was not in manual mode, are excluded from that channel's comparison; rows
//! with the bus busy still advance the engine (the temperatures were read) but are not compared.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::process::ExitCode;

use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI;
use fanctl_core::config::Config;

const CHANNEL_COUNT: usize = MSI_MPG_Z790_CARBON_WIFI.headers.len();
use fanctl_engine::{Engine, Inputs};

struct Row {
    t_ms: f64,
    fc_running: bool,
    cpu: Option<f32>,
    gpu: Option<f32>,
    /// Fan Control's output per channel in percent, when the channel was readable and manual.
    fc_duty: [Option<f32>; CHANNEL_COUNT],
}

fn parse_trace(text: &str) -> Result<Vec<Row>, String> {
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().ok_or("empty trace")?.split(',').collect();
    let col = |name: &str| header.iter().position(|h| *h == name).ok_or(format!("trace has no {name} column"));
    let (t, fc, cpu, gpu) = (col("t_ms")?, col("fan_control_running")?, col("cpu_package_c")?, col("gpu_core_c")?);
    let mut pwm = [0; CHANNEL_COUNT];
    let mut manual = [0; CHANNEL_COUNT];
    for i in 0..CHANNEL_COUNT {
        pwm[i] = col(&format!("pwm_raw{i}"))?;
        manual[i] = col(&format!("manual{i}"))?;
    }
    let mut rows = Vec::new();
    for (n, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let cells: Vec<&str> = line.split(',').collect();
        let get = |i: usize| cells.get(i).copied().filter(|c| !c.is_empty());
        let num = |i: usize| get(i).and_then(|c| c.parse::<f32>().ok());
        let mut fc_duty = [None; CHANNEL_COUNT];
        for i in 0..CHANNEL_COUNT {
            if get(manual[i]) == Some("1") {
                fc_duty[i] = num(pwm[i]).map(|raw| raw * 100.0 / 255.0);
            }
        }
        rows.push(Row {
            t_ms: num(t).ok_or(format!("row {}: no t_ms", n + 2))?.into(),
            fc_running: get(fc) == Some("1"),
            cpu: num(cpu),
            gpu: num(gpu),
            fc_duty,
        });
    }
    Ok(rows)
}

#[derive(Default)]
struct Stats {
    diffs: Vec<f32>,
}

impl Stats {
    fn summary(&self) -> String {
        if self.diffs.is_empty() {
            return "no comparable ticks".into();
        }
        let mut abs: Vec<f32> = self.diffs.iter().map(|d| d.abs()).collect();
        abs.sort_by(f32::total_cmp);
        let n = abs.len() as f32;
        let mean_abs = abs.iter().sum::<f32>() / n;
        let bias = self.diffs.iter().sum::<f32>() / n;
        let p95 = abs[((n * 0.95) as usize).min(abs.len() - 1)];
        let within = |limit: f32| 100.0 * abs.iter().filter(|d| **d <= limit).count() as f32 / n;
        format!(
            "{:>5} ticks  mean |Δ| {:5.2}  bias {:+6.2}  p95 {:5.1}  max {:5.1}  within ±2: {:5.1}%  ±5: {:5.1}%",
            abs.len(),
            mean_abs,
            bias,
            p95,
            abs[abs.len() - 1],
            within(2.0),
            within(5.0)
        )
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let mut trace = None;
    let mut config_file = None;
    let mut out = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config" => config_file = Some(it.next().ok_or("--config needs a file")?.clone()),
            "--out" => out = Some(it.next().ok_or("--out needs a file")?.clone()),
            other if trace.is_none() => trace = Some(other.to_string()),
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    let trace = trace.ok_or("usage: replay <trace.csv> [--config <file.toml>] [--out <merged.csv>]")?;
    let config = match &config_file {
        Some(path) => Config::from_toml(&std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?)?,
        None => Config::balanced(),
    };
    let rows = parse_trace(&std::fs::read_to_string(&trace).map_err(|e| format!("{trace}: {e}"))?)?;
    if rows.is_empty() {
        return Err("the trace has no rows".into());
    }

    let names: HashMap<usize, String> =
        config.channels.iter().map(|c| (usize::from(c.index), c.name.clone())).collect();
    let mut engine = Engine::with_headers(&config, Some(MSI_MPG_Z790_CARBON_WIFI.headers));
    let mut stats: [Stats; CHANNEL_COUNT] = std::array::from_fn(|_| Stats::default());
    // Per channel, the paired series for the lag search: (ours, Fan Control's) per row.
    let mut series: [Vec<(Option<f32>, Option<f32>)>; CHANNEL_COUNT] = std::array::from_fn(|_| Vec::new());
    let mut merged = String::from("t_s,cpu_c,gpu_c");
    for i in 0..CHANNEL_COUNT {
        write!(merged, ",fc{i},ours{i}").unwrap();
    }
    merged.push('\n');
    let mut prev_t: Option<f64> = None;
    let mut gaps = 0;

    for row in &rows {
        if let Some(prev) = prev_t
            && row.t_ms - prev > 1500.0
        {
            gaps += 1;
        }
        prev_t = Some(row.t_ms);
        let output = engine.tick(row.t_ms / 1000.0, &Inputs { cpu_package: row.cpu, gpu_core: row.gpu });
        write!(
            merged,
            "{:.1},{},{}",
            row.t_ms / 1000.0,
            row.cpu.map_or(String::new(), |v| v.to_string()),
            row.gpu.map_or(String::new(), |v| v.to_string())
        )
        .unwrap();
        for i in 0..CHANNEL_COUNT {
            let ours = output.channels[i].controlled.then_some(output.channels[i].applied_duty).flatten().map(f32::from);
            let fc = if row.fc_running { row.fc_duty[i] } else { None };
            if let (Some(o), Some(f)) = (ours, fc) {
                stats[i].diffs.push(o - f);
            }
            series[i].push((ours, fc));
            write!(
                merged,
                ",{},{}",
                fc.map_or(String::new(), |v| format!("{v:.1}")),
                ours.map_or(String::new(), |v| v.to_string())
            )
            .unwrap();
        }
        merged.push('\n');
    }

    let span = (rows[rows.len() - 1].t_ms - rows[0].t_ms) / 1000.0;
    let fc_rows = rows.iter().filter(|r| r.fc_running).count();
    println!(
        "{} rows over {:.0} s ({} with Fan Control running, {} gaps > 1.5 s); config: {}",
        rows.len(),
        span,
        fc_rows,
        gaps,
        config_file.as_deref().unwrap_or("built-in balanced")
    );
    println!("Δ = ours − Fan Control, in duty %\n");
    for i in 0..CHANNEL_COUNT {
        if series[i].iter().all(|(o, _)| o.is_none()) {
            continue;
        }
        let name = names.get(&i).map_or("?", String::as_str);
        println!("ch{i} {name:<12} {}", stats[i].summary());
        // Lag: the shift of our series (in ticks) that best matches Fan Control's.
        let best = (-10i32..=10)
            .filter_map(|shift| {
                let mut sum = 0.0;
                let mut n = 0;
                for (k, (_, fc)) in series[i].iter().enumerate() {
                    let j = k as i32 + shift;
                    if j < 0 || j as usize >= series[i].len() {
                        continue;
                    }
                    if let (Some(o), Some(f)) = (series[i][j as usize].0, fc) {
                        sum += (o - f).abs();
                        n += 1;
                    }
                }
                (n > 0).then(|| (shift, sum / n as f32))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((shift, mae)) = best
            && shift != 0
        {
            let who = if shift > 0 { "we lag" } else { "we lead" };
            println!("    best alignment: {who} by {} tick(s) (mean |Δ| {mae:.2} when shifted)", shift.abs());
        }
    }
    if let Some(path) = out {
        std::fs::write(&path, merged).map_err(|e| format!("{path}: {e}"))?;
        println!("\nmerged series written to {path}");
    }
    Ok(())
}
