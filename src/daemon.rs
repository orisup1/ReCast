// Linux and macOS record the running listener's PID for `--stop`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs;
#[cfg(target_os = "linux")]
use std::fs::OpenOptions;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use nix::{
    sys::signal::{self, Signal},
    unistd::Pid,
};

// Forking is the Linux daemon's alone: macOS stays in the foreground because
// the event tap has to own the main run loop.
#[cfg(target_os = "linux")]
use nix::{
    sys::wait::{waitpid, WaitStatus},
    unistd::{chdir, fork, setsid, ForkResult},
};

/// Daemonize the current process on Linux (fork, setsid, chdir).
#[cfg(target_os = "linux")]
pub fn daemonize() {
    // First fork: parent exits, child continues.
    match unsafe { fork() } {
        Ok(ForkResult::Parent { child }) => {
            // Reap the intermediate child and propagate daemonization errors.
            loop {
                match waitpid(child, None) {
                    Err(nix::errno::Errno::EINTR) => continue,
                    Ok(WaitStatus::Exited(_, code)) => process::exit(code),
                    _ => process::exit(1),
                }
            }
        }
        Ok(ForkResult::Child) => {
            // Child: continue.
        }
        Err(e) => {
            eprintln!("Fork failed: {e}");
            process::exit(1);
        }
    }

    // Create a new session and process group.
    if let Err(e) = setsid() {
        eprintln!("setsid failed: {e}");
        process::exit(1);
    }

    // Release the launching directory while we can still report failure.
    if let Err(e) = chdir("/") {
        eprintln!("chdir failed: {e}");
        process::exit(1);
    }

    // Second fork: ensure we are not a session leader.
    match unsafe { fork() } {
        Ok(ForkResult::Parent { .. }) => {
            // Parent: exit immediately.
            process::exit(0);
        }
        Ok(ForkResult::Child) => {
            // Child: we are the daemon.
        }
        Err(e) => {
            eprintln!("Second fork failed: {e}");
            process::exit(1);
        }
    }

    // Detach stdio from the launching terminal: redirect stdin/stdout/stderr
    // to /dev/null so the daemon doesn't write to (or block on) a closed tty.
    if let Ok(devnull) = OpenOptions::new().read(true).write(true).open("/dev/null") {
        use std::os::fd::AsRawFd;
        let fd = devnull.as_raw_fd();
        for target in 0..=2 {
            let _ = nix::unistd::dup2(fd, target);
        }
    }
}

/// Write the current process ID so `--stop` can find the listener.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn write_pidfile() -> std::io::Result<()> {
    let path = pidfile_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Unable to locate cache directory",
        )
    })?;
    let _lock = lock_pidfile(&path)?;
    crate::settings::write_atomic(&path, &format!("{}\n", process::id()))
}

/// Lock a stable sidecar, since writing the pidfile replaces its inode.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn lock_pidfile(path: &std::path::Path) -> std::io::Result<fs::File> {
    use nix::fcntl::{flock, FlockArg};
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};

    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| std::io::Error::other("Missing cache directory"))?,
    )?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path.with_extension("lock"))?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("Invalid pidfile lock"));
    }
    loop {
        match flock(file.as_raw_fd(), FlockArg::LockExclusive) {
            Ok(()) => return Ok(file),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

/// Where the running instance records its PID.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn pidfile_path() -> Option<std::path::PathBuf> {
    Some(dirs::cache_dir()?.join("recast").join("pid"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_pidfile(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    const MAX_PIDFILE_BYTES: u64 = 64;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid pidfile",
        ));
    }
    let mut contents = String::new();
    file.take(MAX_PIDFILE_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_PIDFILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid pidfile: too large",
        ));
    }
    Ok(contents)
}

/// Whether `pid` is a live process that is *this* program.
///
/// The liveness half is obvious; the identity half is the one that matters.
/// PIDs are reused, so a pidfile left behind by a daemon that was killed (or
/// that crashed before it could clean up) eventually names somebody else's
/// process — and acting on that number is how a stop command turns into
/// killing an unrelated program. Read the kernel's executable link rather
/// than `comm`, which is mutable and truncated to 15 bytes.
///
/// Match our executable name or the platform's official download name, so an
/// installed app and a portable copy recognise each other.
#[cfg(target_os = "linux")]
pub fn is_our_process(pid: u32) -> bool {
    let Ok(executable) = fs::read_link(format!("/proc/{pid}/exe")) else {
        return false;
    };
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    use std::os::unix::fs::MetadataExt;
    executable_matches(&executable, &current)
        && fs::metadata(format!("/proc/{pid}"))
            .is_ok_and(|metadata| metadata.uid() == unsafe { nix::libc::getuid() })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn executable_matches(executable: &std::path::Path, current: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    fn name(path: &std::path::Path) -> Option<&[u8]> {
        let bytes = path.file_name()?.as_bytes();
        // /proc keeps identifying a running binary after an upgrade unlinks it.
        #[cfg(target_os = "linux")]
        let bytes = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
        Some(bytes)
    }
    #[cfg(target_os = "linux")]
    let download: &[u8] = b"recastLinux";
    #[cfg(target_os = "macos")]
    let download: &[u8] = b"recastMac";
    let release_names = [b"recast".as_slice(), download];
    matches!((name(executable), name(current)), (Some(a), Some(b))
        if a == b || (release_names.contains(&a) && release_names.contains(&b)))
}

/// The macOS half of the same question, asked of `libproc` because there is no
/// `/proc` to read.
///
/// A readable executable path does not establish ownership on macOS.
///
/// This lives here rather than in `instance` so that both callers — the stop
/// path below and the duplicate-instance sweep — ask the same question of the
/// same code, which is already how Linux is arranged.
#[cfg(target_os = "macos")]
pub fn is_our_process(pid: u32) -> bool {
    use std::ffi::c_void;

    /// `PROC_PIDPATHINFO_MAXSIZE` from `<sys/proc_info.h>`.
    const PATH_MAX: usize = 4 * 1024;

    // libproc, from libSystem — no crate needed, and no `ps` subprocess either.
    extern "C" {
        fn proc_pidpath(pid: i32, buffer: *mut c_void, buffersize: u32) -> i32;
    }

    let mut buf = vec![0u8; PATH_MAX];
    let written =
        unsafe { proc_pidpath(pid as i32, buf.as_mut_ptr() as *mut c_void, PATH_MAX as u32) };
    if written <= 0 {
        return false; // no such process, or it is not ours to look at
    }
    buf.truncate(written as usize);
    use std::os::unix::ffi::OsStrExt;
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&buf));
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    executable_matches(path, &current) && mac_process_owned_by(pid, unsafe { nix::libc::getuid() })
}

#[cfg(target_os = "macos")]
fn mac_process_owned_by(pid: u32, uid: u32) -> bool {
    use nix::libc::{proc_bsdinfo, proc_pidinfo, PROC_PIDTBSDINFO};
    let mut info = std::mem::MaybeUninit::<proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<proc_bsdinfo>() as i32;
    unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) == size
            && info.assume_init().pbi_ruid == uid
    }
}

/// The file name of our own executable, which is what a process is recognised
/// by. Taken from the running binary rather than hardcoded, so a renamed copy
/// still recognises earlier instances using that name.
#[cfg(all(target_os = "linux", test))]
fn our_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "recast".to_string())
}

/// Remove the pidfile if — and only if — it names `pid`.
///
/// For whoever stopped that process to call afterwards. The daemon cannot clean
/// up after itself here: it is stopped by a signal it does not handle, so it
/// never gets the chance, leaving a stale entry for the next stop command.
///
/// The equality test is the whole point. A blind `remove_file` would delete the
/// *new* instance's pidfile in the ordinary case, because by the time an
/// instance is confirmed gone its replacement has often already written one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn forget_pidfile(pid: u32) {
    let Some(path) = pidfile_path() else {
        return;
    };
    let _ = remove_pidfile_if(&path, pid);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_pidfile_if(path: &std::path::Path, pid: u32) -> std::io::Result<()> {
    let _lock = lock_pidfile(path)?;
    match read_pidfile(path) {
        Ok(contents) if contents.trim().parse() == Ok(pid) => fs::remove_file(path),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Outcome of a `--stop` request.
#[derive(Debug, PartialEq)]
#[allow(dead_code)]
pub enum Stopped {
    /// The listener exited after a stop request.
    Signalled(u32),
    /// The pidfile named a process that is gone; the stale file was removed.
    Stale,
    /// There was no pidfile.
    NotRunning,
    /// This platform never writes one, so this is not how ReCast is stopped
    /// here. Carries the way that it is.
    Unsupported(&'static str),
}

/// Stop a matching LaunchAgent for this login session, preserving its plist
/// and enabled state so it can start again at the next login.
#[cfg(target_os = "macos")]
pub fn stop_launch_agent(pid: u32) -> std::io::Result<bool> {
    stop_launch_agent_with(pid, unsafe { nix::libc::getuid() }, run_launchctl)
}

#[cfg(target_os = "macos")]
pub(crate) fn gui_launch_agent_pid() -> std::io::Result<Option<u32>> {
    let target = launch_agent_target(unsafe { nix::libc::getuid() });
    query_launch_agent_pid(&target, run_launchctl)
}

#[cfg(target_os = "macos")]
fn run_launchctl(args: &[&str]) -> std::io::Result<Option<String>> {
    let output = std::process::Command::new("/bin/launchctl")
        .args(args)
        .output()?;
    launchctl_output(args, output)
}

#[cfg(target_os = "macos")]
fn launchctl_output(
    args: &[&str],
    output: std::process::Output,
) -> std::io::Result<Option<String>> {
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    // launchctl distinguishes a missing domain (112) and service (113) from
    // a failed query. Only the first two rule out a supervised instance.
    if matches!(args, ["print", _]) && matches!(output.status.code(), Some(112 | 113)) {
        return Ok(None);
    }
    Err(std::io::Error::other(format!(
        "launchctl {} failed ({}): {}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim(),
    )))
}

#[cfg(any(target_os = "macos", test))]
fn launch_agent_target(uid: u32) -> String {
    format!("gui/{uid}/org.recast")
}

#[cfg(any(target_os = "macos", test))]
fn query_launch_agent_pid(
    target: &str,
    run: impl FnOnce(&[&str]) -> std::io::Result<Option<String>>,
) -> std::io::Result<Option<u32>> {
    let listing = run(&["print", target])?;
    Ok(listing.as_deref().and_then(launch_agent_pid))
}

#[cfg(any(target_os = "macos", test))]
fn stop_launch_agent_with(
    pid: u32,
    uid: u32,
    mut run: impl FnMut(&[&str]) -> std::io::Result<Option<String>>,
) -> std::io::Result<bool> {
    let target = launch_agent_target(uid);
    if query_launch_agent_pid(&target, &mut run)? != Some(pid) {
        return Ok(false);
    }
    if run(&["bootout", &target])?.is_none() {
        return Err(std::io::Error::other(format!(
            "could not stop LaunchAgent {target}; ReCast was left running"
        )));
    }
    Ok(true)
}

#[cfg(any(target_os = "macos", test))]
fn launch_agent_pid(listing: &str) -> Option<u32> {
    let mut depth = 0usize;
    for line in listing.lines().map(str::trim) {
        if depth == 1 {
            if let Some(("pid", value)) =
                line.split_once('=').map(|(key, value)| (key.trim(), value))
            {
                return value.trim().parse().ok();
            }
        }
        if line.ends_with("= {") || line == "{" {
            depth += 1;
        } else if line == "}" {
            depth = depth.saturating_sub(1);
        }
    }
    None
}

/// Ask the registered listener to stop after verifying its process identity.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn stop_daemon() -> std::io::Result<Stopped> {
    let pidfile = pidfile_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Unable to locate cache directory",
        )
    })?;
    let contents = match read_pidfile(&pidfile) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Stopped::NotRunning);
        }
        Err(error) => return Err(error),
    };
    let pid: u32 = contents.trim().parse().map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid PID in pidfile")
    })?;
    // Checked before the signal is sent, not after: this is the whole
    // difference between stopping our daemon and killing whatever inherited
    // its PID.
    if pid == process::id() || !is_our_process(pid) {
        remove_pidfile_if(&pidfile, pid)?;
        return Ok(Stopped::Stale);
    }
    #[cfg(target_os = "macos")]
    {
        if stop_launch_agent(pid)? {
            return confirm_stopped(pid);
        }
        // The process may have exited while launchctl checked the GUI domain.
        if !is_our_process(pid) {
            remove_pidfile_if(&pidfile, pid)?;
            return Ok(Stopped::Stale);
        }
    }
    // SIGTERM directly. This used to fork and exec `/bin/kill` — a whole
    // process, a PATH lookup and a wait, to make one syscall we can make here.
    // Worse than wasteful: it depended on `kill` being on the PATH of whatever
    // shell was in use, and reported success whether or not the signal landed,
    // because it never looked at the exit status.
    match signal::kill(Pid::from_raw(pid as i32), Signal::SIGTERM) {
        Ok(()) => confirm_stopped(pid),
        // The identity check above passed, so the process was ours a moment
        // ago; ESRCH here means it exited in between. Nothing to stop, and the
        // pidfile is now stale.
        Err(nix::errno::Errno::ESRCH) => {
            remove_pidfile_if(&pidfile, pid)?;
            Ok(Stopped::Stale)
        }
        Err(e) => Err(std::io::Error::other(format!(
            "could not signal pid {pid}: {e}"
        ))),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn confirm_stopped(pid: u32) -> std::io::Result<Stopped> {
    if !crate::instance::wait_until_stopped(pid) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("ReCast (pid {pid}) is still running after the stop request"),
        ));
    }
    forget_pidfile(pid);
    Ok(Stopped::Signalled(pid))
}

/// Windows runs ReCast in the foreground under the per-user `Run` key and
/// writes no pidfile — `--stop` has nothing to read and must say so rather than
/// claim a stop it did not make.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn stop_daemon() -> std::io::Result<Stopped> {
    #[cfg(target_os = "windows")]
    let how = "quit it from the tray icon, or end the `recast` task in Task Manager";
    #[cfg(not(target_os = "windows"))]
    let how = "this platform has no daemon mode";
    Ok(Stopped::Unsupported(how))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn stale_cleanup_waits_for_a_new_pidfile_and_preserves_it() {
        let dir = crate::complete::config_dir()
            .unwrap()
            .join("pidfile-lock-test");
        let path = dir.join("pid");
        let writer = lock_pidfile(&path).unwrap();
        crate::settings::write_atomic(&path, "123\n").unwrap();
        let (finished, wait) = std::sync::mpsc::channel();
        let stale_path = path.clone();
        let cleanup = std::thread::spawn(move || {
            remove_pidfile_if(&stale_path, 123).unwrap();
            finished.send(()).unwrap();
        });
        assert_eq!(
            wait.recv_timeout(std::time::Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        crate::settings::write_atomic(&path, "456\n").unwrap();
        drop(writer);
        cleanup.join().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "456\n");
        remove_pidfile_if(&path, 456).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn matching_executable_requires_the_same_user() {
        let pid = std::process::id();
        let uid = unsafe { nix::libc::getuid() };
        assert!(is_our_process(pid));
        assert!(!mac_process_owned_by(pid, uid.wrapping_add(1)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn matching_process_names_do_not_identify_unrelated_executables() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("recast-process-identity-{}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let executable = dir.join(our_name());
        symlink("/bin/sleep", &executable).unwrap();
        let mut child = process::Command::new(&executable)
            .arg("30")
            .spawn()
            .unwrap();
        // Under a busy test run /proc can briefly still expose the forked
        // parent's executable. Wait for the fixture to finish exec before
        // asserting the identity of the unrelated program.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while is_our_process(child.id()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let recognized = is_our_process(child.id());
        let _ = child.kill();
        child.wait().unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(
            !recognized,
            "a matching comm must not identify another executable"
        );
        assert!(is_our_process(process::id()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn executable_identity_preserves_upgrades_and_full_names() {
        use std::path::Path;
        let current = Path::new("/new/recast-long-binary-name");
        for (executable, expected) in [
            ("/old/recast-long-binary-name", true),
            ("/old/recast-long-binary-name (deleted)", true),
            ("/old/recast-long-bin", false),
            ("/old/recast-long-binary-other", false),
            ("/usr/bin/python3", false),
            ("/", false),
        ] {
            assert_eq!(executable_matches(Path::new(executable), current), expected);
        }
        assert!(executable_matches(
            Path::new("/old/recast"),
            Path::new("/new/recast (deleted)")
        ));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn official_download_and_installed_binary_match() {
        use std::path::Path;

        let installed = Path::new("/installed/recast");
        #[cfg(target_os = "linux")]
        let download = Path::new("/downloads/recastLinux");
        #[cfg(target_os = "macos")]
        let download = Path::new("/downloads/recastMac");

        assert!(executable_matches(installed, download));
        assert!(executable_matches(download, installed));
        assert!(!executable_matches(download, Path::new("/test/recast-dev")));
        assert!(!executable_matches(
            installed,
            Path::new("/test/recast-dev")
        ));
    }

    const AGENT: &str = "gui/501/org.recast = {\n\tstate = running\n\tenvironment = {\n\t\tpid = 99\n\t}\n\tpid = 123\n}\n";

    #[test]
    fn intentional_stop_removes_only_the_matching_login_job() {
        let mut calls = Vec::new();
        let stopped = stop_launch_agent_with(123, 501, |args| {
            calls.push(args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
            Ok(Some(if args[0] == "print" {
                AGENT.to_string()
            } else {
                String::new()
            }))
        });
        assert!(stopped.unwrap());
        assert_eq!(
            calls,
            [
                ["print", "gui/501/org.recast"],
                ["bootout", "gui/501/org.recast"],
            ]
        );
    }

    #[test]
    fn manual_instances_and_missing_jobs_do_not_change_launchd() {
        for listing in [None, Some(AGENT.to_string()), Some("pid = 99".to_string())] {
            let mut calls = 0;
            let stopped = stop_launch_agent_with(99, 501, |args| {
                calls += 1;
                assert_eq!(args, ["print", "gui/501/org.recast"]);
                Ok(listing.clone())
            });
            assert!(!stopped.unwrap());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn failed_bootout_does_not_report_a_successful_stop() {
        let result = stop_launch_agent_with(123, 501, |args| {
            Ok((args[0] == "print").then(|| AGENT.to_string()))
        });
        assert!(result.unwrap_err().to_string().contains("left running"));
    }

    #[test]
    fn launchctl_execution_errors_are_reported() {
        for failing_command in ["print", "bootout"] {
            let result = stop_launch_agent_with(123, 501, |args| {
                if args[0] == failing_command {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "launchctl denied",
                    ))
                } else {
                    Ok(Some(AGENT.to_string()))
                }
            });
            assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn failed_launchctl_inspection_is_distinct_from_an_absent_job() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::{ExitStatus, Output};

        let output = |code| Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: AGENT.as_bytes().to_vec(),
            stderr: b"launchctl detail\n".to_vec(),
        };
        let target = launch_agent_target(501);
        assert_eq!(
            query_launch_agent_pid(&target, |args| launchctl_output(args, output(0))).unwrap(),
            Some(123)
        );
        for code in [112, 113] {
            assert_eq!(
                query_launch_agent_pid(&target, |args| launchctl_output(args, output(code)))
                    .unwrap(),
                None
            );
        }
        let error = stop_launch_agent_with(123, 501, |args| {
            assert_eq!(args, ["print", target.as_str()]);
            launchctl_output(args, output(1))
        })
        .unwrap_err();
        assert!(error.to_string().contains("launchctl detail"));
        assert!(launchctl_output(&["bootout", &target], output(113)).is_err());
    }
}
