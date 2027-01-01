// Modified for Distill by Samuel Fajreldines, 2026.
//! Starting, finding, signalling and opening a process (upstream `lib/proc.mjs`).
//!
//! Everything that differs between macOS, Linux and Windows lives here, so the commands
//! read the same on all three.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::Fail;

/// Windows needs a shell to start a `.cmd` or `.bat` file, and npm and npx are `.cmd` there.
pub fn is_windows() -> bool {
    cfg!(windows)
}

fn cmd_quote(arg: &str) -> String {
    format!("\"{}\"", arg.replace('"', "\"\""))
}

fn needs_cmd(command: &str) -> bool {
    is_windows()
        && (command.to_ascii_lowercase().ends_with(".cmd")
            || command.to_ascii_lowercase().ends_with(".bat")
            || matches!(command.to_ascii_lowercase().as_str(), "npm" | "npx"))
}

/// The one line cmd.exe runs, quoted as upstream's `spawnSync` with
/// `windowsVerbatimArguments` hands it over.
fn cmd_line(command: &str, args: &[&str]) -> String {
    let head = if command
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        command.to_owned()
    } else {
        cmd_quote(command)
    };
    format!(
        "\"{}\"",
        std::iter::once(head)
            .chain(args.iter().map(|arg| cmd_quote(arg)))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn invocation(command: &str, args: &[&str]) -> (String, Vec<String>) {
    if !needs_cmd(command) {
        return (
            command.to_owned(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        );
    }
    let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned());
    (
        comspec,
        vec![
            "/d".to_owned(),
            "/s".to_owned(),
            "/c".to_owned(),
            cmd_line(command, args),
        ],
    )
}

/// Adds the arguments as Node's `windowsVerbatimArguments` does: cmd.exe gets the
/// command line it was given, with its own quotes, not a re-quoted one.
fn apply_argv(command: &mut Command, file: &str, argv: &[String]) {
    #[cfg(windows)]
    if is_cmd(file) {
        if let Some((line, rest)) = argv.split_last() {
            command.args(rest);
            use std::os::windows::process::CommandExt;
            command.raw_arg(line);
            return;
        }
    }
    #[cfg(not(windows))]
    let _ = file;
    command.args(argv);
}

#[cfg(windows)]
fn is_cmd(file: &str) -> bool {
    file.eq_ignore_ascii_case(&std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned()))
}

/// Runs a program and waits for it, the way `spawnSync` does.
#[allow(
    clippy::disallowed_methods,
    reason = "the command is run to completion and its output is read"
)]
pub fn run_program(command: &str, args: &[&str], cwd: Option<&Path>) -> std::io::Result<Output> {
    let (file, argv) = invocation(command, args);
    let mut process = Command::new(&file);
    apply_argv(&mut process, &file, &argv);
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    process.output()
}

/// A POSIX shell. The commands the owner sets for a judge or a prototype are written
/// for sh, with `$VARIABLES`, and on Windows the one Git for Windows ships runs them
/// the same way. `X100_SH` names another one.
pub fn find_sh() -> Option<String> {
    static FOUND: OnceLock<Option<String>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            if let Some(named) = std::env::var_os("X100_SH").filter(|value| !value.is_empty()) {
                let path = PathBuf::from(named);
                if path.exists() {
                    return Some(path.to_string_lossy().into_owned());
                }
            }
            if !is_windows() {
                return Some("sh".to_owned());
            }
            let dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default();
            let mut roots: Vec<PathBuf> = dirs
                .iter()
                .filter(|dir| dir.join("git.exe").exists())
                .filter_map(|dir| dir.parent().map(Path::to_path_buf))
                .collect();
            for base in [
                std::env::var_os("ProgramFiles").map(PathBuf::from),
                std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
                std::env::var_os("ProgramW6432").map(PathBuf::from),
                std::env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .map(|dir| dir.join("Programs")),
            ]
            .into_iter()
            .flatten()
            {
                roots.push(base.join("Git"));
            }
            let mut candidates: Vec<PathBuf> = dirs.iter().map(|dir| dir.join("sh.exe")).collect();
            for root in &roots {
                candidates.push(root.join("usr/bin/sh.exe"));
                candidates.push(root.join("bin/sh.exe"));
            }
            candidates
                .into_iter()
                .find(|candidate| candidate.exists())
                .map(|candidate| candidate.to_string_lossy().into_owned())
        })
        .clone()
}

pub const NO_SH: &str = "This command is written for a POSIX shell, and none was found. Install Git for Windows (it includes sh), or set X100_SH to the path of an sh.exe.";

/// The program and arguments that run one command line the way `sh -c` does.
pub fn shell_invocation(script: &str, require_sh: bool) -> Result<(String, Vec<String>), Fail> {
    if let Some(sh) = find_sh() {
        return Ok((sh, vec!["-c".to_owned(), script.to_owned()]));
    }
    if require_sh {
        return Err(Fail::new(NO_SH));
    }
    let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned());
    Ok((
        comspec,
        vec![
            "/d".to_owned(),
            "/s".to_owned(),
            "/c".to_owned(),
            script.to_owned(),
        ],
    ))
}

/// How to start a shell command, before it is started.
#[derive(Debug, Default)]
pub struct ShellOptions {
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub detached: bool,
    pub stdin: Option<Stdio>,
    pub stdout: Option<Stdio>,
    pub stderr: Option<Stdio>,
    pub require_sh: bool,
}

/// sh.exe started from outside Git Bash does not put Git's own tools (sleep,
/// cat, mkdir) on the PATH of the commands it runs. Its folder goes first.
fn with_tools_on_path(env: &mut Vec<(String, String)>, dir: &Path) {
    let dir = dir.to_string_lossy();
    let key = env
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .unwrap_or_else(|| {
            env.push(("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()));
            env.len() - 1
        });
    let current = env[key].1.clone();
    if current
        .split(';')
        .any(|entry| entry.eq_ignore_ascii_case(&dir))
    {
        return;
    }
    env[key].1 = if current.is_empty() {
        dir.into_owned()
    } else {
        format!("{dir};{current}")
    };
}

#[allow(
    clippy::disallowed_methods,
    reason = "a long-lived prototype server is started and later signalled by pid"
)]
pub fn spawn_shell(script: &str, options: ShellOptions) -> Result<Child, Fail> {
    let (file, args) = shell_invocation(script, options.require_sh)?;
    let mut env = options.env;
    if is_windows() {
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned());
        if file != comspec
            && let Some(dir) = Path::new(&file).parent()
        {
            with_tools_on_path(&mut env, dir);
        }
    }
    let mut command = Command::new(&file);
    apply_argv(&mut command, &file, &args);
    if let Some(cwd) = &options.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &env {
        command.env(key, value);
    }
    if let Some(stdin) = options.stdin {
        command.stdin(stdin);
    }
    if let Some(stdout) = options.stdout {
        command.stdout(stdout);
    }
    if let Some(stderr) = options.stderr {
        command.stderr(stderr);
    }
    if options.detached {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
    }
    command.spawn().map_err(Fail::from)
}

/// A log file a child writes to for as long as it runs. On Windows an append handle
/// lets only native programs write, so the file is opened for writing and moved to its
/// end; a log past a megabyte is started over instead of read through.
pub fn open_log(file: &Path) -> std::io::Result<File> {
    if !is_windows() {
        return OpenOptions::new().create(true).append(true).open(file);
    }
    let size = fs::metadata(file).map(|meta| meta.len()).unwrap_or(0);
    if size == 0 {
        return OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(file);
    }
    if size > 1 << 20 {
        return OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(file);
    }
    let mut handle = OpenOptions::new().read(true).write(true).open(file)?;
    let mut chunk = vec![0u8; 65536];
    while handle.read(&mut chunk)? > 0 {}
    handle.seek(SeekFrom::End(0))?;
    Ok(handle)
}

/// Sends `signal` to every process in the group `pid` leads. A system call and not the `kill` program: the one in
/// Debian 12 (procps 4.0.2) reads `kill -KILL -4312` as process group 4, so the group kept running, and as "every
/// process of this user" when the id starts with 1.
#[cfg(unix)]
pub(crate) fn signal_group(pid: u32, signal: libc::c_int) -> bool {
    // Group 0 is the caller's own, and -1 would reach every process the user owns.
    match libc::pid_t::try_from(pid) {
        Ok(group) if group > 1 => unsafe { libc::kill(-group, signal) == 0 },
        _ => false,
    }
}

/// Windows has no process groups to signal. taskkill /T ends a process and everything
/// it started.
#[allow(
    clippy::disallowed_methods,
    reason = "the child and the process group it started are ended together"
)]
pub fn kill_tree(pid: u32) -> bool {
    if is_windows() {
        return Command::new("taskkill")
            .args(["/pid", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
    }
    #[cfg(unix)]
    if signal_group(pid, libc::SIGTERM) {
        return true;
    }
    {
        Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// Whether a process with this pid exists, as upstream's `process.kill(pid, 0)`
/// answers: `kill(pid, 0)` on Unix, the process table on Windows. A `kill` that
/// fails with EPERM still found the process, so it is alive.
#[allow(
    clippy::disallowed_methods,
    reason = "the process table is queried; no child outlives the query"
)]
pub fn process_alive(pid: u32) -> bool {
    if is_windows() {
        let Ok(output) = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        return output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""));
    }
    #[cfg(unix)]
    {
        // A pid that does not fit `pid_t` is not a process; -1 would mean every process.
        if pid > libc::pid_t::MAX as u32 {
            return false;
        }
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        let errno = (result != 0).then(|| std::io::Error::last_os_error().raw_os_error());
        alive_from(result, errno.flatten())
    }
    #[cfg(not(unix))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

#[cfg(unix)]
fn alive_from(result: i32, errno: Option<i32>) -> bool {
    result == 0 || errno == Some(libc::EPERM)
}

#[allow(
    clippy::disallowed_methods,
    reason = "the child is waited on, or killed at the 20 second timeout, before the function returns"
)]
fn powershell(script: &str) -> Option<String> {
    let mut child = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().ok()?;
                return status
                    .success()
                    .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned());
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// When a process started, as a string that stays the same for the life of that process.
pub fn process_start(pid: u32) -> Option<String> {
    if is_windows() {
        return powershell(&format!(
            "(Get-Process -Id {pid} -ErrorAction Stop).StartTime.ToUniversalTime().ToString('o')"
        ))
        .filter(|text| !text.is_empty());
    }
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The command line of a running process, or `None`.
pub fn process_command(pid: u32) -> Option<String> {
    if is_windows() {
        return powershell(&format!(
            "(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}' -ErrorAction Stop).CommandLine"
        ));
    }
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Starts the system opener without waiting for it, and reaps it from another
/// thread when it exits.
#[allow(
    clippy::disallowed_methods,
    reason = "the opener is detached; a thread waits for it so it is not left a zombie"
)]
fn detach(mut command: Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Open a file or an address in the program the system picks for it.
pub fn open_target(target: &str) {
    let command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg(target);
        command
    } else if is_windows() {
        let mut command = Command::new("rundll32.exe");
        command.args(["url.dll,FileProtocolHandler", target]);
        command
    } else {
        let mut command = Command::new("xdg-open");
        command.arg(target);
        command
    };
    detach(command);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn shell_invocation_uses_sh_on_this_system() {
        let (file, args) = shell_invocation("echo hi", false).expect("shell");
        assert!(file == "sh" || file.ends_with("sh.exe") || file.ends_with("sh"));
        assert_eq!(args, ["-c", "echo hi"]);
    }

    #[test]
    fn the_cmd_line_carries_its_own_quotes_to_cmd_exe() {
        assert_eq!(cmd_line("npm", &["run", "dev"]), "\"npm \"run\" \"dev\"\"");
        assert_eq!(
            cmd_line("C:\\a b\\tool.cmd", &["x"]),
            "\"\"C:\\a b\\tool.cmd\" \"x\"\""
        );
    }

    #[test]
    fn a_shell_command_runs_and_reports_its_output() {
        let output = spawn_shell(
            "printf out; printf err 1>&2",
            ShellOptions {
                stdout: Some(Stdio::piped()),
                stderr: Some(Stdio::piped()),
                ..ShellOptions::default()
            },
        )
        .expect("spawn")
        .wait_with_output()
        .expect("wait");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "out");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "err");
    }

    #[test]
    fn a_log_is_appended_without_losing_what_is_there() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("server.log");
        fs::write(&file, "first\n").expect("first");
        let mut log = open_log(&file).expect("open");
        log.write_all(b"second\n").expect("write");
        assert_eq!(fs::read_to_string(&file).expect("read"), "first\nsecond\n");
    }

    #[test]
    fn process_command_names_this_process() {
        let command = process_command(std::process::id()).expect("command");
        assert!(!command.trim().is_empty());
    }

    #[test]
    fn process_alive_sees_a_running_process_and_not_a_reaped_one() {
        assert!(process_alive(std::process::id()));
        let mut child = spawn_shell("exit 0", ShellOptions::default()).expect("spawn");
        let pid = child.id();
        let _ = child.wait();
        assert!(!process_alive(pid));
    }

    /// A timed-out check must end with everything it started, or it spins on a core until the machine restarts; and
    /// nothing of the user's may go with it.
    #[cfg(unix)]
    #[test]
    fn signal_group_ends_the_whole_group_and_nothing_else() {
        use std::io::BufRead;
        let group = |command: &str| {
            let options = ShellOptions {
                detached: true,
                stdout: Some(Stdio::piped()),
                ..ShellOptions::default()
            };
            spawn_shell(command, options).expect("spawn")
        };
        let mut target = group("sleep 30 & echo $!; wait");
        let mut bystander = group("sleep 30");
        let mut line = String::new();
        std::io::BufReader::new(target.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("the grandchild's pid");
        let grandchild: u32 = line.trim().parse().expect("a pid");

        assert!(signal_group(target.id(), libc::SIGKILL));
        let _ = target.wait();
        let gone = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            !process_alive(grandchild)
        });
        assert!(gone, "the grandchild outlived its group");
        assert!(process_alive(bystander.id()), "another group was hit");
        signal_group(bystander.id(), libc::SIGKILL);
        let _ = bystander.wait();

        assert!(!signal_group(0, 0), "0 is the caller's own group");
        assert!(!signal_group(1, 0), "-1 is every process of the user");
    }

    #[cfg(unix)]
    #[test]
    fn a_permission_error_from_kill_still_means_the_process_exists() {
        assert!(alive_from(-1, Some(libc::EPERM)));
        assert!(!alive_from(-1, Some(libc::ESRCH)));
        assert!(alive_from(0, None));
    }

    #[test]
    fn a_shells_folder_goes_first_on_path_once() {
        let mut env = vec![("PATH".to_owned(), "C:\\other".to_owned())];
        with_tools_on_path(&mut env, Path::new("C:\\Git\\usr\\bin"));
        assert_eq!(
            env,
            [("PATH".to_owned(), "C:\\Git\\usr\\bin;C:\\other".to_owned())]
        );
        let mut env = vec![("Path".to_owned(), "c:\\git\\usr\\bin;C:\\other".to_owned())];
        with_tools_on_path(&mut env, Path::new("C:\\Git\\usr\\bin"));
        assert_eq!(env[0].1, "c:\\git\\usr\\bin;C:\\other");
    }

    #[cfg(unix)]
    #[test]
    fn detach_returns_before_the_opener_exits_and_reaps_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let marker = temp.path().join("opened");
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 1; : > \"$1\"", "_"])
            .arg(&marker);
        let start = Instant::now();
        detach(command);
        assert!(start.elapsed() < Duration::from_millis(500));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(marker.exists());
    }
}
