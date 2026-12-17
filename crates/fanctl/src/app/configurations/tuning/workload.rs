//! Only fixed, unelevated workloads. No project build scripts, shell, AI input or user files.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken,
};

#[derive(Clone, Debug)]
pub(super) enum Task {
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

pub(super) fn unelevated() -> bool {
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

pub(super) fn plan(gpu: bool) -> [Option<Task>; 5] {
    let compiler = std::env::var_os("RUSTUP_HOME")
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
    let render = |mode| blender.clone().map(|path| Task::Render(path, mode));
    [
        Some(Task::Idle),
        compiler.map(Task::Rust),
        render("CPU").or(Some(Task::Native)),
        render("GPU").filter(|_| gpu),
        render("MIXED").filter(|_| gpu),
    ]
}

// The UI owns the only sender. Closing the window, cancellation or a stalled UI
// stops the runner, independently of the next render or compiler invocation.
pub(super) struct Worker {
    heartbeat: Sender<()>,
    progress: Receiver<u64>,
    last: Instant,
    count: u64,
}

impl Worker {
    pub fn start(task: Task) -> io::Result<Self> {
        let (heartbeat, rx) = mpsc::channel();
        let (tx, progress) = mpsc::channel();
        std::thread::Builder::new()
            .name("benchmark".into())
            .spawn(move || {
                let _ = run(task, rx, tx);
            })?;
        Ok(Self {
            heartbeat,
            progress,
            last: Instant::now(),
            count: 0,
        })
    }

    pub fn poll(&mut self) -> Option<u64> {
        self.heartbeat.send(()).ok()?;
        for count in self.progress.try_iter() {
            if count > self.count {
                self.last = Instant::now();
                self.count = count;
            }
        }
        (self.last.elapsed() < Duration::from_secs(45)).then_some(self.count)
    }
}

fn attach(child: &Child) -> io::Result<OwnedHandle> {
    // SAFETY: private non-inherited job and initialized limits, valid child handle.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

fn start(task: &Task, dir: &Path) -> io::Result<(Child, OwnedHandle)> {
    let mut command = match task {
        Task::Rust(exe) => {
            let mut cmd = fanctl_core::child_env::system_command(exe)?;
            cmd.args([
                "--edition=2024",
                "--crate-type=lib",
                "--emit=obj",
                "-O",
                "-o",
                "bench.obj",
                "bench.rs",
            ]);
            cmd
        }
        Task::Render(exe, mode) => {
            let mut cmd = fanctl_core::child_env::system_command(exe)?;
            cmd.args([
                "--background",
                "--factory-startup",
                "--disable-autoexec",
                "--offline-mode",
                "--python-exit-code",
                "2",
                "--python",
                "bench.py",
                "--",
                mode,
            ]);
            cmd
        }
        _ => unreachable!(),
    };
    for key in [
        "TEMP",
        "TMP",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "BLENDER_USER_RESOURCES",
    ] {
        command.env(key, dir);
    }
    let mut child = command
        .current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    match attach(&child) {
        Ok(job) => Ok((child, job)),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
    }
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

fn run(task: Task, heartbeat: Receiver<()>, progress: Sender<u64>) -> io::Result<()> {
    if !unelevated() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let mut child = match task {
        Task::Idle => return Ok(()),
        Task::Native => None,
        Task::Rust(_) => {
            std::fs::write(path.join("bench.rs"), library())?;
            Some(start(&task, path)?)
        }
        Task::Render(..) => {
            std::fs::write(path.join("bench.py"), include_str!("blender.py"))?;
            Some(start(&task, path)?)
        }
    };
    let mut last = Instant::now();
    let start_time = last;
    let mut count = 0;
    while last.elapsed() < Duration::from_secs(6) && start_time.elapsed() < Duration::from_secs(270)
    {
        match heartbeat.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => last = Instant::now(),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some((process, _)) = &mut child {
            if let Some(status) = process.try_wait()? {
                if !status.success() || !matches!(task, Task::Rust(_)) {
                    break;
                }
                count += 1;
                child = Some(start(&task, path)?);
            } else if matches!(task, Task::Render(..)) {
                count = path.join("frames").metadata().map_or(count, |f| f.len());
            }
        } else {
            render();
            count += 1;
        }
        if progress.send(count).is_err() {
            break;
        }
    }
    if let Some((mut process, job)) = child {
        drop(job);
        process.wait()?;
    }
    Ok(())
}

fn render() {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(64);
    std::thread::scope(|scope| {
        for row in 0..threads {
            scope.spawn(move || {
                for y in (row..1080).step_by(threads) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "short local rustc and Blender workload check; no engine or settings"]
    fn smoke_workloads() {
        assert!(unelevated());
        let mut failed = Vec::new();
        for task in plan(true).into_iter().skip(1).flatten() {
            let label = task.label();
            let (tx, rx) = mpsc::channel();
            let (out, counts) = mpsc::channel();
            let start = Instant::now();
            let join = std::thread::spawn(move || run(task, rx, out));
            let mut count = 0;
            while count == 0 && start.elapsed().as_secs() < 45 && tx.send(()).is_ok() {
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
