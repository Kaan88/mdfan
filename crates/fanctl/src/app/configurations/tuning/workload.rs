//! Only fixed, unelevated workloads. No project build scripts, shell, AI input or user files.
mod job;

use super::options::Options;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};

use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[derive(Clone, Debug)]
pub(in crate::app::configurations) enum Task {
    Idle,
    Rust(PathBuf),
    Render(PathBuf, &'static str),
    Native,
}

impl Task {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "No generated workload",
            Self::Rust(_) => {
                "rustc -O, repeated clean object compilation of a fixed generated library"
            }
            Self::Render(_, "CPU") => "Blender Cycles CPU",
            Self::Render(_, "GPU") => "Blender Cycles CUDA",
            Self::Render(_, _) => "Blender Cycles CUDA + CPU",
            Self::Native => "Built-in parallel Mandelbrot CPU render",
        }
    }
}

pub(in crate::app::configurations) fn unelevated() -> bool {
    // SAFETY: query our own process token; only take ownership after a successful open.
    unsafe {
        let mut raw = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(raw);
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 1 };
        let mut size = 0;
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        ) != 0
            && elevation.TokenIsElevated == 0
    }
}

/// The programs a suite can use, as found on disk. Finding them scans folders, so the window
/// keeps the result and looks again only when it opens, its loads change or a run starts.
#[derive(Clone, Default)]
pub(in crate::app::configurations) struct Tools {
    pub rustc: Option<PathBuf>,
    pub blender: Option<PathBuf>,
}

impl Tools {
    pub fn plan(&self, gpu: bool, options: &Options) -> [Option<Task>; 5] {
        let render = |mode| self.blender.clone().map(|path| Task::Render(path, mode));
        let mut tasks = [
            Some(Task::Idle),
            self.rustc.clone().map(Task::Rust),
            render("CPU").or(Some(Task::Native)),
            render("GPU").filter(|_| gpu),
            render("MIXED").filter(|_| gpu),
        ];
        for (i, task) in tasks.iter_mut().enumerate() {
            if !options.load(i) {
                *task = None;
            }
        }
        tasks
    }

    /// Which chosen loads [`plan`](Self::plan) leaves out, and why. Whether Blender finds one
    /// usable NVIDIA device is known only once it runs, so it is not said here.
    pub fn missing(&self, gpu: bool, options: &Options) -> Option<String> {
        let tasks = self.plan(gpu, options);
        let left_out = |i: usize| options.load(i) && tasks[i].is_none();
        let mut parts = Vec::new();
        if left_out(1) {
            parts.push("Stable Rust not found: Rust build will be skipped.".to_owned());
        }
        let renders: Vec<_> = [3, 4]
            .into_iter()
            .filter(|&i| left_out(i))
            .map(|i| super::LOADS[i])
            .collect();
        if !renders.is_empty() {
            let why = if self.blender.is_none() {
                "Blender 4.2 or newer not found"
            } else {
                "No GPU reading"
            };
            parts.push(format!(
                "{why}: {} will be skipped.",
                crate::logic::join_names(&renders)
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

pub(in crate::app::configurations) fn find_tools() -> Tools {
    let rustc = std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".rustup")))
        .map(|root| root.join(r"toolchains\stable-x86_64-pc-windows-msvc\bin\rustc.exe"))
        .filter(|path| path.is_absolute() && path.is_file());
    let blender = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .and_then(|root| std::fs::read_dir(root.join("Blender Foundation")).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (major, minor) = name.strip_prefix("Blender ")?.split_once('.')?;
            let version = (major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?);
            let exe = entry.path().join("blender.exe");
            (version >= (4, 2) && exe.is_file()).then_some((version, exe))
        })
        .max()
        .map(|(_, exe)| exe);
    Tools { rustc, blender }
}

/// A worker that reports nothing new for this long has stalled.
const STALLED: Duration = Duration::from_secs(45);

// The UI owns the only sender. Closing the window, cancellation or a stalled UI
// stops the runner, independently of the next render or compiler invocation.
pub(in crate::app::configurations) struct Worker {
    cancel: Arc<AtomicBool>,
    heartbeat: Sender<Instant>,
    progress: Receiver<u64>,
    last: Instant,
    count: u64,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Worker {
    /// `limit` ends the work by itself, even while the window keeps asking for progress.
    pub fn start(task: Task, limit: Duration) -> io::Result<Self> {
        let (heartbeat, rx) = mpsc::channel();
        let (tx, progress) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::Builder::new()
            .name("benchmark".into())
            .spawn(move || {
                let _ = run(task, rx, tx, &stop, limit);
            })?;
        Ok(Self {
            cancel,
            heartbeat,
            progress,
            last: Instant::now(),
            count: 0,
        })
    }

    pub fn poll(&mut self) -> Option<u64> {
        self.check().ok()
    }

    /// The work finished so far, or why there will be no more. Each call also tells the worker
    /// that the window is alive: without one for [`WATCHDOG`] it ends.
    pub fn check(&mut self) -> Result<u64, &'static str> {
        self.heartbeat
            .send(Instant::now())
            .map_err(|_| "The load ended early.")?;
        for count in self.progress.try_iter() {
            if count > self.count {
                self.last = Instant::now();
                self.count = count;
            }
        }
        if self.last.elapsed() < STALLED {
            Ok(self.count)
        } else {
            Err("The load finished no work for 45 seconds.")
        }
    }
}

fn start(task: &Task, dir: &Path, limit: Duration) -> io::Result<job::Process> {
    let (exe, args) = match task {
        Task::Rust(exe) => (
            exe,
            "--edition=2024 --crate-type=lib --emit=obj -O -o bench.obj bench.rs".to_owned(),
        ),
        Task::Render(exe, mode) => (
            exe,
            format!(
                "--background --factory-startup --disable-autoexec --offline-mode --python-exit-code 2 --python bench.py -- {mode} {}",
                limit.as_secs()
            ),
        ),
        _ => unreachable!(),
    };
    job::Process::launch(exe, &args, dir)
}

fn library() -> String {
    let mut code = String::new();
    for i in 1..=256 {
        code.push_str(&format!("pub fn kernel{i}(x:&mut [u64]) {{
            for n in x {{ for k in 1..={i} {{ *n = n.rotate_left(k).wrapping_mul({i}).wrapping_add(1); }} }}
        }}\n"));
    }
    code
}

// External programs work during this wait. The built-in renderer runs on this
// thread, so every intentional wait between its frames would reduce CPU load.
fn poll_wait(task: &Task) -> Duration {
    match task {
        Task::Native | Task::Idle => Duration::ZERO,
        Task::Render(..) | Task::Rust(_) => Duration::from_millis(100),
    }
}

const WATCHDOG: Duration = Duration::from_secs(6);
fn alive(rx: &Receiver<Instant>, last: &mut Instant, task: &Task) -> bool {
    let wait = poll_wait(task);
    if !wait.is_zero() {
        match rx.recv_timeout(wait) {
            Ok(at) => *last = at,
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    // A slow frame may span multiple UI ticks. Only the most recent send
    // time counts; consuming a backlog must never extend the deadline.
    loop {
        match rx.try_recv() {
            Ok(at) => *last = at,
            Err(mpsc::TryRecvError::Disconnected) => return false,
            Err(mpsc::TryRecvError::Empty) => return last.elapsed() < WATCHDOG,
        }
    }
}

fn run(
    task: Task,
    heartbeat: Receiver<Instant>,
    progress: Sender<u64>,
    cancel: &AtomicBool,
    limit: Duration,
) -> io::Result<()> {
    if !unelevated() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let mut child = match task {
        Task::Idle => return Ok(()),
        Task::Native => None,
        Task::Rust(_) => {
            std::fs::write(path.join("bench.rs"), library())?;
            Some(start(&task, path, limit)?)
        }
        Task::Render(..) => {
            std::fs::write(path.join("bench.py"), include_str!("blender.py"))?;
            Some(start(&task, path, limit)?)
        }
    };
    let mut last = Instant::now();
    let start_time = last;
    let mut count = 0;
    while start_time.elapsed() < limit && alive(&heartbeat, &mut last, &task) {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        if let Some(process) = &mut child {
            if let Some(status) = process.completed()? {
                if !status || !matches!(task, Task::Rust(_)) {
                    break;
                }
                count += 1;
                child = Some(start(&task, path, limit)?);
            } else if matches!(task, Task::Render(..)) {
                count = path.join("frames").metadata().map_or(count, |f| f.len());
            }
        } else {
            if !render(cancel, last + WATCHDOG) {
                break;
            }
            count += 1;
        }
        if progress.send(count).is_err() {
            break;
        }
    }
    if let Some(process) = child {
        process.stop()?;
    }
    Ok(())
}

fn render(cancel: &AtomicBool, deadline: Instant) -> bool {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(64);
    std::thread::scope(|scope| {
        for row in 0..threads {
            scope.spawn(move || {
                for y in (row..1080).step_by(threads) {
                    if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return;
                    }
                    for x in 0..1920 {
                        let (mut a, mut b) = (0_f64, 0_f64);
                        for _ in 0..128 {
                            if a * a + b * b > 4. {
                                break;
                            }
                            (a, b) = (
                                a * a - b * b + x as f64 / 640. - 2.,
                                2. * a * b + y as f64 / 540. - 1.,
                            );
                        }
                        std::hint::black_box((a, b));
                    }
                }
            });
        }
    });
    !cancel.load(Ordering::Acquire) && Instant::now() < deadline
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_frames_never_wait_and_queued_heartbeats_cannot_mask_a_stall() {
        assert_eq!(poll_wait(&Task::Native), Duration::ZERO);
        assert!(!poll_wait(&Task::Rust("fake".into())).is_zero());
        let (tx, rx) = mpsc::channel();
        let now = Instant::now();
        let mut last = now;
        for n in [9, 8, 7] {
            tx.send(now - Duration::from_secs(n)).unwrap();
        }
        assert!(!alive(&rx, &mut last, &Task::Native));
        assert_eq!(last, now - Duration::from_secs(7));
        tx.send(now).unwrap();
        assert!(alive(&rx, &mut last, &Task::Native));
        drop(tx);
        assert!(!alive(&rx, &mut last, &Task::Native));
    }

    #[test]
    fn cancelled_native_render_does_not_count_as_a_frame() {
        assert!(!render(&AtomicBool::new(true), Instant::now() + WATCHDOG));
    }

    #[test]
    #[ignore = "short local rustc and Blender workload check; no engine or settings"]
    fn smoke_workloads() {
        assert!(unelevated());
        let mut failed = Vec::new();
        let mut tasks = find_tools()
            .plan(true, &Options::default())
            .into_iter()
            .skip(1)
            .flatten()
            .collect::<Vec<_>>();
        if !tasks.iter().any(|t| matches!(t, Task::Native)) {
            tasks.push(Task::Native);
        }
        for task in tasks {
            let label = task.label();
            let (tx, rx) = mpsc::channel();
            let (out, counts) = mpsc::channel();
            let start = Instant::now();
            let limit = Duration::from_secs(60);
            let join =
                std::thread::spawn(move || run(task, rx, out, &AtomicBool::new(false), limit));
            let mut count = 0;
            while count == 0 && start.elapsed().as_secs() < 45 && tx.send(Instant::now()).is_ok() {
                std::thread::sleep(Duration::from_millis(250));
                count = counts.try_iter().last().unwrap_or(0);
            }
            drop(tx);
            let result = join.join().unwrap();
            eprintln!("{label}: {count} completed, {result:?}");
            if count == 0 || result.is_err() {
                failed.push(label);
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }
}
