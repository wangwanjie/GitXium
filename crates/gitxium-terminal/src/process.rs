//! The processes behind a terminal: what is running in it, and ending all of it.

/// What a program is called, for asking before it is ended.
pub type Name = String;

#[cfg(unix)]
pub use unix::Process;
#[cfg(windows)]
pub use windows::Process;

#[cfg(unix)]
mod unix {
    use std::{
        fs::File,
        io,
        os::fd::AsRawFd as _,
        path::PathBuf,
        sync::{Mutex, PoisonError},
    };

    use alacritty_terminal::tty::Pty;

    use super::Name;

    /// The shell leads a session of its own, so its process ID also names the session and its first process group.
    pub struct Process {
        shell: libc::pid_t,
        /// A second handle to the terminal, which tells the foreground job. Has to be closed for the session to end.
        terminal: Mutex<Option<File>>,
    }

    impl Process {
        pub fn new(pty: &Pty) -> io::Result<Self> {
            Ok(Self {
                shell: pty.child().id() as libc::pid_t,
                terminal: Mutex::new(Some(pty.file().try_clone()?)),
            })
        }

        pub fn id(&self) -> u32 {
            self.shell as u32
        }

        fn foreground(&self) -> Option<libc::pid_t> {
            let terminal = self.terminal.lock().unwrap_or_else(PoisonError::into_inner);
            let descriptor = terminal.as_ref()?.as_raw_fd();
            // SAFETY: the descriptor stays open while the lock is held
            let group = unsafe { libc::tcgetpgrp(descriptor) };
            (group > 0).then_some(group)
        }

        /// The program in front, unless that is the shell waiting for input. Programs in the background are not
        /// mentioned: shells keep helpers of their own there.
        pub fn job(&self) -> Option<Name> {
            let group = self.foreground().filter(|group| *group != self.shell)?;
            // The first program of a pipeline may be gone while the rest still runs
            let first = std::iter::once(group).chain(members(self.shell));
            let mut alive = first.filter(|id| group_of(*id) == Some(group));
            let id = alive.next()?;
            Some(name(id).unwrap_or_else(|| id.to_string()))
        }

        /// The current folder of the shell itself, which commands leave unchanged.
        pub fn folder(&self) -> Option<PathBuf> {
            folder(self.shell)
        }

        /// Tells everything in the terminal that it is gone, as closing any terminal does. What was started to
        /// outlive its terminal, such as with `nohup`, does.
        pub fn hang_up(&self) {
            for id in members(self.shell).into_iter().chain([self.shell]) {
                signal(id, libc::SIGHUP);
                // A stopped program would only notice once somebody continues it
                signal(id, libc::SIGCONT);
            }
        }

        /// For a shell or a program in front that did not listen.
        pub fn kill(&self) {
            if let Some(group) = self.foreground() {
                signal(-group, libc::SIGKILL);
            }
            signal(-self.shell, libc::SIGKILL);
        }

        pub fn release(&self) {
            self.terminal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        }
    }

    fn signal(target: libc::pid_t, signal: libc::c_int) {
        // Zero and minus one address this very process group and everything the user runs
        if target.abs() > 1 {
            // SAFETY: only sends a signal; a target that is gone is reported and ignored
            unsafe { libc::kill(target, signal) };
        }
    }

    fn group_of(id: libc::pid_t) -> Option<libc::pid_t> {
        // SAFETY: takes and returns numbers
        let group = unsafe { libc::getpgid(id) };
        (group > 0).then_some(group)
    }

    /// Every process of a session except its leader.
    fn members(session: libc::pid_t) -> Vec<libc::pid_t> {
        // SAFETY: takes and returns numbers
        let belongs = |id: &libc::pid_t| *id > 1 && *id != session && unsafe { libc::getsid(*id) } == session;
        all().into_iter().filter(belongs).collect()
    }

    #[cfg(target_os = "macos")]
    fn all() -> Vec<libc::pid_t> {
        // SAFETY: without a buffer only the number of processes is returned
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        // Some may start in between
        let mut ids = vec![0; usize::try_from(count).unwrap_or(0) + 64];
        let bytes = std::mem::size_of_val(ids.as_slice()) as libc::c_int;
        // SAFETY: the size given is that of the buffer
        let count = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), bytes) };
        ids.truncate(usize::try_from(count).unwrap_or(0));
        ids
    }

    #[cfg(not(target_os = "macos"))]
    fn all() -> Vec<libc::pid_t> {
        let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        entries
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect()
    }

    #[cfg(target_os = "macos")]
    fn name(id: libc::pid_t) -> Option<Name> {
        let mut buffer = [0u8; 256];
        // SAFETY: the size given is that of the buffer
        let length = unsafe { libc::proc_name(id, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        let name = buffer.get(..usize::try_from(length).ok()?)?;
        (!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned())
    }

    #[cfg(target_os = "macos")]
    fn folder(id: libc::pid_t) -> Option<PathBuf> {
        use std::{ffi::CStr, os::unix::ffi::OsStrExt as _};
        // SAFETY: plain numbers and bytes, for which zero is a value
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as libc::c_int;
        let place = (&raw mut info).cast();
        // SAFETY: the size given is that of the buffer
        let length = unsafe { libc::proc_pidinfo(id, libc::PROC_PIDVNODEPATHINFO, 0, place, size) };
        if length != size {
            return None;
        }
        let path = info.pvi_cdir.vip_path.as_flattened();
        // SAFETY: only another view of the same bytes
        let bytes = unsafe { std::slice::from_raw_parts(path.as_ptr().cast::<u8>(), path.len()) };
        let path = CStr::from_bytes_until_nul(bytes).ok()?.to_bytes();
        (!path.is_empty()).then(|| std::ffi::OsStr::from_bytes(path).into())
    }

    #[cfg(not(target_os = "macos"))]
    fn folder(id: libc::pid_t) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{id}/cwd")).ok()
    }

    #[cfg(not(target_os = "macos"))]
    fn name(id: libc::pid_t) -> Option<Name> {
        let name = std::fs::read_to_string(format!("/proc/{id}/comm")).ok()?;
        Some(name.trim_end().to_owned())
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        io,
        path::PathBuf,
        sync::atomic::{AtomicPtr, Ordering},
    };

    use alacritty_terminal::tty::Pty;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::TerminateProcess,
        },
    };

    use super::Name;

    pub struct Process {
        shell: u32,
        /// Owned by nobody else: the terminal library leaves it open.
        handle: AtomicPtr<std::ffi::c_void>,
    }

    impl Process {
        pub fn new(pty: &Pty) -> io::Result<Self> {
            let watcher = pty.child_watcher();
            Ok(Self {
                shell: watcher.pid().map_or(0, |id| id.get()),
                handle: AtomicPtr::new(watcher.raw_handle()),
            })
        }

        pub fn id(&self) -> u32 {
            self.shell
        }

        /// A shell on Windows waits for what it started, so any child but the console itself is a job.
        pub fn job(&self) -> Option<Name> {
            let hosts = ["conhost.exe", "openconsole.exe"];
            children(self.shell)
                .into_iter()
                .map(|(_, name)| name)
                .find(|name| !hosts.contains(&name.to_lowercase().as_str()))
        }

        /// Windows only tells the folder of a process by way of its memory.
        pub fn folder(&self) -> Option<PathBuf> {
            None
        }

        /// Closing the pseudoconsole is what tells the programs, and that needs the shell to be gone.
        pub fn hang_up(&self) {
            self.kill();
        }

        pub fn kill(&self) {
            let handle = self.handle.load(Ordering::Acquire);
            if !handle.is_null() {
                // SAFETY: the handle is open until `release` takes it
                unsafe { TerminateProcess(handle, 1) };
            }
        }

        /// An open handle keeps an ended process in the system's tables.
        pub fn release(&self) {
            let handle = self.handle.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !handle.is_null() {
                // SAFETY: taken out above, so it is closed only once
                unsafe { CloseHandle(handle) };
            }
        }
    }

    fn children(parent: u32) -> Vec<(u32, Name)> {
        let mut found = Vec::new();
        // SAFETY: the snapshot is closed below and the entry has the size it says
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return found;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                if entry.th32ParentProcessID == parent {
                    let end = entry.szExeFile.iter().position(|unit| *unit == 0);
                    let name = &entry.szExeFile[..end.unwrap_or(entry.szExeFile.len())];
                    found.push((entry.th32ProcessID, String::from_utf16_lossy(name)));
                }
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        found
    }
}
