//! Bind each workload to a private kill-on-close job as part of CreateProcessW.
//! CommandExt::spawn_with_attributes is still nightly-only on our stable toolchain.
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{io, path::Path, ptr};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

pub(super) struct Process {
    job: OwnedHandle,
    process: OwnedHandle,
}

impl Process {
    pub fn launch(exe: &Path, args: &str, dir: &Path) -> io::Result<Self> {
        let mut env = fanctl_core::child_env::Machine::query()?.base();
        for key in [
            "TEMP",
            "TMP",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "BLENDER_USER_RESOURCES",
        ] {
            env.push((key, dir.as_os_str().to_owned()));
        }
        env.sort_by_key(|(key, _)| key.to_ascii_uppercase());
        let mut block = Vec::new();
        for (key, value) in env {
            block.extend(key.encode_utf16());
            block.push(b'=' as u16);
            block.extend(value.encode_wide());
            block.push(0);
        }
        block.push(0);
        // All arguments come from fixed literals. Supply the absolute path separately, too.
        let path: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
        let cwd: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut line: Vec<_> = "\""
            .encode_utf16()
            .chain(exe.as_os_str().encode_wide())
            .chain("\" ".encode_utf16())
            .chain(args.encode_utf16())
            .chain([0])
            .collect();

        // SAFETY: the job handle and attribute backing storage remain live through
        // CreateProcessW. No handles are inherited. All strings are NUL-terminated,
        // the environment is double-NUL-terminated and the command line is writable.
        unsafe {
            let raw = CreateJobObjectW(ptr::null(), ptr::null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut size = 0;
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size);
            if size == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = storage.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of_val(&startup) as u32;
            startup.lpAttributeList = list;
            let mut info = PROCESS_INFORMATION::default();
            let ok = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                (&raw const raw).cast(),
                size_of_val(&raw),
                ptr::null_mut(),
                ptr::null(),
            ) != 0
                && CreateProcessW(
                    path.as_ptr(),
                    line.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                    block.as_ptr().cast(),
                    cwd.as_ptr(),
                    &startup.StartupInfo,
                    &mut info,
                ) != 0;
            let err = io::Error::last_os_error();
            DeleteProcThreadAttributeList(list);
            if !ok {
                return Err(err);
            }
            drop(OwnedHandle::from_raw_handle(info.hThread));
            Ok(Self {
                job,
                process: OwnedHandle::from_raw_handle(info.hProcess),
            })
        }
    }

    pub fn completed(&self) -> io::Result<Option<bool>> {
        // SAFETY: the process handle is owned by self; the exit code is an output DWORD.
        unsafe {
            let handle = self.process.as_raw_handle();
            let mut code = 0;
            match WaitForSingleObject(handle, 0) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 if GetExitCodeProcess(handle, &mut code) != 0 => Ok(Some(code == 0)),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    pub fn stop(self) -> io::Result<()> {
        drop(self.job);
        // SAFETY: the process handle remains valid until this function returns.
        if unsafe { WaitForSingleObject(self.process.as_raw_handle(), 5000) } != WAIT_OBJECT_0 {
            return Err(io::Error::other("workload did not exit"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_fixture() {
        if std::env::current_dir()
            .unwrap()
            .join("wait-for-job")
            .is_file()
        {
            std::thread::park_timeout(std::time::Duration::from_secs(15));
        }
    }

    #[test]
    fn dropping_the_job_at_launch_terminates_only_its_child() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("wait-for-job"), []).unwrap();
        let child = Process::launch(
            &std::env::current_exe().unwrap(),
            "--exact app::configurations::tune_fans::workload::job::tests::job_fixture",
            dir.path(),
        )
        .unwrap();
        let mut member = 0;
        // SAFETY: both handles remain live and member is writable.
        assert_ne!(
            unsafe {
                IsProcessInJob(
                    child.process.as_raw_handle(),
                    child.job.as_raw_handle(),
                    &mut member,
                )
            },
            0
        );
        assert_ne!(member, 0);
        assert_eq!(child.completed().unwrap(), None);
        child.stop().unwrap();
    }
}
