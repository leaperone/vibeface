//! Transparent PTY passthrough wrapper (`vibeface watch -- <cmd...>`) that parses OSC 7501
//! (Program Status Protocol) sequences from the child's output stream and reports them
//! non-blockingly to the local Vibeface Node without modifying any harness configuration.

#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;
#[cfg(not(unix))]
use anyhow::bail;
use std::future::Future;
use vibeface_control::osc7501::{ProgramState, ProgramStatus};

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
    F: Fn(ProgramStatus) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    use std::io::{IsTerminal, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::{Arc, Mutex, OnceLock};
    use tokio::sync::mpsc;
    use vibeface_control::osc7501::{CAPABILITY_REPLY, Osc7501Scanner, ScannerEvent};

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
        OwnedFd::from_raw_fd(fd)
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
        let fd = libc::open(slave_cpath.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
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
    let _raw_guard = stdin_is_tty.then(|| RawModeGuard::enter(libc::STDIN_FILENO));

    let slave_raw = slave_fd.as_raw_fd();
    let slave_in = unsafe { libc::dup(slave_raw) };
    let slave_out = unsafe { libc::dup(slave_raw) };
    let slave_err = unsafe { libc::dup(slave_raw) };
    if slave_in < 0 || slave_out < 0 || slave_err < 0 {
        for fd in [slave_in, slave_out, slave_err] {
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
        }
        return Err(std::io::Error::last_os_error()).context("failed to dup PTY slave descriptors");
    }

    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(unsafe { std::process::Stdio::from_raw_fd(slave_in) })
        .stdout(unsafe { std::process::Stdio::from_raw_fd(slave_out) })
        .stderr(unsafe { std::process::Stdio::from_raw_fd(slave_err) });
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
    // Drop the parent's slave FD immediately so reading master sees EOF when child exits.
    drop(slave_fd);

    let (tx, mut rx) = mpsc::channel::<ProgramStatus>(64);
    let reporter_fn = Arc::new(on_status);
    let reporter_task = tokio::spawn(async move {
        while let Some(status) = rx.recv().await {
            (reporter_fn)(status).await;
        }
    });

    let resize_master = master_fd.as_raw_fd();
    let resize_task = if stdin_is_tty || stdout_is_tty {
        let source_fd = if stdin_is_tty {
            libc::STDIN_FILENO
        } else {
            libc::STDOUT_FILENO
        };
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
            .ok()
            .map(|mut sig| {
                tokio::spawn(async move {
                    while sig.recv().await.is_some() {
                        copy_winsize(source_fd, resize_master);
                    }
                })
            })
    } else {
        None
    };

    // Duplicate master FD for the stdin writer thread and capability query replies.
    let writer_raw = unsafe { libc::dup(master_fd.as_raw_fd()) };
    if writer_raw < 0 {
        return Err(std::io::Error::last_os_error()).context("failed to dup PTY master");
    }
    let master_writer = Arc::new(Mutex::new(unsafe {
        std::fs::File::from_raw_fd(writer_raw)
    }));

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
    let tx_out = tx.clone();
    let default_app_out = default_app.clone();
    let output_handle = tokio::task::spawn_blocking(move || -> bool {
        let mut master = std::fs::File::from(master_reader_fd);
        let mut stdout = std::io::stdout();
        let mut scanner = Osc7501Scanner::new();
        let mut buf = [0u8; 8192];
        let mut ephemeral_active = false;
        loop {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    let _ = stdout.write_all(chunk);
                    let _ = stdout.flush();
                    for event in scanner.feed(chunk) {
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
                                ephemeral_active = status.state.is_ephemeral();
                                let _ = tx_out.try_send(status);
                            }
                            ScannerEvent::EphemeralClear => {
                                if ephemeral_active {
                                    ephemeral_active = false;
                                    let _ = tx_out.try_send(ProgramStatus {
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
        ephemeral_active
    });

    let exit_status = tokio::task::spawn_blocking(move || child.wait()).await??;
    let ephemeral_active = output_handle.await.unwrap_or(false);
    if let Some(task) = resize_task {
        task.abort();
    }
    if ephemeral_active {
        let _ = tx.try_send(ProgramStatus {
            state: ProgramState::Clear,
            kind: None,
            progress: None,
            id: None,
            app: default_app,
            title: None,
            msg: None,
        });
    }
    drop(tx);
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

#[cfg(not(unix))]
pub async fn run_pty_watch<F, Fut>(
    _program: &str,
    _args: &[String],
    _cwd: &std::path::Path,
    _default_app: Option<String>,
    _on_status: F,
) -> Result<u8>
where
    F: Fn(ProgramStatus) -> Fut + Send + Sync + 'static,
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
    use vibeface_control::osc7501::BlockKind;

    #[tokio::test]
    async fn pty_watch_captures_osc_7501_statuses_and_clears_ephemeral_on_exit() -> Result<()> {
        let seen = Arc::new(Mutex::new(Vec::<ProgramStatus>::new()));
        let seen_cb = seen.clone();
        let script = r#"printf 'hello\033]7501;state=working:progress=40\033\\\033]7501;state=blocked:kind=permission:msg=Y29uZmlybT8=\033\\'"#;
        let code = run_pty_watch(
            "sh",
            &["-c".into(), script.into()],
            &std::env::temp_dir(),
            Some("claude".into()),
            move |status| {
                let seen = seen_cb.clone();
                async move {
                    seen.lock().unwrap().push(status);
                }
            },
        )
        .await?;
        assert_eq!(code, 0);
        let events = seen.lock().unwrap().clone();
        assert_eq!(events.len(), 3, "{events:?}");
        assert_eq!(events[0].state, ProgramState::Working);
        assert_eq!(events[0].progress, Some(40));
        assert_eq!(events[0].app.as_deref(), Some("claude"));
        assert_eq!(events[1].state, ProgramState::Blocked);
        assert_eq!(events[1].kind, Some(BlockKind::Permission));
        assert_eq!(events[1].msg.as_deref(), Some("confirm?"));
        assert_eq!(
            events[2].state,
            ProgramState::Clear,
            "ephemeral state is cleared automatically when the child exits"
        );
        Ok(())
    }

    #[tokio::test]
    async fn pty_watch_preserves_child_nonzero_exit_code() -> Result<()> {
        let code = run_pty_watch(
            "sh",
            &["-c".into(), "exit 7".into()],
            &std::env::temp_dir(),
            None,
            |_| async {},
        )
        .await?;
        assert_eq!(code, 7);
        Ok(())
    }
}
