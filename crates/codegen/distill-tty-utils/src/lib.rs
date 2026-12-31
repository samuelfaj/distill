// Modified for Distill by Samuel Fajreldines, 2026.
//! Lightweight process-spawning utilities for TTY safety.
//!
//! When a TUI/pager/raw-mode terminal owns the parent process's controlling
//! TTY, every child process must be detached — otherwise it (or its
//! grandchildren: npm, git, pinentry, ssh-agent …) can open `/dev/tty`
//! directly and spew mouse escape codes, capability-probe replies, or
//! credential prompts onto the live screen.
//!
//! This crate provides the minimal surface needed to make subprocess spawning
//! safe. It is intentionally tiny so that **every** crate in the workspace
//! can depend on it without pulling in heavyweight libraries.
//!
//! # Usage
//!
//! ```rust,no_run
//! use distill_tty_utils::{detach_command, pager_env};
//! use std::process::Stdio;
//!
//! let mut cmd = tokio::process::Command::new("git");
//! cmd.args(["status", "--porcelain"]);
//! detach_command(&mut cmd);
//! cmd.stdin(Stdio::null());
//! cmd.envs(pager_env());
//! ```
//!
//! For `std::process::Command`:
//!
//! ```rust,no_run
//! use distill_tty_utils::{detach_std_command, pager_env};
//! use std::process::Stdio;
//!
//! let mut cmd = std::process::Command::new("git");
//! cmd.args(["log", "--oneline"]);
//! detach_std_command(&mut cmd);
//! cmd.stdin(Stdio::null());
//! cmd.envs(pager_env());
//! ```

// A panic on a teardown path leaks whatever it was about to free; tests panic freely.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]
#![deny(clippy::indexing_slicing)]

use std::collections::HashMap;
use std::io;

mod bundled_git;
pub use bundled_git::{
    BundledGit, PathBase, bundled_git, bundled_git_at, prepend_bundled_git_path,
    prepend_child_path, version_key,
};

mod child_wait;
pub use child_wait::{is_child_wait_identity_uncertain, spawn_child_reaper, wait_child_bounded};

mod kill_on_drop;
pub use kill_on_drop::KillOnDrop;

mod process_resources;
pub use process_resources::{
    ProcessCpu, ProcessResources, process_memory_limit, process_start_time, sample_process_cpu,
    sample_process_memory, sample_process_resources,
};

mod process_scope;
pub use process_scope::{ProcessScope, global_process_scope};

pub mod kept_resources;

/// How long a shell gets to forward a hangup to its jobs before it is killed.
pub const HANGUP_GRACE: std::time::Duration = std::time::Duration::from_millis(200);

pub mod runtime;

// ---------------------------------------------------------------------------
// TTY detach — pre_exec building block
// ---------------------------------------------------------------------------

/// Detach from the controlling TTY by starting a new session. `Stdio::null()` only redirects fd 0; programs like `ssh`,
/// `ssh-add`, and interactive shells (`zsh -i`) bypass it by opening `/dev/tty` directly. SAFETY: Must only be called
/// inside a `pre_exec` hook (between `fork` and `exec`). Both `setsid()` and `setpgid()` are async-signal-safe (POSIX).
#[cfg(unix)]
pub fn detach_from_tty() -> io::Result<()> {
    use nix::errno::Errno;
    use nix::unistd::{Pid, setpgid, setsid};

    match setsid() {
        Ok(_) => Ok(()),
        Err(Errno::EPERM) => {
            setpgid(Pid::from_raw(0), Pid::from_raw(0))
                .map_err(|e| io::Error::from_raw_os_error(e as i32))?;
            Ok(())
        }
        Err(e) => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

/// No-op on non-Unix platforms.
#[cfg(not(unix))]
pub fn detach_from_tty() -> io::Result<()> {
    Ok(())
}

/// The score is inherited across `fork`, so a protected parent would otherwise shield everything it spawns, leaving a
/// runaway command unkillable. Best-effort: failing the spawn is worse than keeping the inherited score. SAFETY: Safe
/// between `fork` and `exec`: raw `open`/`write`/`close` only, which are async-signal-safe and allocation-free.
#[cfg(target_os = "linux")]
pub fn reset_oom_score_adj() -> io::Result<()> {
    const PATH: &[u8] = b"/proc/self/oom_score_adj\0";
    // SAFETY: `PATH` is a NUL-terminated `'static` literal and `value` is passed
    // with its own length; both pointers stay valid for the calls.
    unsafe {
        let fd = libc::open(PATH.as_ptr().cast(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return Ok(());
        }
        let value = b"0\n";
        libc::write(fd, value.as_ptr().cast(), value.len());
        libc::close(fd);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn reset_oom_score_adj() -> io::Result<()> {
    Ok(())
}

/// Set by the launcher of the cyber tool server, which itself runs under a
/// protective (negative) `oom_score_adj`, so the commands it spawns stay
/// ordinary OOM candidates instead of inheriting that protection.
#[cfg(unix)]
pub const RESET_CHILD_OOM_ENV: &str = "GROK_TOOLS_RESET_CHILD_OOM";

/// Lowering the score needs root/`CAP_SYS_RESOURCE`; the error distinguishes a real misconfiguration (`PermissionDenied`)
/// from an expected non-procfs environment (`NotFound`). The score is inherited across `fork`, so a caller that gets `Ok`
/// MUST arm [`RESET_CHILD_OOM_ENV`] or its whole subtree inherits the protection.
#[cfg(target_os = "linux")]
pub fn protect_from_oom_kill() -> io::Result<()> {
    std::fs::write("/proc/self/oom_score_adj", "-900\n")
}

#[cfg(not(target_os = "linux"))]
pub fn protect_from_oom_kill() -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(unix)]
pub fn detach_from_tty_reset_oom() -> io::Result<()> {
    reset_oom_score_adj()?;
    detach_from_tty()
}

/// Must be called pre-fork, not from inside the hook: reading the environment
/// is not async-signal-safe.
#[cfg(unix)]
pub fn detach_pre_exec_hook() -> fn() -> io::Result<()> {
    if std::env::var_os(RESET_CHILD_OOM_ENV).is_some() {
        detach_from_tty_reset_oom
    } else {
        detach_from_tty
    }
}

// ---------------------------------------------------------------------------
// tokio::process::Command wrapper
// ---------------------------------------------------------------------------

/// Detach a `tokio::process::Command` from the parent's controlling TTY/console. Unix: `pre_exec` hook calling `setsid`
/// (EPERM fallback: `setpgid`); Windows: `CREATE_NO_WINDOW`. Do NOT add `DETACHED_PROCESS` — it breaks stdio pipe
/// inheritance for grandchildren (`cmd.exe` → `node`). Detach only: the child's `PATH` is left alone, so a caller that
/// `env_clear`ed and installed its own keeps it. A spawn that resolves `git` by name adds [`prepend_bundled_git_path`]
/// itself.
pub fn detach_command(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        // SAFETY: every hook `detach_pre_exec_hook` can return is async-signal-safe,
        // and the env read that selects one happens here, before fork.
        unsafe {
            cmd.pre_exec(detach_pre_exec_hook());
        }
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }
}

/// Configure a short-lived search child ([`detach_command`], no stdin) that is
/// killed and queued for reaping if its future is dropped (cancellation).
pub fn detach_search_command(cmd: &mut tokio::process::Command) {
    detach_command(cmd);
    // `null_stdio`, not `Stdio::null()`: the latter opens `/dev/null` by path
    // during spawn setup, so an unlinked device fails the spawn outright and
    // takes out search for the rest of the process's life. See `null_stdio`.
    cmd.stdin(null_stdio());
    cmd.kill_on_drop(true);
}

// ---------------------------------------------------------------------------
// Null stdio that outlives /dev/null
// ---------------------------------------------------------------------------

/// A null stdio handle for a child, taken from a descriptor opened once rather than from the `/dev/null` path. Use this
/// instead of [`std::process::Stdio::null`] on every spawn path, for stdin and for discarded stdout/stderr alike. A root
/// `go build -o /dev/null` whose build fails is enough to trigger it: Go removes its `-o` target on failure.
#[cfg(unix)]
pub fn null_stdio() -> std::process::Stdio {
    use std::sync::OnceLock;

    static NULL_FD: OnceLock<Option<std::os::fd::OwnedFd>> = OnceLock::new();

    let cached = NULL_FD
        .get_or_init(|| open_null_fd(std::path::Path::new("/dev/null")).or_else(eof_pipe_fd));
    match cached {
        // dup(2) per spawn: `Stdio` takes ownership, the cache keeps the original.
        Some(fd) => fd
            .try_clone()
            .map_or_else(|_| std::process::Stdio::null(), std::process::Stdio::from),
        None => std::process::Stdio::null(),
    }
}

/// Windows has no `/dev/null` path to lose; `Stdio::null()` is already a handle.
#[cfg(windows)]
pub fn null_stdio() -> std::process::Stdio {
    std::process::Stdio::null()
}

/// Read-only descriptor for `path`, or `None` if it cannot be opened. Split out so the "the descriptor outlives the path"
/// property can be tested against an ordinary file, without a mount namespace or root.
#[cfg(unix)]
fn open_null_fd(path: &std::path::Path) -> Option<std::os::fd::OwnedFd> {
    // Read AND write, because one cached descriptor serves both directions: stdin reads EOF from it, stdout/stderr discard
    // into it. This mirrors `Stdio::null()` itself, which opens `/dev/null` readable for stdin and writable for
    // stdout/stderr. `OpenOptions` sets CLOEXEC, so the cached fd is not inherited wholesale.
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .ok()
        .map(Into::into)
}

/// That matters more here than for an ordinary pipe: a concurrent `fork`/`exec` landing between `pipe()` and
/// `fcntl(F_SETFD)` could inherit the write end, and a child holding it open means no reader of the cached read end ever
/// sees EOF — a child given it as stdin would block instead of starting cleanly.
#[cfg(unix)]
fn eof_pipe_fd() -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let mut fds = [0 as libc::c_int; 2];

    // SAFETY: `fds` is a valid, writable two-element array for the call's duration.
    #[cfg(target_os = "linux")]
    let created = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    // SAFETY: same.
    #[cfg(not(target_os = "linux"))]
    let created = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if created != 0 {
        return None;
    }

    // SAFETY: the pipe call reported success, so both descriptors are open and unowned.
    let [read_fd, write_fd] = fds;
    let (read, write) = unsafe {
        (
            OwnedFd::from_raw_fd(read_fd),
            OwnedFd::from_raw_fd(write_fd),
        )
    };

    // Non-Linux has no atomic form: close the window as fast as possible and
    // accept it, as the sibling helper does.
    #[cfg(not(target_os = "linux"))]
    {
        use std::os::fd::AsRawFd;
        for fd in [read.as_raw_fd(), write.as_raw_fd()] {
            // SAFETY: both descriptors are live and owned here.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }

    // Closing the write end is what turns reads into an immediate EOF.
    drop(write);
    Some(read)
}

// ---------------------------------------------------------------------------
// std::process::Command wrapper
// ---------------------------------------------------------------------------

/// This is the `std` counterpart of [`detach_command`] (which only works with `tokio::process::Command`). Use this when
/// you need to spawn via `std::process::Command` — e.g. in synchronous code or `spawn_blocking`. Unix: `pre_exec` hook
/// calling `setsid` (EPERM fallback: `setpgid`); Windows: `CREATE_NO_WINDOW`. Detach only; see [`detach_command`] for why
/// the child's `PATH` is not touched.
pub fn detach_std_command(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: every hook `detach_pre_exec_hook` can return is async-signal-safe,
        // and the env read that selects one happens here, before fork.
        unsafe {
            cmd.pre_exec(detach_pre_exec_hook());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }
}

// ---------------------------------------------------------------------------
// Parent-death binding — Linux PR_SET_PDEATHSIG
// ---------------------------------------------------------------------------

/// The `pre_exec` body for [`kill_on_parent_death_std`]: arm `PR_SET_PDEATHSIG` and close the classic pdeathsig race
/// (parent died between `fork` and `prctl`, so the signal will never fire) by comparing `getppid()` against the pid
/// captured at spawn time.
#[cfg(target_os = "linux")]
fn bind_to_parent_death(
    parent_pid: u32,
    armed_thread: std::thread::ThreadId,
    signal: libc::c_int,
) -> io::Result<()> {
    // Post-fork, TLS is a copy of the SPAWNING thread's, so this observes
    // which thread called `spawn()`.
    if cfg!(debug_assertions) && std::thread::current().id() != armed_thread {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    // SAFETY: prctl(PR_SET_PDEATHSIG, …) only sets the calling process's
    // parent-death signal; it reads/writes no caller memory.
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, signal as libc::c_ulong) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // Parent already gone (pdeathsig can no longer fire): exit instead of orphaning. A reparented child sees a ppid
    // different from the pid the spawn site captured. SAFETY: getppid/_exit are async-signal-safe and take no pointers.
    if unsafe { libc::getppid() } as u32 != parent_pid {
        unsafe { libc::_exit(0) };
    }
    Ok(())
}

/// Never apply it to processes designed to outlive the client — leader daemons, workspace servers, backgrounded user
/// tasks. Composable with [`detach_std_command`]: `pre_exec` hooks run in registration order, and `setsid`/`setpgid` do
/// not clear the parent-death signal, so this can be applied before or after a `detach_*` helper.
pub fn kill_on_parent_death_std(cmd: &mut std::process::Command) {
    #[cfg(target_os = "linux")]
    kill_on_parent_death_std_with(cmd, libc::SIGTERM);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cmd;
    }
}

/// SIGTERM (the default) lets the child run its graceful shutdown; pass `libc::SIGKILL` when the child must die even if
/// it is wedged and cannot service a catchable signal — e.g. the PTY e2e pager children that leaked on CI precisely
/// because they were unresponsive to the master-close SIGHUP. All caveats of [`kill_on_parent_death_std`] apply.
#[cfg(target_os = "linux")]
pub fn kill_on_parent_death_std_with(cmd: &mut std::process::Command, signal: libc::c_int) {
    use std::os::unix::process::CommandExt;
    let parent_pid = std::process::id();
    let armed_thread = std::thread::current().id();
    // SAFETY: bind_to_parent_death calls only async-signal-safe libc
    // functions and builds errors without allocating (see its docs for
    // the debug-only TLS read). Satisfies the pre_exec contract.
    unsafe {
        cmd.pre_exec(move || bind_to_parent_death(parent_pid, armed_thread, signal));
    }
}

/// No-op elsewhere. Unlike the spawn-time helper there is no ppid race check: a direct parent at pid 1 is legitimate here
/// (containers where the client is PID 1), so an already-dead parent is indistinguishable from that case. Always `Ok(())`
/// on non-Linux platforms (no-op). Never from daemons designed to outlive their spawner.
pub fn kill_current_process_on_parent_death() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl(PR_SET_PDEATHSIG, …) only sets the calling process's
        // parent-death signal; it reads/writes no caller memory.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Process group lifecycle
// ---------------------------------------------------------------------------

/// Bound on waiting for an already-killed child (or its pipe readers) before abandoning it. Callers that must not block
/// (tool futures, turn loops) wait at most this long, then abandon the corpse to the runtime's orphan reaper.
pub const KILL_REAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// `None` covers both failure shapes — the bound expired (see [`KILL_REAP_TIMEOUT`]) and `wait()` itself erred (e.g. the
/// child was already reaped elsewhere) — the caller's obligation is identical in either case: the kill signal is already
/// delivered, there is no status to report, and the corpse is left to tokio's orphan reaper.
pub async fn reap_killed_bounded(
    child: &mut tokio::process::Child,
    bound: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    match tokio::time::timeout(bound, child.wait()).await {
        Ok(res) => res.ok(),
        Err(_elapsed) => None,
    }
}

/// True when `pid` is gone or a zombie awaiting reap — i.e. no longer running.
/// Test/assertion observation only — production liveness checks must use
/// [`ProcessGroup::has_live_members`], which counts zombies as live.
#[cfg(unix)]
pub fn process_not_running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            // State is the first field after the parenthesized comm.
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .and_then(|rest| rest.trim_start().chars().next())
                .is_some_and(|state| state == 'Z'),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        match std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
        {
            // Can't tell; report "running" so callers fail loudly.
            Err(_) => false,
            Ok(out) => {
                let stat = String::from_utf8_lossy(&out.stdout);
                let stat = stat.trim();
                stat.is_empty() || stat.starts_with('Z')
            }
        }
    }
}

/// Configure a command so the spawned child becomes the leader of a new
/// process group.
pub fn new_process_group(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP.0);
    }
}

/// A Unix process-group id validated as safe to pass to `killpg`. [`ProcessGroupId::new`] rejects all three, so holding
/// one is a standing guarantee that `killpg` can only ever reach a real, foreign group — the highest-blast-radius
/// primitive in process teardown is validated once, at enrollment, rather than re-checked at each call site.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessGroupId(u32);

#[cfg(unix)]
impl ProcessGroupId {
    /// A child spawned into its own group (`setpgid`/`setsid`, e.g. via [`new_process_group`] or a `detach_*` helper) always
    /// has a leader pid `> 1` distinct from the caller's pgid, so a well-formed enrollment never trips this — it only catches
    /// a child that was never grouped, which would otherwise broadcast the kill.
    pub fn new(pid: u32) -> io::Result<Self> {
        if pid <= 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing degenerate process-group id {pid} (0 = own group, 1 = init)"),
            ));
        }
        // killpg_unix casts `pid as i32`; values > i32::MAX wrap to negative,
        // and killpg with a negative pgid returns EINVAL on Linux/macOS. Reject
        // here so the invariant is safe-by-construction, not safe-by-OS-quirk.
        if pid > i32::MAX as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("process-group id {pid} exceeds i32::MAX; cannot be used with killpg"),
            ));
        }
        if i64::from(pid) == i64::from(nix::unistd::getpgrp().as_raw()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to killpg the caller's own process group ({pid})"),
            ));
        }
        Ok(Self(pid))
    }

    /// The validated raw process-group id.
    pub fn get(self) -> u32 {
        self.0
    }
}

/// Unix: holds the validated group-leader id ([`ProcessGroupId`]); dispatches to `killpg(pgid, signal)`; Windows: holds a
/// Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. On Windows, drop terminates every process in the job. On Unix,
/// drop is a no-op — call [`kill`](Self::kill) or [`terminate`](Self::terminate) explicitly.
pub struct ProcessGroup {
    /// `None` until a child is enrolled via [`Self::attach_pid`]; then `Some` holds a killpg-safe id. The pid is set once at
    /// attach and never auto-cleared — PID-reuse safety comes from the *owner* dropping this group (its `Arc`) at reap, after
    /// which nothing can `kill` it, not from this field resetting itself.
    #[cfg(unix)]
    leader: Option<ProcessGroupId>,
    #[cfg(unix)]
    tokio_owns_leader: bool,
    #[cfg(windows)]
    job: windows::Win32::Foundation::HANDLE,
    /// Set for a shell that owns a terminal, whose job-control children only
    /// die if the shell is asked to hang up first.
    hangup_first: bool,
}

#[cfg(windows)]
unsafe impl Send for ProcessGroup {}
#[cfg(windows)]
unsafe impl Sync for ProcessGroup {}

impl ProcessGroup {
    pub fn new() -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                leader: None,
                tokio_owns_leader: false,
                hangup_first: false,
            })
        }
        #[cfg(windows)]
        {
            use std::mem::{size_of, zeroed};
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::JobObjects::{
                CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            };
            use windows::core::PCWSTR;

            let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
                .map_err(|e| io::Error::other(format!("CreateJobObjectW: {e}")))?;

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let result = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if let Err(e) = result {
                let _ = unsafe { CloseHandle(job) };
                return Err(io::Error::other(format!("SetInformationJobObject: {e}")));
            }

            Ok(Self {
                job,
                hangup_first: false,
            })
        }
    }

    pub fn attach(&mut self, child: &tokio::process::Child) -> io::Result<()> {
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("ProcessGroup::attach: child has already exited"))?;
        self.attach_pid(pid)?;
        #[cfg(unix)]
        {
            self.tokio_owns_leader = true;
        }
        Ok(())
    }

    /// Attach a `std::process::Child` (rather than tokio's). The process must be (or lead) its own group/job — e.g. spawned
    /// via [`new_process_group`] (Unix `setpgid`) or a `detach_*` helper (Unix `setsid`) — otherwise `kill` would signal the
    /// wrong group. Windows uses the child's stable process handle (`AsHandle`) rather than `OpenProcess` by PID.
    pub fn attach_std(&mut self, child: &std::process::Child) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.attach_pid(child.id())
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::{AsHandle, AsRawHandle};
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::JobObjects::AssignProcessToJobObject;

            let process_handle = HANDLE(child.as_handle().as_raw_handle());
            // SAFETY: both handles are valid and borrowed for the duration of the call.
            unsafe { AssignProcessToJobObject(self.job, process_handle) }
                .map_err(|e| io::Error::other(format!("AssignProcessToJobObject: {e}")))
        }
    }

    /// Attach an already-spawned process by raw PID. The process must be (or lead) its own group/job — e.g. spawned via
    /// [`new_process_group`] (Unix `setpgid`) or a `detach_*` helper (Unix `setsid`) — otherwise `kill` would signal the
    /// wrong group.
    pub fn attach_pid(&mut self, pid: u32) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.leader = Some(ProcessGroupId::new(pid)?);
            Ok(())
        }
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::JobObjects::AssignProcessToJobObject;
            use windows::Win32::System::Threading::{
                OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
            };

            let process_handle =
                unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
                    .map_err(|e| io::Error::other(format!("OpenProcess({pid}): {e}")))?;

            let assign_result = unsafe { AssignProcessToJobObject(self.job, process_handle) };
            let _ = unsafe { CloseHandle(process_handle) };

            assign_result
                .map_err(|e| io::Error::other(format!("AssignProcessToJobObject({pid}): {e}")))
        }
    }

    pub fn terminate(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.killpg_unix(nix::sys::signal::Signal::SIGTERM)
        }
        #[cfg(windows)]
        {
            self.terminate_job(1)
        }
    }

    pub fn kill(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.killpg_unix(nix::sys::signal::Signal::SIGKILL)
        }
        #[cfg(windows)]
        {
            self.terminate_job(1)
        }
    }

    pub fn kill_and_reap(&self, bound: std::time::Duration) {
        let _ = self.kill();
        #[cfg(unix)]
        {
            reap_group(self, bound);
        }
        #[cfg(not(unix))]
        {
            let _ = bound;
        }
    }

    pub fn schedule_reap(
        self: &std::sync::Arc<Self>,
        bound: std::time::Duration,
    ) -> Option<tokio::task::JoinHandle<()>> {
        #[cfg(unix)]
        {
            let group = std::sync::Arc::clone(self);
            let reap = move || reap_group(&group, bound);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                return Some(handle.spawn_blocking(reap));
            }
            let _ = std::thread::Builder::new()
                .name("process-group-reaper".into())
                .spawn(reap);
            None
        }
        #[cfg(not(unix))]
        {
            let _ = (self, bound);
            None
        }
    }

    /// Let the group's descendants outlive this handle's drop (Windows clears
    /// kill-on-close; Unix drop never kills). Call on the success path.
    pub fn preserve_descendants(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::mem::{size_of, zeroed};
            use windows::Win32::System::JobObjects::{
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            };
            // LimitFlags left at 0 (no kill-on-close), so the drop's `CloseHandle`
            // no longer terminates the job's processes.
            let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            unsafe {
                SetInformationJobObject(
                    self.job,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            }
            .map_err(|e| io::Error::other(format!("SetInformationJobObject(preserve): {e}")))
        }
    }

    /// Whether any process still exists in this group. `None` where the platform cannot say (Windows, `EPERM`); treat it as
    /// alive. Over-reports, never under-reports: an unreaped zombie is still a process, so it counts as live. Filtering
    /// zombies out would let a reaped leader with a live descendant look empty.
    pub fn has_live_members(&self) -> Option<bool> {
        #[cfg(unix)]
        {
            members_live(self.leader)
        }
        #[cfg(windows)]
        {
            None
        }
    }

    /// Ask an interactive shell to hang up. Its job-control children each live
    /// in their own process group, which no `killpg` here reaches, but a shell
    /// forwards the hangup to them before it exits.
    pub fn hangup(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.killpg_unix(nix::sys::signal::Signal::SIGHUP)?;
            // A stopped shell cannot forward the hangup until it resumes.
            self.killpg_unix(nix::sys::signal::Signal::SIGCONT)
        }
        #[cfg(windows)]
        {
            Ok(())
        }
    }

    /// Whether teardown should hang this group up before killing it. Never on
    /// Windows, where the hangup is a no-op and the Job Object takes the tree.
    pub fn wants_hangup(&self) -> bool {
        cfg!(unix) && self.hangup_first
    }

    /// Mark this group as a terminal-owning shell. See [`Self::hangup`].
    pub fn hang_up_before_kill(&mut self) {
        self.hangup_first = true;
    }

    /// The validated raw process-group id, once a child is attached.
    pub fn group_id(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            self.leader.map(ProcessGroupId::get)
        }
        #[cfg(windows)]
        {
            None
        }
    }

    #[cfg(unix)]
    fn killpg_unix(&self, signal: nix::sys::signal::Signal) -> io::Result<()> {
        // `leader` is `None` until a child is enrolled, and a `ProcessGroupId`
        // is killpg-safe by construction (never 0/1/own-group), so this can only
        // ever signal a real, foreign group.
        let Some(leader) = self.leader else {
            return Ok(());
        };
        nix::sys::signal::killpg(nix::unistd::Pid::from_raw(leader.get() as i32), signal)
            .map_err(|e| io::Error::from_raw_os_error(e as i32))
    }

    #[cfg(windows)]
    fn terminate_job(&self, exit_code: u32) -> io::Result<()> {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        unsafe { TerminateJobObject(self.job, exit_code) }
            .map_err(|e| io::Error::other(format!("TerminateJobObject: {e}")))
    }
}

/// The process group a live pid belongs to; `None` when the pid is gone.
#[cfg(not(unix))]
pub fn process_group_of(_pid: u32) -> Option<u32> {
    None
}

#[cfg(unix)]
pub fn process_group_of(pid: u32) -> Option<u32> {
    nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid as i32)))
        .ok()
        .map(|pgid| pgid.as_raw() as u32)
}

/// Stable identity for a live process: pid plus kernel start time when the
/// platform can read it. Start time guards against pid reuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time_secs: Option<u64>,
}

/// One current process in a group, with its parent for descendant walks.
#[derive(Clone, Debug)]
pub struct ProcessNode {
    pub identity: ProcessIdentity,
    pub ppid: u32,
}

/// True when `pid` is alive (signal 0 succeeds) and its start time is readable.
#[cfg(unix)]
pub fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    alive.then(|| ProcessIdentity {
        pid,
        start_time_secs: process_start_time_secs(pid),
    })
}

#[cfg(not(unix))]
pub fn process_identity(_pid: u32) -> Option<ProcessIdentity> {
    None
}

#[cfg(unix)]
pub fn process_parent_pid(pid: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let written = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                std::ptr::addr_of_mut!(info).cast(),
                size,
            )
        };
        (written == size).then_some(info.pbi_ppid)
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = stat.rsplit_once(')')?.1.trim();
        rest.split_whitespace().nth(1)?.parse().ok()
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    {
        let _ = pid;
        None
    }
}

#[cfg(not(unix))]
pub fn process_parent_pid(_pid: u32) -> Option<u32> {
    None
}

/// Current members of `pgid` with identity and parent.
#[cfg(unix)]
pub fn process_group_nodes(pgid: u32) -> Vec<ProcessNode> {
    process_group_members(pgid)
        .into_iter()
        .filter_map(|pid| {
            Some(ProcessNode {
                identity: process_identity(pid)?,
                ppid: process_parent_pid(pid)?,
            })
        })
        .collect()
}

#[cfg(not(unix))]
pub fn process_group_nodes(_pgid: u32) -> Vec<ProcessNode> {
    Vec::new()
}

/// Moves `pids` and all their descendants in or out of the "background" priority, which macOS runs on the efficient
/// cores at a low clock. Children inherit it when they start, so one call at launch covers a command; this walks the
/// tree for the commands that already run. Does nothing on other platforms, where no priority lowers the clock.
#[cfg(target_os = "macos")]
pub fn set_background_priority(pids: &[u32], background: bool) {
    let priority = if background { libc::PRIO_DARWIN_BG } else { 0 };
    let mut pending = pids.to_vec();
    let mut seen = std::collections::HashSet::new();
    while let Some(pid) = pending.pop() {
        // The kernel reads pid 0 as the caller, which must keep its own priority.
        if pid == 0 || !seen.insert(pid) {
            continue;
        }
        // Parent first: a child it starts from here on inherits the new priority, and the list below has the others.
        unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, pid, priority) };
        let mut children = [0 as libc::pid_t; 1024];
        let count = unsafe {
            libc::proc_listchildpids(
                pid as libc::pid_t,
                children.as_mut_ptr().cast(),
                std::mem::size_of_val(&children) as libc::c_int,
            )
        };
        let count = usize::try_from(count).unwrap_or(0);
        pending.extend(children.iter().take(count).map(|child| *child as u32));
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_background_priority(_pids: &[u32], _background: bool) {}

/// Pids to signal for a recorded member set: current nodes whose own identity
/// matches a recorded member, or whose parent chain reaches one. Unknown
/// members are never included.
pub fn pids_matching_recorded(recorded: &[ProcessIdentity], nodes: &[ProcessNode]) -> Vec<u32> {
    let recorded_live: std::collections::HashSet<u32> = nodes
        .iter()
        .filter(|node| {
            recorded.iter().any(|member| {
                member.pid == node.identity.pid
                    && matches!(
                        (member.start_time_secs, node.identity.start_time_secs),
                        (Some(a), Some(b)) if a == b
                    )
            })
        })
        .map(|node| node.identity.pid)
        .collect();
    let parents: std::collections::HashMap<u32, u32> = nodes
        .iter()
        .map(|node| (node.identity.pid, node.ppid))
        .collect();
    nodes
        .iter()
        .filter(|node| {
            if recorded_live.contains(&node.identity.pid) {
                return true;
            }
            let mut parent = node.ppid;
            for _ in 0..64 {
                if recorded_live.contains(&parent) {
                    return true;
                }
                match parents.get(&parent) {
                    Some(next) if *next != parent => parent = *next,
                    _ => break,
                }
            }
            false
        })
        .map(|node| node.identity.pid)
        .collect()
}

fn recorded_members()
-> &'static std::sync::Mutex<std::collections::HashMap<u32, Vec<ProcessIdentity>>> {
    static MEMBERS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<u32, Vec<ProcessIdentity>>>,
    > = std::sync::OnceLock::new();
    MEMBERS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub fn remember_group_members(pgid: u32, members: Vec<ProcessIdentity>) {
    recorded_members()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(pgid, members);
}

pub fn forget_group_members(pgid: u32) {
    recorded_members()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&pgid);
}

pub fn recorded_group_members(pgid: u32) -> Vec<ProcessIdentity> {
    recorded_members()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&pgid)
        .cloned()
        .unwrap_or_default()
}

/// Signal only recorded members of `pgid` (and their descendants), one pid at a
/// time. Returns false when no recorded member is still alive, which means the
/// pgid is not ours to signal anymore.
#[cfg(unix)]
pub fn signal_recorded_group(pgid: u32, signal: i32) -> bool {
    let recorded = recorded_group_members(pgid);
    if recorded.is_empty() {
        return false;
    }
    let pids = pids_matching_recorded(&recorded, &process_group_nodes(pgid));
    if pids.is_empty() {
        return false;
    }
    for pid in pids {
        unsafe {
            libc::kill(pid as libc::pid_t, signal);
        }
    }
    true
}

#[cfg(not(unix))]
pub fn signal_recorded_group(_pgid: u32, _signal: i32) -> bool {
    false
}

#[cfg(unix)]
pub fn hangup_recorded_group(pgid: u32) -> bool {
    signal_recorded_group(pgid, libc::SIGHUP)
}

#[cfg(not(unix))]
pub fn hangup_recorded_group(_pgid: u32) -> bool {
    false
}

#[cfg(unix)]
pub fn terminate_recorded_group(pgid: u32) -> bool {
    signal_recorded_group(pgid, libc::SIGTERM)
}

#[cfg(unix)]
pub fn kill_recorded_group(pgid: u32) -> bool {
    signal_recorded_group(pgid, libc::SIGKILL)
}

#[cfg(not(unix))]
pub fn terminate_recorded_group(_pgid: u32) -> bool {
    false
}

#[cfg(not(unix))]
pub fn kill_recorded_group(_pgid: u32) -> bool {
    false
}

/// Read the value of GROK_SESSION_ID from a process environment when the OS
/// exposes it. Apple platform binaries hide other processes' environments;
/// this then returns None.
#[cfg(target_os = "macos")]
pub fn process_env_session_id(pid: u32) -> Option<String> {
    sysctl_session_id(pid).or_else(|| ps_session_id(pid))
}

#[cfg(target_os = "macos")]
fn sysctl_session_id(pid: u32) -> Option<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut size = 0usize;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let bytes = &buf[..size];
    let needle = b"GROK_SESSION_ID=";
    let start = bytes.windows(needle.len()).position(|w| w == needle)? + needle.len();
    let end = bytes[start..].iter().position(|b| *b == 0)? + start;
    Some(String::from_utf8_lossy(&bytes[start..end]).into_owned())
}

#[cfg(target_os = "macos")]
fn ps_session_id(pid: u32) -> Option<String> {
    #[allow(clippy::disallowed_methods)]
    let output = std::process::Command::new("ps")
        .args(["-Eww", "-p", &pid.to_string(), "-o", "command="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let marker = "GROK_SESSION_ID=";
    let start = text.find(marker)? + marker.len();
    let end = text[start..]
        .find(char::is_whitespace)
        .unwrap_or(text.len() - start);
    Some(text[start..start + end].to_owned())
}

#[cfg(target_os = "linux")]
pub fn process_env_session_id(pid: u32) -> Option<String> {
    let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    bytes
        .split(|b| *b == 0)
        .find_map(|entry| entry.strip_prefix(b"GROK_SESSION_ID="))
        .map(|value| String::from_utf8_lossy(value).into_owned())
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub fn process_env_session_id(_pid: u32) -> Option<String> {
    None
}

#[cfg(not(unix))]
pub fn process_env_session_id(_pid: u32) -> Option<String> {
    None
}

#[cfg(unix)]
fn process_uid(pid: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let written = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                std::ptr::addr_of_mut!(info).cast(),
                size,
            )
        };
        (written == size).then_some(info.pbi_uid)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(format!("/proc/{pid}"))
            .ok()
            .map(|m| m.uid())
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    {
        let _ = pid;
        None
    }
}

#[cfg(unix)]
fn all_pids() -> Vec<u32> {
    #[cfg(target_os = "macos")]
    {
        // PROC_ALL_PIDS = 1.
        let needed = unsafe { libc::proc_listpids(1, 0, std::ptr::null_mut(), 0) };
        if needed <= 0 {
            return Vec::new();
        }
        let count = needed as usize / std::mem::size_of::<libc::c_int>() + 16;
        let mut pids = vec![0 as libc::c_int; count];
        let size = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
        let written = unsafe { libc::proc_listpids(1, 0, pids.as_mut_ptr().cast(), size) };
        if written <= 0 {
            return Vec::new();
        }
        pids.truncate(written as usize / std::mem::size_of::<libc::c_int>());
        pids.into_iter()
            .filter(|pid| *pid > 0)
            .map(|pid| pid as u32)
            .collect()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir("/proc")
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    {
        Vec::new()
    }
}

/// Signal processes of this uid whose env GROK_SESSION_ID is in the given set,
/// excluding tracked commands and kept pids. One bounded pass; each pid's
/// start time is read before signalling.
#[cfg(unix)]
pub fn signal_env_session_processes(
    session_ids: &std::collections::HashSet<String>,
    exclude: &std::collections::HashSet<u32>,
    signal: i32,
) -> usize {
    if session_ids.is_empty() {
        return 0;
    }
    let Ok(kept) = crate::kept_resources::load() else {
        // Unknown keep state means nothing may be signalled from this sweep.
        return 0;
    };
    let all = all_pids();
    let parents: std::collections::HashMap<u32, u32> = all
        .iter()
        .filter_map(|pid| Some((*pid, process_parent_pid(*pid)?)))
        .collect();
    let groups: std::collections::HashMap<u32, u32> = all
        .iter()
        .filter_map(|pid| Some((*pid, process_group_of(*pid)?)))
        .collect();
    let mut protected = std::collections::HashSet::new();
    for pid in &all {
        let Some(live_start) = process_start_time_secs(*pid) else {
            continue;
        };
        let kept_live = kept.iter().any(|entry| {
            entry.pid == *pid
                && matches!(
                    (entry.start_time_secs, live_start),
                    (Some(recorded), live) if recorded == live
                )
        });
        if !kept_live {
            continue;
        }
        protected.insert(*pid);
        if let Some(group) = groups.get(pid) {
            for (member, member_group) in &groups {
                if member_group == group {
                    protected.insert(*member);
                }
            }
        }
    }
    loop {
        let before = protected.len();
        for pid in &all {
            if parents
                .get(pid)
                .is_some_and(|parent| protected.contains(parent))
            {
                protected.insert(*pid);
            }
        }
        if protected.len() == before {
            break;
        }
    }
    let own_uid = unsafe { libc::geteuid() };
    let own_pid = std::process::id();
    let mut signalled = 0;
    for pid in all {
        if pid == own_pid || exclude.contains(&pid) || protected.contains(&pid) {
            continue;
        }
        if process_uid(pid) != Some(own_uid) {
            continue;
        }
        let Some(session_id) = process_env_session_id(pid) else {
            continue;
        };
        if !session_ids.contains(&session_id) {
            continue;
        }
        if crate::kept_resources::pid_is_kept(pid) {
            continue;
        }
        let Some(start) = process_start_time_secs(pid) else {
            continue;
        };
        if process_start_time_secs(pid) != Some(start) {
            continue;
        }
        unsafe {
            libc::kill(pid as libc::pid_t, signal);
        }
        signalled += 1;
    }
    signalled
}

#[cfg(not(unix))]
pub fn signal_env_session_processes(
    _session_ids: &std::collections::HashSet<String>,
    _exclude: &std::collections::HashSet<u32>,
    _signal: i32,
) -> usize {
    0
}

#[cfg(unix)]
pub fn terminate_env_session_processes(
    session_ids: &std::collections::HashSet<String>,
    exclude: &std::collections::HashSet<u32>,
) -> usize {
    signal_env_session_processes(session_ids, exclude, libc::SIGTERM)
}

#[cfg(unix)]
pub fn kill_env_session_processes(
    session_ids: &std::collections::HashSet<String>,
    exclude: &std::collections::HashSet<u32>,
) -> usize {
    signal_env_session_processes(session_ids, exclude, libc::SIGKILL)
}

#[cfg(not(unix))]
pub fn terminate_env_session_processes(
    _session_ids: &std::collections::HashSet<String>,
    _exclude: &std::collections::HashSet<u32>,
) -> usize {
    0
}

#[cfg(not(unix))]
pub fn kill_env_session_processes(
    _session_ids: &std::collections::HashSet<String>,
    _exclude: &std::collections::HashSet<u32>,
) -> usize {
    0
}

/// Kernel start time in epoch seconds for `pid`. macOS read is cheap
/// (`pbi_start_tvsec`); Linux derives it from `/proc/<pid>/stat`.
#[cfg(target_os = "macos")]
pub fn process_start_time_secs(pid: u32) -> Option<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::addr_of_mut!(info).cast(),
            size,
        )
    };
    (written == size).then_some(info.pbi_start_tvsec)
}

#[cfg(target_os = "linux")]
pub fn process_start_time_secs(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1.trim();
    // Field 22 (starttime), zero-based after the parenthesised comm and state.
    let start_ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    let proc_stat = std::fs::read_to_string("/proc/stat").ok()?;
    let btime: u64 = proc_stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks <= 0 {
        return None;
    }
    Some(btime + start_ticks / ticks as u64)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub fn process_start_time_secs(_pid: u32) -> Option<u64> {
    None
}

#[cfg(not(unix))]
pub fn process_start_time_secs(_pid: u32) -> Option<u64> {
    None
}

/// Every live pid whose process group is `pgid`. Best effort, for logging.
#[cfg(not(unix))]
pub fn process_group_members(_pgid: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(unix)]
pub fn process_group_members(pgid: u32) -> Vec<u32> {
    #[cfg(target_os = "macos")]
    {
        // PROC_ALL_PIDS = 1; libc does not expose the constant.
        let needed = unsafe { libc::proc_listpids(1, 0, std::ptr::null_mut(), 0) };
        if needed <= 0 {
            return Vec::new();
        }
        let count = needed as usize / std::mem::size_of::<libc::c_int>() + 16;
        let mut pids = vec![0 as libc::c_int; count];
        let written = unsafe {
            libc::proc_listpids(
                1,
                0,
                pids.as_mut_ptr().cast(),
                (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int,
            )
        };
        if written <= 0 {
            return Vec::new();
        }
        pids.truncate(written as usize / std::mem::size_of::<libc::c_int>());
        pids.into_iter()
            .filter(|pid| *pid > 0)
            .filter(|pid| {
                let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
                let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
                let n = unsafe {
                    libc::proc_pidinfo(
                        *pid,
                        libc::PROC_PIDTBSDINFO,
                        0,
                        std::ptr::addr_of_mut!(info).cast(),
                        size,
                    )
                };
                n == size && info.pbi_pgid == pgid
            })
            .map(|pid| pid as u32)
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| {
                std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|stat| {
                        // Field 5 is pgrp; skip the parenthesized comm first.
                        stat.rsplit(')')
                            .next()?
                            .split_whitespace()
                            .nth(2)?
                            .parse::<u32>()
                            .ok()
                    })
                    == Some(pgid)
            })
            .collect()
    }
}

#[cfg(unix)]
fn members_live(leader: Option<ProcessGroupId>) -> Option<bool> {
    let Some(leader) = leader else {
        return Some(false);
    };
    match nix::sys::signal::killpg(nix::unistd::Pid::from_raw(leader.get() as i32), None) {
        Ok(()) => Some(true),
        Err(nix::errno::Errno::ESRCH) => Some(false),
        Err(_) => None,
    }
}

#[cfg(unix)]
fn reap_group(group: &ProcessGroup, bound: std::time::Duration) {
    let Some(leader) = group.leader else {
        return;
    };
    let pgid = leader.get() as i32;
    let deadline = std::time::Instant::now() + bound;
    let tokio_owns_leader = group.tokio_owns_leader;
    loop {
        if members_live(Some(leader)) == Some(false) {
            return;
        }
        if std::time::Instant::now() >= deadline {
            return;
        }

        let skip_leader = tokio_owns_leader && is_our_child(pgid);
        if skip_leader {
            for pid in our_children_in_group(pgid) {
                if pid == pgid {
                    continue;
                }
                let _ = reap_one(nix::unistd::Pid::from_raw(pid));
            }
            if !other_members_live(pgid) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }

        match nix::sys::wait::waitpid(
            nix::unistd::Pid::from_raw(-pgid),
            Some(nix::sys::wait::WaitPidFlag::WNOHANG),
        ) {
            Ok(nix::sys::wait::WaitStatus::StillAlive) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(nix::errno::Errno::ECHILD) => return,
            Err(nix::errno::Errno::EINTR) => {}
            Ok(_) => {}
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

#[cfg(unix)]
fn reap_one(pid: nix::unistd::Pid) -> bool {
    match nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG)) {
        Ok(nix::sys::wait::WaitStatus::StillAlive) => false,
        Ok(_) => true,
        Err(_) => false,
    }
}

#[cfg(unix)]
fn is_our_child(pid: i32) -> bool {
    our_child_pgrp(pid).is_some()
}

#[cfg(all(unix, target_os = "linux"))]
fn our_child_pgrp(pid: i32) -> Option<i32> {
    let (ppid, pgrp) = proc_ppid_pgrp(pid)?;
    (ppid == std::process::id() as i32).then_some(pgrp)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn our_child_pgrp(pid: i32) -> Option<i32> {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
        .ok()
        .map(|_| pid)
}

#[cfg(all(unix, target_os = "linux"))]
fn other_members_live(pgid: i32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if pid == pgid {
            continue;
        }
        if proc_ppid_pgrp(pid).is_some_and(|(_, pgrp)| pgrp == pgid) {
            return true;
        }
    }
    false
}

#[cfg(all(unix, not(target_os = "linux")))]
fn other_members_live(pgid: i32) -> bool {
    let _ = pgid;
    true
}

#[cfg(unix)]
fn our_children_in_group(pgid: i32) -> Vec<i32> {
    #[cfg(target_os = "linux")]
    {
        let mut pids = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                    continue;
                };
                if our_child_pgrp(pid) == Some(pgid) {
                    pids.push(pid);
                }
            }
        }
        if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
            for task in tasks.flatten() {
                let Ok(text) = std::fs::read_to_string(task.path().join("children")) else {
                    continue;
                };
                for token in text.split_whitespace() {
                    let Ok(pid) = token.parse::<i32>() else {
                        continue;
                    };
                    if pid == pgid || pids.contains(&pid) {
                        continue;
                    }
                    if proc_ppid_pgrp(pid).is_some_and(|(_, pgrp)| pgrp == pgid) {
                        pids.push(pid);
                    }
                }
            }
        }
        pids
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pgid;
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn proc_ppid_pgrp(pid: i32) -> Option<(i32, i32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1.trim_start();
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    let ppid = fields.next()?.parse().ok()?;
    let pgrp = fields.next()?.parse().ok()?;
    Some((ppid, pgrp))
}

#[cfg(windows)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.job) };
    }
}

// ---------------------------------------------------------------------------
// Environment variable helpers
// ---------------------------------------------------------------------------

/// Returns environment variables that prevent CLI tools from launching any
/// interactive program that would block waiting for user input — pagers,
/// editors, credential prompts.
pub fn pager_env() -> HashMap<String, String> {
    HashMap::from([
        ("PAGER".to_string(), passthrough_pager().to_string()),
        ("GIT_PAGER".to_string(), passthrough_pager().to_string()),
        ("GH_PAGER".to_string(), passthrough_pager().to_string()),
        ("MANPAGER".to_string(), passthrough_pager().to_string()),
        ("AWS_PAGER".to_string(), String::new()),
        ("SYSTEMD_PAGER".to_string(), passthrough_pager().to_string()),
        ("GIT_EDITOR".to_string(), noop_cmd().to_string()),
        ("GIT_SEQUENCE_EDITOR".to_string(), noop_cmd().to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        // Empty (== unset for gpg) so gpg-agent/pinentry can't grab the TUI's tty; with setsid detach, signing fails cleanly instead of corrupting the screen.
        ("GPG_TTY".to_string(), String::new()),
    ])
}

/// Environment variables set on every git command to suppress interactive prompts.
pub const GIT_AUTH_SUPPRESSION_ENVS: [(&str, &str); 4] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ASKPASS", ""),
    ("GIT_LFS_SKIP_SMUDGE", "1"),
    ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
];

/// Git command with auth/LFS/SSH prompt suppression and `--no-optional-locks`. Respects `GIT_BIN_PATH` for hermetic git
/// in Bazel test sandboxes. `--no-optional-locks` skips *optional* maintenance locks only. Required locks for the
/// requested operation are still taken. Prefer this for readers (`status`, `cat-file`, `rev-parse`).
pub fn git_command() -> std::process::Command {
    let mut cmd = git_command_base();
    cmd.arg("--no-optional-locks");
    cmd
}

/// Like [`git_command`], but omits `--no-optional-locks`.
/// Writers such as `fetch` may take optional maintenance locks besides required ones.
/// Use this for mutating git that must not skip those locks under concurrent restore.
pub fn git_command_locking() -> std::process::Command {
    git_command_base()
}

fn git_command_base() -> std::process::Command {
    let mut hermetic_exec_path: Option<std::path::PathBuf> = None;
    let git = match std::env::var("GIT_BIN_PATH") {
        Ok(p) => {
            let p = std::path::PathBuf::from(p);
            let p = if p.is_relative() {
                std::env::current_dir().unwrap_or_default().join(&p)
            } else {
                p
            };
            // git-minimal spawns subcommands (`git stash` → `git update-index`) through its exec path, which is baked to a
            // build-machine prefix. Helpers live next to the binary, so point the exec path there. Skip the host-fallback wrapper:
            // host git must keep its own exec path.
            if p.file_name().is_some_and(|name| name == "git") {
                hermetic_exec_path = p.parent().map(std::path::Path::to_path_buf);
            }
            p.to_string_lossy().into_owned()
        }
        Err(_) => "git".to_string(),
    };
    let mut cmd = std::process::Command::new(&git);
    detach_std_command(&mut cmd);
    cmd.stdin(std::process::Stdio::null());
    cmd.envs(pager_env());
    for &(key, val) in &GIT_AUTH_SUPPRESSION_ENVS {
        cmd.env(key, val);
    }
    if let Some(exec_path) = hermetic_exec_path {
        cmd.env("GIT_EXEC_PATH", exec_path);
    }
    cmd
}

fn passthrough_pager() -> &'static str {
    #[cfg(unix)]
    {
        "cat"
    }
    #[cfg(not(unix))]
    {
        ""
    }
}

fn noop_cmd() -> &'static str {
    #[cfg(unix)]
    {
        "true"
    }
    #[cfg(not(unix))]
    {
        r"C:\Windows\System32\cmd.exe /c exit 0"
    }
}

// ---------------------------------------------------------------------------
// Stderr redirection — shield TUI output from C-library noise
// ---------------------------------------------------------------------------

/// The dup'd stderr fd that writes to the real terminal. Set once by [`redirect_native_stderr`]. Stored as
/// [`OwnedFd`](std::os::unix::io::OwnedFd) for type safety; the [`OnceLock`](std::sync::OnceLock) keeps it alive for the
/// entire process lifetime.
#[cfg(unix)]
static TUI_STDERR_FD: std::sync::OnceLock<std::os::unix::io::OwnedFd> = std::sync::OnceLock::new();

/// Redirect native stderr (fd 2) to `/dev/null` so that messages written directly to fd 2 by C libraries do not
/// interleave with TUI escape sequences. After this call, all intentional terminal output should go through the `File`
/// obtained from [`dup_tui_stderr`].
pub fn redirect_native_stderr() {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

        // SAFETY: dup(2) is safe on fd 2 (stderr), which is always valid
        // at process start.
        let duped = unsafe { libc::dup(2) };
        if duped < 0 {
            return; // best-effort; don't crash
        }

        // Store the duped fd (as OwnedFd) before redirecting.
        // SAFETY: `duped` is a freshly dup'd, valid file descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(duped) };
        let _ = TUI_STDERR_FD.set(owned);

        // Flush any buffered stderr data before redirecting fd 2 to
        // /dev/null, so nothing is silently lost.
        let _ = std::io::stderr().flush();

        // Open /dev/null and dup2 it onto fd 2.
        let devnull = match std::fs::OpenOptions::new().write(true).open("/dev/null") {
            Ok(f) => f,
            Err(_) => return,
        };
        // SAFETY: devnull.as_raw_fd() is valid; fd 2 is a valid target.
        unsafe { libc::dup2(devnull.as_raw_fd(), 2) };
        // devnull File is dropped here; fd 2 now points at /dev/null.
    }
}

/// Create a new owned `File` that writes to the real terminal stderr. Each caller gets their own fd that they can wrap in
/// a `BufWriter`, pass to a thread, etc. Dropping the returned `File` closes only that caller's dup'd copy — the
/// underlying terminal fd is never affected. If [`redirect_native_stderr`] was not called, this dups normal fd 2.
pub fn dup_tui_stderr() -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::io::{AsRawFd, FromRawFd};
        let source_fd = TUI_STDERR_FD.get().map(|fd| fd.as_raw_fd()).unwrap_or(2);
        // SAFETY: source_fd is either the dup'd stderr (valid for the
        // process lifetime via OnceLock<OwnedFd>) or 2 (normal stderr).
        // dup() returns a new independently-owned fd.
        let new_fd = unsafe { libc::dup(source_fd) };
        if new_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: new_fd is a freshly dup'd, owned file descriptor.
        Ok(unsafe { std::fs::File::from_raw_fd(new_fd) })
    }
    #[cfg(not(unix))]
    {
        // On Windows, `redirect_native_stderr` is a no-op, so fd 2 is always the real stderr. We use `try_clone()` on a
        // temporarily created File to get an independently-owned handle via `DuplicateHandle` — avoiding the `from_raw_handle`
        // footgun where `File` would take ownership of the process stderr handle and close it on drop.
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        let stderr_handle = unsafe {
            windows::Win32::System::Console::GetStdHandle(
                windows::Win32::System::Console::STD_ERROR_HANDLE,
            )
            .map_err(|e| io::Error::other(format!("GetStdHandle: {e}")))?
        };
        // Create a temporary File from the raw handle, clone it (which
        // calls DuplicateHandle internally), then forget the original so
        // it doesn't close the process stderr handle.
        let temp = unsafe { std::fs::File::from_raw_handle(stderr_handle.0 as _) };
        let cloned = temp.try_clone();
        // Prevent `temp` from closing the process stderr handle.
        std::mem::forget(temp);
        cloned
    }
}

/// Restore fd 2 to point to the real terminal stderr. Call this before exiting so that any final messages (panic output,
/// tracing flushes) reach the user's terminal rather than `/dev/null`.
pub fn restore_native_stderr() {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        if let Some(fd) = TUI_STDERR_FD.get() {
            // SAFETY: fd is the dup'd stderr (valid for process lifetime
            // via OnceLock<OwnedFd>). dup2 atomically replaces fd 2 with
            // a copy of fd.
            unsafe { libc::dup2(fd.as_raw_fd(), 2) };
        }
    }
}

/// Returns `true` when running inside Windows Subsystem for Linux (WSL1/WSL2). Cached for process lifetime. Detection:
/// the `WSL_DISTRO_NAME` / `WSL_INTEROP` env vars, with a `/proc/sys/kernel/osrelease` `microsoft`/`wsl` substring
/// fallback that also catches WSL1 and env-stripped shells.
pub fn is_wsl() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(detect_is_wsl)
}

fn detect_is_wsl() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let env: HashMap<String, String> = std::env::vars().collect();
    let osrelease = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok();
    is_wsl_from_inputs(&env, osrelease.as_deref())
}

/// Pure helper so tests can drive the env and `/proc` contents directly.
fn is_wsl_from_inputs(env: &HashMap<String, String>, osrelease: Option<&str>) -> bool {
    if env.contains_key("WSL_DISTRO_NAME") || env.contains_key("WSL_INTEROP") {
        return true;
    }
    osrelease.is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        lower.contains("microsoft") || lower.contains("wsl")
    })
}

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Serializes process-global `/proc/self/oom_score_adj` mutation across tests.
    #[cfg(target_os = "linux")]
    static TEST_OOM_SCORE_ADJ_LOCK: Mutex<()> = Mutex::new(());

    /// Pins the mechanism every search-tool spawn site relies on: the child is
    /// detached into its own process group and killed when its `Child` drops.
    #[cfg(unix)]
    #[test]
    fn detach_search_command_kills_child_on_drop() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let mut cmd = tokio::process::Command::new("/bin/sleep");
            cmd.arg("30");
            detach_search_command(&mut cmd);
            #[allow(clippy::disallowed_methods)] // test child, killed on drop below
            let child = cmd.spawn().expect("spawn sleep");
            let pid = child.id().expect("child pid");

            // The pre_exec setsid lands between fork and exec; poll until the
            // child leaves our process group (pins the detach property).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid as i32)))
                .expect("getpgid")
                == nix::unistd::getpgrp()
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "sleep (pid {pid}) stayed in our process group — not detached"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }

            drop(child);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !process_not_running(pid) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "sleep (pid {pid}) still running 5s after its Child was dropped — leaked"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        });
    }

    /// `None` when lowering our own score below 0 is not permitted (it needs
    /// `CAP_SYS_RESOURCE`).
    #[cfg(target_os = "linux")]
    fn child_oom_score_under(hook: fn() -> io::Result<()>) -> Option<String> {
        // Hold for the full lower/spawn/restore window so parallel cargo test
        // cannot interleave sibling score mutations (same pattern as workspace-daemon).
        let _score_guard = TEST_OOM_SCORE_ADJ_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let own = std::fs::read_to_string("/proc/self/oom_score_adj").expect("read own score");
        let restore = own.trim().to_owned();
        if std::fs::write("/proc/self/oom_score_adj", b"-500\n").is_err() {
            return None;
        }
        let mut cmd = std::process::Command::new("cat");
        cmd.arg("/proc/self/oom_score_adj")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        // SAFETY: both hooks call only async-signal-safe primitives.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(hook);
        }
        let out = cmd.output().expect("spawn child");
        let _ = std::fs::write("/proc/self/oom_score_adj", format!("{restore}\n"));
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detach_from_tty_reset_oom_resets_the_child() {
        let _env = OOM_SCORE_ADJ_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(score) = child_oom_score_under(detach_from_tty_reset_oom) else {
            return;
        };
        assert_eq!(
            score, "0",
            "the reset variant must zero the child's oom_score_adj"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plain_detach_from_tty_leaves_child_oom_score_inherited() {
        let _env = OOM_SCORE_ADJ_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(score) = child_oom_score_under(detach_from_tty) else {
            return;
        };
        assert_eq!(
            score, "-500",
            "plain detach_from_tty must not touch the child's inherited oom_score_adj (prod path)"
        );
    }

    /// Serializes every test that touches the process-global OOM state: [`RESET_CHILD_OOM_ENV`] and
    /// `/proc/self/oom_score_adj` (mutated by both [`child_oom_score_under`] and `protect_from_oom_kill`). Under parallel
    /// `cargo test` these must not interleave.
    #[cfg(target_os = "linux")]
    static OOM_SCORE_ADJ_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(target_os = "linux")]
    #[test]
    fn detach_pre_exec_hook_defaults_to_no_reset() {
        let _env = OOM_SCORE_ADJ_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(score) = child_oom_score_under(detach_pre_exec_hook()) else {
            return;
        };
        assert_eq!(
            score, "-500",
            "without the opt-in env the hook must not reset children"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detach_pre_exec_hook_selects_reset_when_env_armed() {
        let _env = OOM_SCORE_ADJ_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: test-process env mutation, serialized with the sibling test
        // by the lock above; the var is removed before returning.
        unsafe { std::env::set_var(RESET_CHILD_OOM_ENV, "1") };
        let hook = detach_pre_exec_hook();
        unsafe { std::env::remove_var(RESET_CHILD_OOM_ENV) };
        let Some(score) = child_oom_score_under(hook) else {
            return;
        };
        assert_eq!(
            score, "0",
            "with the env armed the hook must reset the child's oom_score_adj"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn protect_from_oom_kill_lowers_own_score_when_privileged() {
        let _env = OOM_SCORE_ADJ_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let own = std::fs::read_to_string("/proc/self/oom_score_adj").expect("read own score");
        let restore = own.trim().to_owned();
        // Unprivileged (no CAP_SYS_RESOURCE) must surface as an error, never
        // a silent no-op.
        match protect_from_oom_kill() {
            Ok(()) => {
                let score =
                    std::fs::read_to_string("/proc/self/oom_score_adj").expect("read own score");
                assert_eq!("-900", score.trim());
                let _ = std::fs::write("/proc/self/oom_score_adj", format!("{restore}\n"));
            }
            Err(e) => assert_eq!(io::ErrorKind::PermissionDenied, e.kind()),
        }
    }

    #[test]
    fn git_command_locking_matches_reader_except_optional_locks_flag() {
        use std::collections::HashMap;
        use std::ffi::{OsStr, OsString};

        let locking = git_command_locking();
        let reading = git_command();
        assert_eq!(locking.get_program(), reading.get_program());

        let lock_args: Vec<OsString> = locking.get_args().map(OsStr::to_os_string).collect();
        let read_args: Vec<OsString> = reading.get_args().map(OsStr::to_os_string).collect();
        assert_eq!(
            read_args.last().map(OsString::as_os_str),
            Some(OsStr::new("--no-optional-locks"))
        );
        assert_eq!(
            read_args.split_last().map(|(_, rest)| rest),
            Some(lock_args.as_slice())
        );

        let lock_envs: HashMap<_, _> = locking.get_envs().collect();
        let read_envs: HashMap<_, _> = reading.get_envs().collect();
        assert_eq!(lock_envs, read_envs);
    }

    #[cfg(unix)]
    #[test]
    fn has_live_members_tracks_the_group_emptying() {
        let mut group = ProcessGroup::new().expect("group");
        assert_eq!(group.has_live_members(), Some(false));

        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("1000")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        detach_std_command(&mut cmd);
        #[allow(clippy::disallowed_methods)] // test: exercises ProcessGroup directly
        let mut child = cmd.spawn().expect("spawn sleeper");
        group.attach_std(&child).expect("attach");
        assert_eq!(group.has_live_members(), Some(true));

        group.kill().expect("kill group");
        // Required: an unreaped zombie still reports live.
        child.wait().expect("reap sleeper");
        assert_eq!(group.has_live_members(), Some(false));
    }

    /// Debug builds enforce the top-of-doc caveat that arming and spawning happen on the same (long-lived) thread — pdeathsig
    /// binds to the spawning thread's lifetime, so a cross-thread arm+spawn must fail the spawn with `InvalidInput` (`EINVAL`
    /// from the pre_exec guard) instead of silently binding to the wrong thread.
    #[cfg(all(target_os = "linux", debug_assertions))]
    #[test]
    fn cross_thread_arming_fails_spawn_in_debug_builds() {
        let mut cmd = std::thread::spawn(|| {
            let mut cmd = std::process::Command::new("true");
            kill_on_parent_death_std(&mut cmd);
            cmd
        })
        .join()
        .expect("arming thread");
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[allow(clippy::disallowed_methods)] // test fixture; the test kills it
        let error = cmd
            .spawn()
            .expect_err("cross-thread arm+spawn must fail in debug builds");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "expected the EINVAL thread guard, got: {error}"
        );
    }

    // The scenario needs a real intermediate parent process, so the test binary re-execs itself (the
    // `stderr_redirect_roundtrip_subprocess` pattern): the driver spawns `pdeathsig_intermediate_entry`, which spawns a
    // long-sleeping grandchild armed with the helper and exits; the driver then asserts the grandchild dies with it.

    /// Env marker dispatching the re-exec'd test binary into the
    /// intermediate-parent logic.
    #[cfg(target_os = "linux")]
    const PDEATHSIG_INTERMEDIATE_ENV: &str = "__XAI_TTY_UTILS_PDEATHSIG_INTERMEDIATE";

    /// Intermediate parent: spawn the armed grandchild, report its pid on
    /// stdout, linger briefly so the driver can observe it alive, then exit
    /// (which must take the grandchild down via pdeathsig).
    #[cfg(target_os = "linux")]
    #[test]
    fn pdeathsig_intermediate_entry() {
        if std::env::var_os(PDEATHSIG_INTERMEDIATE_ENV).is_none() {
            return; // skip when not invoked as the re-exec'd intermediate
        }

        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("300")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // Composability under test: detach (setsid) plus parent-death
        // binding on the same command, in the documented order.
        detach_std_command(&mut cmd);
        kill_on_parent_death_std(&mut cmd);
        #[allow(clippy::disallowed_methods)] // test fixture; the test kills it
        let child = cmd.spawn().expect("spawn armed grandchild");
        println!("grandchild:{}", child.id());
        // Do not reap: the grandchild must outlive this handle and die only
        // via pdeathsig when this process exits.
        std::mem::forget(child);
        std::thread::sleep(std::time::Duration::from_millis(1000));
    }

    /// A child spawned with [`kill_on_parent_death_std`] must not outlive
    /// its parent: the kernel SIGTERMs it when the parent exits.
    #[cfg(target_os = "linux")]
    #[test]
    fn armed_child_dies_when_parent_exits() {
        let exe = std::env::current_exe().expect("current_exe");
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--exact")
            .arg("tests::pdeathsig_intermediate_entry")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(PDEATHSIG_INTERMEDIATE_ENV, "1")
            // The intermediate is a fresh libtest run of exactly one filtered test. Strip Bazel's per-shard env so a `shard_count`
            // build can't partition that single test into another shard (running zero tests), and drop any inherited filter.
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .env_remove("TEST_SHARD_STATUS_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[allow(clippy::disallowed_methods)] // test fixture; the test kills it
        let mut intermediate = cmd.spawn().expect("spawn intermediate test process");

        // Substring-match, not line-prefix parsing: with `--nocapture` libtest prints the `test tests::…... ` header WITHOUT a
        // trailing newline, so the reported pid shares its line with harness chrome.
        let stdout = intermediate.stdout.take().expect("piped stdout");
        let mut reader = std::io::BufReader::new(stdout);
        let mut seen: Vec<String> = Vec::new();
        let grandchild_pid = loop {
            use std::io::BufRead as _;
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .expect("read intermediate stdout");
            assert_ne!(
                n, 0,
                "intermediate exited without reporting a grandchild; stdout seen: {seen:?}"
            );
            if let Some(idx) = line.find("grandchild:") {
                let Some(after) = line.get(idx + "grandchild:".len()..) else {
                    panic!("grandchild: prefix not on a char boundary in {line:?}");
                };
                let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
                break digits.parse::<i32>().unwrap_or_else(|e| {
                    panic!("parse grandchild pid from {line:?}: {e}");
                });
            }
            seen.push(line);
        };

        // `kill(pid, 0)` succeeds on zombies, and under a non-reaping subreaper (e.g. a test process-wrapper) the orphaned
        // grandchild can linger as a zombie after the SIGTERM. Treat zombie as dead: the signal did its job.
        let alive = |pid: i32| match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => false,
            Ok(stat) => {
                // Field 3 (state) is the first token after the last ')' —
                // comm can itself contain ')'.
                let state = stat
                    .rsplit_once(')')
                    .and_then(|(_, rest)| rest.trim_start().chars().next());
                state != Some('Z')
            }
        };
        assert!(
            alive(grandchild_pid),
            "grandchild should be running while its parent is alive"
        );

        let status = intermediate.wait().expect("wait intermediate");
        assert!(status.success(), "intermediate test run failed: {status:?}");

        // Parent gone — the armed grandchild must be SIGTERMed by the kernel
        // (orphan → reparent → reap → ESRCH). Poll with a deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while alive(grandchild_pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            !alive(grandchild_pid),
            "grandchild pid {grandchild_pid} outlived its parent despite \
             kill_on_parent_death_std (PR_SET_PDEATHSIG not effective)"
        );
    }

    /// The binding must be one-directional: a live parent keeps its armed
    /// child alive (no false-positive from the ppid race check or from
    /// composing with `detach_std_command`).
    #[cfg(target_os = "linux")]
    #[test]
    fn armed_child_survives_while_parent_lives() {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("60")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        detach_std_command(&mut cmd);
        kill_on_parent_death_std(&mut cmd);
        #[allow(clippy::disallowed_methods)] // test fixture; the test kills it
        let mut child = cmd.spawn().expect("spawn armed child");

        // The binding must not kill a child whose parent (this process) is
        // alive and whose ppid matches the captured pid.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "armed child died even though its parent is still alive"
        );
        child.kill().expect("kill child");
        child.wait().expect("reap child");
    }

    fn wsl_env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn is_wsl_detects_wsl_distro_name() {
        assert!(is_wsl_from_inputs(
            &wsl_env(&[("WSL_DISTRO_NAME", "Ubuntu")]),
            None
        ));
    }

    #[test]
    fn is_wsl_detects_wsl_interop() {
        assert!(is_wsl_from_inputs(
            &wsl_env(&[("WSL_INTEROP", "/run/WSL/8_interop")]),
            None,
        ));
    }

    // osrelease fallback also catches env-stripped shells.
    #[test]
    fn is_wsl_detects_wsl2_osrelease() {
        assert!(is_wsl_from_inputs(
            &wsl_env(&[]),
            Some("5.15.167.4-microsoft-standard-WSL2\n"),
        ));
    }

    #[test]
    fn is_wsl_detects_wsl1_osrelease() {
        assert!(is_wsl_from_inputs(
            &wsl_env(&[]),
            Some("4.4.0-19041-Microsoft\n")
        ));
    }

    #[test]
    fn is_wsl_osrelease_match_is_case_insensitive() {
        assert!(is_wsl_from_inputs(
            &wsl_env(&[]),
            Some("WSLg-experimental\n")
        ));
        assert!(is_wsl_from_inputs(
            &wsl_env(&[]),
            Some("Foo-MICROSOFT-bar\n")
        ));
    }

    #[test]
    fn is_wsl_rejects_native_linux() {
        assert!(!is_wsl_from_inputs(
            &wsl_env(&[]),
            Some("6.5.0-21-generic\n")
        ));
    }

    #[test]
    fn is_wsl_rejects_when_osrelease_missing() {
        assert!(!is_wsl_from_inputs(&wsl_env(&[]), None));
    }

    #[test]
    fn is_wsl_env_var_match_is_exact_key_not_substring() {
        // A var whose name merely contains "WSL" must not trigger detection.
        assert!(!is_wsl_from_inputs(
            &wsl_env(&[("MY_WSLISH_VAR", "1"), ("OTHER", "wsl_in_value")]),
            Some("6.5.0-21-generic\n"),
        ));
    }

    #[test]
    fn pager_env_has_expected_keys() {
        let env = pager_env();
        assert!(env.contains_key("PAGER"));
        assert!(env.contains_key("GIT_PAGER"));
        assert!(env.contains_key("GH_PAGER"));
        assert!(env.contains_key("GIT_TERMINAL_PROMPT"));
        // Present and empty so gpg/pinentry cannot target the TUI tty.
        assert_eq!(env.get("GPG_TTY"), Some(&String::new()));
    }

    // ── stderr redirect integration tests ────────────────────────. The redirect/dup/restore cycle mutates process-global
    // state (fd 2 and a `OnceLock`), so the full flow runs in a subprocess to avoid polluting other tests.

    /// `dup_tui_stderr` returns a writable File even without prior redirect.
    #[test]
    fn dup_tui_stderr_without_redirect_returns_writable_file() {
        use std::io::Write;
        let mut f = dup_tui_stderr().expect("dup_tui_stderr should succeed");
        f.write_all(b"").expect("zero-length write should succeed");
    }

    /// Spawn a subprocess that exercises redirect → dup → restore.
    #[cfg(unix)]
    #[test]
    fn stderr_redirect_roundtrip_subprocess() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("tests::stderr_redirect_roundtrip_body")
            .env("__XAI_STDERR_REDIRECT_SUBPROCESS", "1")
            .status()
            .expect("failed to spawn test subprocess");
        assert!(status.success(), "subprocess integration test failed");
    }

    /// The actual redirect/dup/restore test body (only runs as subprocess).
    #[cfg(unix)]
    #[test]
    fn stderr_redirect_roundtrip_body() {
        if std::env::var("__XAI_STDERR_REDIRECT_SUBPROCESS").is_err() {
            return; // skip when not invoked as subprocess
        }

        use std::io::Write;
        use std::os::unix::io::AsRawFd;

        // 1. After redirect, fd 2 points at /dev/null.
        redirect_native_stderr();
        let fd2_flags = unsafe { libc::fcntl(2, libc::F_GETFD) };
        assert!(fd2_flags >= 0, "fd 2 should be valid after redirect");

        // Verify fd 2 is /dev/null by checking that writes succeed
        // but reading the inode shows it's a different file.
        let mut stat_fd2: libc::stat = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::fstat(2, &mut stat_fd2) };
        assert_eq!(r, 0, "fstat(2) should succeed");

        // 2. dup_tui_stderr returns a working fd to the real terminal.
        let mut tui = dup_tui_stderr().expect("dup_tui_stderr after redirect");
        assert!(tui.as_raw_fd() > 2, "dup'd fd should be > 2");
        tui.write_all(b"").expect("writing to dup'd fd should work");

        // 3. A second call returns an independent fd.
        let tui2 = dup_tui_stderr().expect("second dup_tui_stderr");
        assert_ne!(
            tui.as_raw_fd(),
            tui2.as_raw_fd(),
            "each call should return a distinct fd"
        );
        drop(tui2);
        // First fd still works after second is dropped.
        tui.write_all(b"").expect("first fd survives second drop");

        // 4. restore_native_stderr brings fd 2 back.
        restore_native_stderr();
        let fd2_after = unsafe { libc::fcntl(2, libc::F_GETFD) };
        assert!(fd2_after >= 0, "fd 2 should be valid after restore");

        // Verify fd 2 is no longer /dev/null (inode changed).
        let mut stat_after: libc::stat = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::fstat(2, &mut stat_after) };
        assert_eq!(r, 0, "fstat(2) after restore should succeed");
        assert_ne!(
            stat_fd2.st_ino, stat_after.st_ino,
            "fd 2 inode should differ after restore (no longer /dev/null)"
        );
    }

    #[tokio::test]
    async fn process_group_kill_terminates_attached_child() {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.args(["/C", "ping", "-n", "60", "127.0.0.1"]);
            c
        } else {
            let mut c = tokio::process::Command::new("sleep");
            c.arg("60");
            c
        };
        new_process_group(&mut cmd);

        let mut group = ProcessGroup::new().expect("create ProcessGroup");
        #[allow(clippy::disallowed_methods)] // test: exercises ProcessGroup directly
        let mut child = cmd.spawn().expect("spawn child");
        group.attach(&child).expect("attach child to group");

        group.kill().expect("kill ProcessGroup");

        let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .expect("child should exit within 5s of group kill")
            .expect("wait returns ok");
        assert!(
            !status.success(),
            "killed child should not exit successfully"
        );
    }

    /// `kill()` must reap the WHOLE process group — including a GRANDCHILD the leader forks into the same group — not just
    /// the immediate leader. This is the `killpg` tree-kill property the LSP / MCP / terminal teardown relies on; the pre-fix
    /// code signalled only the direct child, orphaning grandchildren (e.g. a language server's own subprocesses).
    #[cfg(unix)]
    #[tokio::test]
    async fn process_group_kill_reaps_grandchild_tree() {
        use tokio::io::{AsyncBufReadExt, BufReader};

        // Leader = sh; it backgrounds a grandchild in the SAME group (sh does
        // not `setsid` its children), prints the grandchild PID, then waits.
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "sleep 60 & echo $!; wait"]);
        cmd.stdout(std::process::Stdio::piped());
        new_process_group(&mut cmd);

        let mut group = ProcessGroup::new().expect("create ProcessGroup");
        #[allow(clippy::disallowed_methods)] // test: exercises ProcessGroup + grandchild kill
        let mut child = cmd.spawn().expect("spawn leader");
        group.attach(&child).expect("attach leader to group");

        // Grandchild PID from the leader's stdout.
        let stdout = child.stdout.take().expect("piped stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .await
            .expect("read grandchild pid");
        let gc_pid: i32 = line.trim().parse().expect("parse grandchild pid");

        let alive =
            |pid: i32| nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
        assert!(
            alive(gc_pid),
            "grandchild should be running before the kill"
        );

        group.kill().expect("kill ProcessGroup");

        tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .expect("leader should exit within 5s of group kill")
            .expect("wait ok");

        // The grandchild (same group) must ALSO be reaped by the killpg — poll
        // until gone (orphan → reparented to init → reaped → ESRCH).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while alive(gc_pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            !alive(gc_pid),
            "killpg must reap the WHOLE group incl. the grandchild (tree-kill), not just the \
             leader; grandchild pid {gc_pid} still alive after group kill"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn schedule_reap_reaps_grandchild_when_we_are_subreaper() {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 0);
                }
            }
        }
        unsafe {
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
        }
        let _guard = Guard;

        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "sleep 60 & echo $!; wait"]);
        cmd.stdout(std::process::Stdio::piped());
        new_process_group(&mut cmd);

        let mut group = ProcessGroup::new().expect("create ProcessGroup");
        #[allow(clippy::disallowed_methods)]
        let mut child = cmd.spawn().expect("spawn leader");
        group.attach(&child).expect("attach leader to group");
        let group = std::sync::Arc::new(group);

        let stdout = child.stdout.take().expect("piped stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .await
            .expect("read grandchild pid");
        let gc_pid: i32 = line.trim().parse().expect("parse grandchild pid");
        assert!(
            std::path::Path::new(&format!("/proc/{gc_pid}")).exists(),
            "grandchild should be running before reap"
        );

        let _ = group.kill();
        let join = group.schedule_reap(std::time::Duration::from_millis(500));
        let leader_wait = child.wait();
        if let Some(join) = join {
            let _ = tokio::join!(join, leader_wait);
        } else {
            let _ = leader_wait.await;
        }

        let proc_path = std::path::PathBuf::from(format!("/proc/{gc_pid}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while proc_path.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            !proc_path.exists(),
            "subreaper must waitpid the reparented grandchild, not leave pid {gc_pid} as a zombie"
        );
    }

    /// The whole point of the cached descriptor: it keeps working after the
    /// path it came from is unlinked, which is what `Stdio::null()` cannot do.
    /// An ordinary file stands in for `/dev/null` so this needs no privileges.
    #[cfg(unix)]
    #[test]
    fn null_fd_outlives_its_path() {
        let path = std::env::temp_dir().join(format!("distill-tty-utils-null-{}", std::process::id()));
        std::fs::write(&path, b"").expect("create stand-in null");
        let fd = open_null_fd(&path).expect("open stand-in null");
        std::fs::remove_file(&path).expect("unlink stand-in null");

        assert!(
            std::fs::File::open(&path).is_err(),
            "the path must be gone, or the test proves nothing"
        );
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(std::process::Stdio::from(fd.try_clone().expect("dup")))
            .status()
            .expect("spawn with a descriptor whose path was unlinked must still work");
        assert!(status.success());
    }

    /// The fallback descriptor must be close-on-exec, or a concurrently spawned child inherits the pipe and the cached read
    /// end never reaches EOF — a hang, and a sticky one, since the fd is cached for the process's lifetime. Also checks it
    /// reads EOF, which is the point of the fallback.
    #[cfg(unix)]
    #[test]
    fn eof_pipe_fd_is_cloexec_and_reads_eof() {
        use std::io::Read;
        use std::os::fd::AsRawFd;

        let fd = eof_pipe_fd().expect("pipe fallback");
        // SAFETY: `fd` is a live descriptor owned by this test.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD failed");
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "the cached fallback fd must be close-on-exec"
        );

        let mut buf = [0u8; 1];
        let read = std::fs::File::from(fd).read(&mut buf).expect("read");
        assert_eq!(read, 0, "the write end is closed, so reads must see EOF");
    }

    /// One cached descriptor serves both directions, so a child must be able to WRITE to it as well as read EOF from it. A
    /// read-only fd passes every stdin test and then fails here: `write` on `O_RDONLY` returns `EBADF`, so a discarded
    /// diagnostic becomes a failed command — and a shell spills the text onto stdout, corrupting output that callers parse.
    #[cfg(unix)]
    #[test]
    fn null_stdio_accepts_child_writes() {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", "echo diagnostic >&2; echo rc=$?"])
            .stdin(null_stdio())
            .stderr(null_stdio())
            .output()
            .expect("spawn");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("rc=0"),
            "writing to a nulled stderr must succeed, got {stdout:?}"
        );
        assert!(
            !stdout.contains("diagnostic"),
            "stderr text must be discarded, not spilled onto stdout: {stdout:?}"
        );
    }

    /// Every spawn takes its own dup, so the helper must survive repeated use
    /// and give the child an immediate EOF (as `/dev/null` does).
    #[cfg(unix)]
    #[test]
    fn null_stdio_reads_eof_every_time() {
        for i in 0..3 {
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", "cat"])
                .stdin(null_stdio())
                .stdout(std::process::Stdio::null())
                .status()
                .expect("spawn");
            assert!(status.success(), "spawn {i} must succeed and see EOF");
        }
    }

    /// [`ProcessGroupId`] rejects degenerate pids (0, 1, own group) at
    /// construction so `killpg` can never broadcast outside a child's group.
    #[cfg(unix)]
    #[test]
    fn process_group_id_rejects_degenerate_and_own_group() {
        assert!(
            ProcessGroupId::new(0).is_err(),
            "pid 0 = caller's own group — must be refused"
        );
        assert!(
            ProcessGroupId::new(1).is_err(),
            "pid 1 = init — must be refused"
        );
        let own = nix::unistd::getpgrp().as_raw() as u32;
        assert!(
            ProcessGroupId::new(own).is_err(),
            "the caller's own process group ({own}) must be refused"
        );
        // Pid above i32::MAX wraps on cast — must be refused.
        assert!(
            ProcessGroupId::new(u32::MAX).is_err(),
            "pid > i32::MAX must be refused (wrapping cast in killpg)"
        );
        // A pid that is clearly foreign succeeds.
        let foreign = if own == 2 { 3 } else { 2 };
        let id = ProcessGroupId::new(foreign).expect("foreign pgid should be accepted");
        assert_eq!(id.get(), foreign);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_session_env_from_child() {
        #[allow(clippy::disallowed_methods)]
        let mut child = std::process::Command::new("python3")
            .args(["-c", "import time; time.sleep(30)"])
            .env("GROK_SESSION_ID", "env-read-test")
            .spawn()
            .expect("spawn child");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let value = process_env_session_id(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(value.as_deref(), Some("env-read-test"));
    }

    #[cfg(unix)]
    #[test]
    fn kept_parent_closure_protects_marked_child() {
        use std::collections::HashSet;
        use std::io::BufRead;
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "kept-closure-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept-resources.json");
        #[allow(clippy::disallowed_methods)]
        let mut parent = std::process::Command::new("python3")
            .args([
                "-c",
                "import os,signal,subprocess,sys,time; os.setsid(); signal.signal(signal.SIGCHLD, signal.SIG_IGN); p=subprocess.Popen(['python3','-c','import time; time.sleep(600)']); print(p.pid, flush=True); time.sleep(600)",
            ])
            .env("GROK_SESSION_ID", "kept-parent")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn marked parent");
        let child_pid: u32 = std::io::BufReader::new(parent.stdout.take().unwrap())
            .lines()
            .next()
            .and_then(|line| line.ok()?.trim().parse().ok())
            .expect("child pid");
        let parent_pid = parent.id();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let start = process_start_time_secs(parent_pid).expect("parent start");
        std::fs::write(
            &path,
            format!(
                r#"{{"version":1,"items":[{{"kind":"process","pid":{parent_pid},"startTimeSec":{start}}}]}}"#
            ),
        )
        .unwrap();
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };
        #[allow(clippy::disallowed_methods)]
        let mut sentinel = std::process::Command::new("python3")
            .args(["-c", "import time; time.sleep(600)"])
            .spawn()
            .expect("spawn sentinel");
        #[allow(clippy::disallowed_methods)]
        let mut marked_peer = std::process::Command::new("python3")
            .args(["-c", "import time; time.sleep(600)"])
            .env("GROK_SESSION_ID", "kept-parent")
            .spawn()
            .expect("spawn marked peer");
        let mut ids = HashSet::new();
        ids.insert("kept-parent".to_owned());
        terminate_env_session_processes(&ids, &HashSet::new());
        std::thread::sleep(std::time::Duration::from_millis(100));
        let parent_alive = parent.try_wait().ok().flatten().is_none();
        let child_alive = process_identity(child_pid).is_some();
        let sentinel_alive = sentinel.try_wait().ok().flatten().is_none();
        let peer_alive = marked_peer.try_wait().ok().flatten().is_none();
        let _ = marked_peer.kill();
        let _ = marked_peer.wait();
        let _ = parent.kill();
        let _ = parent.wait();
        #[allow(clippy::disallowed_methods)]
        let _ = std::process::Command::new("kill")
            .args(["-9", &child_pid.to_string()])
            .status();
        let _ = sentinel.kill();
        let _ = sentinel.wait();
        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(parent_alive, "kept parent must survive the env sweep");
        assert!(child_alive, "marked child of a kept parent must survive");
        assert!(sentinel_alive, "unmarked sentinel must survive");
        assert!(!peer_alive, "marked non-kept process must be swept");
    }

    #[test]
    fn recorded_identity_never_signals_reused_or_unknown_members() {
        let recorded = vec![ProcessIdentity {
            pid: 10,
            start_time_secs: Some(100),
        }];
        let reused = vec![ProcessNode {
            identity: ProcessIdentity {
                pid: 10,
                start_time_secs: Some(200),
            },
            ppid: 1,
        }];
        assert!(pids_matching_recorded(&recorded, &reused).is_empty());

        let unknown = vec![ProcessNode {
            identity: ProcessIdentity {
                pid: 11,
                start_time_secs: Some(100),
            },
            ppid: 1,
        }];
        assert!(pids_matching_recorded(&recorded, &unknown).is_empty());

        let owned = vec![
            ProcessNode {
                identity: ProcessIdentity {
                    pid: 10,
                    start_time_secs: Some(100),
                },
                ppid: 1,
            },
            ProcessNode {
                identity: ProcessIdentity {
                    pid: 12,
                    start_time_secs: Some(300),
                },
                ppid: 10,
            },
            ProcessNode {
                identity: ProcessIdentity {
                    pid: 13,
                    start_time_secs: Some(400),
                },
                ppid: 1,
            },
        ];
        assert_eq!(pids_matching_recorded(&recorded, &owned), vec![10, 12]);
    }
}
