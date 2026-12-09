//! Transparent PTY passthrough wrapper (`vibeface watch -- <cmd...>`) that parses OSC 7501
//! (Program Status Protocol) sequences from the child's output stream and reports them
//! non-blockingly to the local Vibeface Node without modifying any harness configuration.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;
#[cfg(not(unix))]
use anyhow::bail;
use std::future::Future;
use vibeface_control::osc7501::ProgramStatus;

/// Runs `<command>` inside a transparent PTY on Unix, forwarding stdin/stdout/window resizes
/// byte-for-byte while parsing OSC 7501 status updates and delivering them to `on_status`.
/// Returns the child process exit code.
#[cfg(unix)]
pub async fn run_pty_watch<F, Fut>(
    program: &str,
    args: &[String],
    cwd: &std::path::Path,
    default_app: Option<String>,
    on_status: F,
) -> Result<u8>
where
    F: Fn(ProgramStatus, u32) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    use std::collections::VecDeque;
    use std::io::{IsTerminal, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::Notify;
    use vibeface_control::osc7501::{CAPABILITY_REPLY, Osc7501Scanner, ProgramState, ScannerEvent};

    // Guard POSIX `ptsname` which returns a pointer to static storage.
    static PTSNAME_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    struct RawModeGuard {
        fd: libc::c_int,
        original: libc::termios,
    }

    impl RawModeGuard {
        fn enter(fd: libc::c_int) -> Option<Self> {
            let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: valid file descriptor checked by caller (`IsTerminal`).
            if unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } != 0 {
                return None;
            }
            let original = unsafe { original.assume_init() };
            let mut raw = original;
            unsafe {
                libc::cfmakeraw(&mut raw);
            }
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
                return None;
            }
            Some(Self { fd, original })
        }
    }

    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
            }
        }
    }

    struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }

    struct StatusQueue {
        inner: Mutex<(VecDeque<ProgramStatus>, bool)>,
        notify: Notify,
    }

    impl StatusQueue {
        const CAP: usize = 64;

        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: Mutex::new((VecDeque::new(), false)),
                notify: Notify::new(),
            })
        }

        fn push(&self, status: ProgramStatus) {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.1 {
                return;
            }
            // Coalesce consecutive `Working` progress ticks so bursts never starve terminal events.
            if status.state == ProgramState::Working
                && guard
                    .0
                    .back()
                    .is_some_and(|back| back.state == ProgramState::Working)
            {
                *guard.0.back_mut().unwrap() = status;
                self.notify.notify_one();
                return;
            }
            if guard.0.len() >= Self::CAP {
                if let Some(idx) = guard.0.iter().position(|item| {
                    matches!(item.state, ProgramState::Working | ProgramState::Idle)
                }) {
                    guard.0.remove(idx);
                } else if matches!(status.state, ProgramState::Working | ProgramState::Idle) {
                    return;
                } else {
                    guard.0.pop_front();
                }
            }
            guard.0.push_back(status);
            self.notify.notify_one();
        }

        fn close(&self) {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.1 = true;
            self.notify.notify_one();
        }

        async fn recv(&self) -> Option<ProgramStatus> {
            loop {
                let notified = self.notify.notified();
                {
                    let mut guard = self
                        .inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(next) = guard.0.pop_front() {
                        return Some(next);
                    }
                    if guard.1 {
                        return None;
                    }
                }
                notified.await;
            }
        }
    }

    fn dup_cloexec(fd: libc::c_int) -> std::io::Result<OwnedFd> {
        let duped = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if duped < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(duped) })
    }

    fn copy_winsize(from_fd: libc::c_int, to_fd: libc::c_int) {
        let mut ws = std::mem::MaybeUninit::<libc::winsize>::uninit();
        unsafe {
            if libc::ioctl(from_fd, libc::TIOCGWINSZ, ws.as_mut_ptr()) == 0 {
                let ws = ws.assume_init();
                let _ = libc::ioctl(to_fd, libc::TIOCSWINSZ, &ws);
            }
        }
    }

    let master_fd = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("failed to open PTY master");
        }
        let owned = OwnedFd::from_raw_fd(fd);
        if libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(std::io::Error::last_os_error())
                .context("failed to set FD_CLOEXEC on PTY master");
        }
        owned
    };
    let slave_path = {
        let _guard = PTSNAME_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe {
            if libc::grantpt(master_fd.as_raw_fd()) != 0 {
                return Err(std::io::Error::last_os_error()).context("grantpt failed");
            }
            if libc::unlockpt(master_fd.as_raw_fd()) != 0 {
                return Err(std::io::Error::last_os_error()).context("unlockpt failed");
            }
            let ptr = libc::ptsname(master_fd.as_raw_fd());
            if ptr.is_null() {
                return Err(std::io::Error::last_os_error()).context("ptsname failed");
            }
            std::ffi::CStr::from_ptr(ptr)
                .to_str()
                .context("PTY slave path is not UTF-8")?
                .to_owned()
        }
    };
    let slave_cpath = std::ffi::CString::new(slave_path.as_str())?;
    let slave_fd = unsafe {
        let fd = libc::open(
            slave_cpath.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("failed to open PTY slave");
        }
        OwnedFd::from_raw_fd(fd)
    };

    let stdin_is_tty = std::io::stdin().is_terminal();
    let stdout_is_tty = std::io::stdout().is_terminal();
    if stdin_is_tty {
        copy_winsize(libc::STDIN_FILENO, master_fd.as_raw_fd());
    } else if stdout_is_tty {
        copy_winsize(libc::STDOUT_FILENO, master_fd.as_raw_fd());
    }
    let raw_guard = Arc::new(Mutex::new(
        stdin_is_tty.and_then_raw(|| RawModeGuard::enter(libc::STDIN_FILENO)),
    ));

    let slave_raw = slave_fd.as_raw_fd();
    let slave_in = dup_cloexec(slave_raw).context("failed to dup PTY slave stdin")?;
    let slave_out = dup_cloexec(slave_raw).context("failed to dup PTY slave stdout")?;
    let slave_err = dup_cloexec(slave_raw).context("failed to dup PTY slave stderr")?;

    // Duplicate master FD with FD_CLOEXEC before spawning child or background tasks so every
    // writer and resize listener holds an owned descriptor rather than a bare RawFd.
    let master_writer = Arc::new(Mutex::new(std::fs::File::from(
        dup_cloexec(master_fd.as_raw_fd()).context("failed to dup PTY master")?,
    )));

    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::from(slave_in))
        .stdout(std::process::Stdio::from(slave_out))
        .stderr(std::process::Stdio::from(slave_err));
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd"
            ))]
            let tiocsctty = libc::TIOCSCTTY as libc::c_ulong;
            #[cfg(not(any(
                target_os = "macos",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd"
            )))]
            let tiocsctty = libc::TIOCSCTTY;
            let _ = libc::ioctl(0, tiocsctty, 0);
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to start `{program}`"))?;
    let child_pid = child.id();
    // Drop `command` (which still holds `Stdio::from(slave_{in,out,err})`) and `slave_fd`
    // immediately so the parent holds zero PTY slave descriptors and Linux PTY reads see EIO
    // as soon as the child exits.
    drop(command);
    drop(slave_fd);

    let queue = StatusQueue::new();
    let reporter_queue = queue.clone();
    let reporter_fn = Arc::new(on_status);
    let reporter_task = tokio::spawn(async move {
        while let Some(status) = reporter_queue.recv().await {
            (reporter_fn)(status, child_pid).await;
        }
    });

    let _resize_guard = AbortOnDrop(if stdin_is_tty || stdout_is_tty {
        let source_fd = if stdin_is_tty {
            libc::STDIN_FILENO
        } else {
            libc::STDOUT_FILENO
        };
        let resize_writer = master_writer.clone();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
            .ok()
            .map(|mut sig| {
                tokio::spawn(async move {
                    while sig.recv().await.is_some() {
                        if let Ok(guard) = resize_writer.lock() {
                            copy_winsize(source_fd, guard.as_raw_fd());
                        }
                    }
                })
            })
    } else {
        None
    });

    // Restore original termios and forward termination signals to the child on SIGTERM/SIGHUP.
    let _signal_guard = AbortOnDrop({
        let term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
        let raw_on_sig = raw_guard.clone();
        match (term, hup) {
            (None, None) => None,
            (mut term, mut hup) => Some(tokio::spawn(async move {
                let sig = tokio::select! {
                    Some(()) = async {
                        match term.as_mut() {
                            Some(s) => s.recv().await,
                            None => std::future::pending().await,
                        }
                    } => libc::SIGTERM,
                    Some(()) = async {
                        match hup.as_mut() {
                            Some(s) => s.recv().await,
                            None => std::future::pending().await,
                        }
                    } => libc::SIGHUP,
                };
                if let Ok(mut guard) = raw_on_sig.lock() {
                    let _ = guard.take();
                }
                if let Ok(pid) = libc::pid_t::try_from(child_pid) {
                    unsafe {
                        let _ = libc::kill(pid, sig);
                    }
                }
            })),
        }
    });

    // Only forward stdin when stdin is a TTY so non-interactive test harnesses do not stall on EOF.
    let _stdin_thread = stdin_is_tty.then(|| {
        let writer = master_writer.clone();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let Ok(mut guard) = writer.lock() else {
                            break;
                        };
                        if guard.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = guard.flush();
                    }
                }
            }
        })
    });

    let master_reader_fd = master_fd;
    let query_writer = master_writer.clone();
    let queue_out = queue.clone();
    let default_app_out = default_app.clone();
    let ephemeral_flag = Arc::new(AtomicBool::new(false));
    let ephemeral_out = ephemeral_flag.clone();
    let (output_done_tx, output_done_rx) = tokio::sync::oneshot::channel::<()>();
    // Use an OS thread rather than `spawn_blocking` so an orphaned background daemon holding
    // the PTY slave FD cannot block Tokio `Runtime::drop()` after the child exits.
    std::thread::spawn(move || {
        let mut master = std::fs::File::from(master_reader_fd);
        let mut stdout = std::io::stdout();
        let mut scanner = Osc7501Scanner::new();
        let mut buf = [0u8; 8192];
        loop {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let (passthrough, events) = scanner.feed_passthrough(&buf[..n]);
                    if !passthrough.is_empty() {
                        let _ = stdout.write_all(&passthrough);
                        let _ = stdout.flush();
                    }
                    for event in events {
                        match event {
                            ScannerEvent::Query => {
                                if let Ok(mut guard) = query_writer.lock() {
                                    let _ = guard.write_all(CAPABILITY_REPLY.as_bytes());
                                    let _ = guard.flush();
                                }
                            }
                            ScannerEvent::Status(mut status) => {
                                if status.app.is_none() {
                                    status.app = default_app_out.clone();
                                }
                                ephemeral_out.store(status.state.is_ephemeral(), Ordering::Release);
                                queue_out.push(status);
                            }
                            ScannerEvent::EphemeralClear => {
                                if ephemeral_out.swap(false, Ordering::AcqRel) {
                                    queue_out.push(ProgramStatus {
                                        state: ProgramState::Clear,
                                        kind: None,
                                        progress: None,
                                        id: None,
                                        app: default_app_out.clone(),
                                        title: None,
                                        msg: None,
                                    });
                                }
                            }
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                // Linux PTYs return EIO when the last slave descriptor closes.
                Err(_) => break,
            }
        }
        let trailing = scanner.flush_passthrough();
        if !trailing.is_empty() {
            let _ = stdout.write_all(&trailing);
            let _ = stdout.flush();
        }
        let _ = output_done_tx.send(());
    });

    let exit_status = tokio::task::spawn_blocking(move || child.wait()).await??;
    // Stop forwarding signals immediately once the child has been reaped to avoid PID reuse.
    drop(_signal_guard);
    // Bound post-exit output drain so orphaned background daemons holding the PTY slave cannot
    // trap the user's terminal in raw mode indefinitely.
    let _ = tokio::time::timeout(std::time::Duration::from_millis(500), output_done_rx).await;
    let ephemeral_active = ephemeral_flag.load(Ordering::Acquire);
    if let Ok(mut guard) = raw_guard.lock() {
        let _ = guard.take();
    }
    if ephemeral_active {
        queue.push(ProgramStatus {
            state: ProgramState::Clear,
            kind: None,
            progress: None,
            id: None,
            app: default_app,
            title: None,
            msg: None,
        });
    }
    queue.close();
    // Allow brief bounded time for the final status report to reach the local Node.
    let _ = tokio::time::timeout(std::time::Duration::from_millis(800), reporter_task).await;

    let code = if let Some(code) = exit_status.code() {
        u8::try_from(code).unwrap_or(1)
    } else if let Some(signal) = exit_status.signal() {
        u8::try_from(128 + signal).unwrap_or(1)
    } else {
        1
    };
    Ok(code)
}

#[cfg(unix)]
trait BoolExt {
    fn and_then_raw<T>(self, f: impl FnOnce() -> Option<T>) -> Option<T>;
}

#[cfg(unix)]
impl BoolExt for bool {
    fn and_then_raw<T>(self, f: impl FnOnce() -> Option<T>) -> Option<T> {
        if self { f() } else { None }
    }
}

#[cfg(not(unix))]
pub async fn run_pty_watch<F, Fut>(
    _program: &str,
    _args: &[String],
    _cwd: &std::path::Path,
    _default_app: Option<String>,
    _on_status: F,
) -> Result<u8>
where
    F: Fn(ProgramStatus, u32) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    bail!(
        "`vibeface watch` PTY passthrough is currently supported on Unix; use `vibeface report` to forward OSC 7501 status from your terminal"
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use vibeface_control::osc7501::{BlockKind, ProgramState};

    #[tokio::test]
    async fn pty_watch_captures_osc_7501_statuses_and_clears_ephemeral_on_exit() -> Result<()> {
        let seen = Arc::new(Mutex::new(Vec::<(ProgramStatus, u32)>::new()));
        let seen_cb = seen.clone();
        let script = r#"printf 'hello\033]7501;state=working:progress=40\033\\\033]7501;state=blocked:kind=permission:msg=Y29uZmlybT8=\033\\'"#;
        let code = run_pty_watch(
            "sh",
            &["-c".into(), script.into()],
            &std::env::temp_dir(),
            Some("claude".into()),
            move |status, pid| {
                let seen = seen_cb.clone();
                async move {
                    seen.lock().unwrap().push((status, pid));
                }
            },
        )
        .await?;
        assert_eq!(code, 0);
        let events = seen.lock().unwrap().clone();
        assert_eq!(events.len(), 3, "{events:?}");
        assert_ne!(events[0].1, std::process::id(), "reports child PID");
        assert_eq!(events[0].0.state, ProgramState::Working);
        assert_eq!(events[0].0.progress, Some(40));
        assert_eq!(events[0].0.app.as_deref(), Some("claude"));
        assert_eq!(events[1].0.state, ProgramState::Blocked);
        assert_eq!(events[1].0.kind, Some(BlockKind::Permission));
        assert_eq!(events[1].0.msg.as_deref(), Some("confirm?"));
        assert_eq!(
            events[2].0.state,
            ProgramState::Clear,
            "ephemeral state is cleared automatically when the child exits"
        );
        Ok(())
    }

    #[tokio::test]
    async fn pty_watch_preserves_child_nonzero_exit_code() -> Result<()> {
        let code = run_pty_watch(
            "sh",
            &["-c".into(), "exit 42".into()],
            &std::env::temp_dir(),
            None,
            |_status, _pid| async {},
        )
        .await?;
        assert_eq!(code, 42);
        Ok(())
    }

    #[tokio::test]
    async fn pty_watch_does_not_leak_pty_master_or_extra_slave_fds_to_child() -> Result<()> {
        let script = r#"
            python3 -c '
import fcntl, os, stat, sys
stdin_stat = os.fstat(0)
fd_dir = "/dev/fd" if os.path.isdir("/dev/fd") else "/proc/self/fd"
for name in os.listdir(fd_dir):
    if not name.isdigit():
        continue
    fd = int(name)
    if fd <= 2:
        continue
    try:
        st = os.fstat(fd)
    except OSError:
        continue
    if os.isatty(fd):
        sys.stderr.write(f"LEAKED_TTY_FD={fd}\n")
        sys.exit(9)
    if stat.S_ISCHR(st.st_mode) and st.st_rdev == stdin_stat.st_rdev:
        sys.stderr.write(f"LEAKED_SLAVE_FD={fd}\n")
        sys.exit(9)
    path = ""
    if fd_dir == "/proc/self/fd":
        try:
            path = os.readlink(f"{fd_dir}/{fd}")
        except OSError:
            pass
    else:
        try:
            # macOS F_GETPATH = 50
            path = fcntl.fcntl(fd, 50, b"\x00" * 1024).split(b"\x00", 1)[0].decode(errors="ignore")
        except OSError:
            pass
    if any(tok in path for tok in ("ptmx", "/dev/pts/", "/dev/ttys")):
        sys.stderr.write(f"LEAKED_PTY_FD={fd}({path})\n")
        sys.exit(9)
'
        "#;
        let code = run_pty_watch(
            "sh",
            &["-c".into(), script.into()],
            &std::env::temp_dir(),
            None,
            |_status, _pid| async {},
        )
        .await?;
        assert_eq!(
            code, 0,
            "child must not inherit PTY master or extra slave FDs"
        );
        Ok(())
    }

    #[tokio::test]
    async fn pty_watch_answers_capability_query_and_clears_on_osc_133_and_ris() -> Result<()> {
        let seen = Arc::new(Mutex::new(Vec::<ProgramStatus>::new()));
        let seen_cb = seen.clone();
        // Probe OSC 7501 capability (`?`), read the wrapper's reply from stdin, verify it, then
        // exercise both OSC 133;A prompt return and ESC c (RIS) ephemeral clear triggers.
        let script = r#"
            python3 -c '
import os, select, sys, termios
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
new = termios.tcgetattr(fd)
new[3] &= ~(termios.ICANON | termios.ECHO)
termios.tcsetattr(fd, termios.TCSANOW, new)
try:
    sys.stdout.write("\x1b]7501;?\x07")
    sys.stdout.flush()
    buf = b""
    while b"\x1b\\" not in buf:
        r, _, _ = select.select([fd], [], [], 2.0)
        if not r:
            sys.exit(7)
        buf += os.read(fd, 256)
    if b"states=idle,working,blocked,done,error,clear" not in buf:
        sys.exit(8)
    sys.stdout.write("\x1b]7501;state=working:app=codex\x07\x1b]133;A\x07")
    sys.stdout.write("\x1b]7501;state=working:app=codex\x07\x1bc")
    sys.stdout.flush()
finally:
    termios.tcsetattr(fd, termios.TCSANOW, old)
'
        "#;
        let code = run_pty_watch(
            "sh",
            &["-c".into(), script.into()],
            &std::env::temp_dir(),
            Some("codex".into()),
            move |status, _pid| {
                let seen = seen_cb.clone();
                async move {
                    seen.lock().unwrap().push(status);
                }
            },
        )
        .await?;
        assert_eq!(code, 0, "child received valid OSC 7501 capability reply");
        let states: Vec<ProgramState> = seen.lock().unwrap().iter().map(|s| s.state).collect();
        assert_eq!(
            states,
            vec![
                ProgramState::Working,
                ProgramState::Clear,
                ProgramState::Working,
                ProgramState::Clear,
            ],
            "OSC 133;A and ESC c both clear active ephemeral state"
        );
        Ok(())
    }
}
