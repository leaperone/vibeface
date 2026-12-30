//! Process-level self-healing watchdog and circuit breakers for `vibeface-core`.
//!
//! Runs on a dedicated OS thread (`"node-watchdog"`) rather than on the Tokio runtime so a wedged
//! async actor or thread-pool deadlock cannot starve the watchdog. It enforces:
//!
//! 1. **Resident memory guardrail (RSS / `phys_footprint`)**: warns on high memory and exits with
//!    `MEMORY_GUARD_EXIT_CODE` (`75`, `EX_TEMPFAIL`) after sustained limit breach or immediate
//!    emergency ceiling breach so `launchd` / `systemd` restarts the Node cleanly.
//! 2. **Tokio runtime liveness probe**: schedules a trivial task on the Tokio handle every tick;
//!    if the runtime fails to execute it within `stall_timeout_secs`, exits for restart.
//! 3. **Panic storm & critical-loop crash-loop circuit breakers**: when armed by the live Node
//!    process, exits for a clean restart if cascading panics (e.g., poisoned mutex) or repeated
//!    critical-loop crashes indicate an unrecoverable process state.

use std::{
    collections::VecDeque,
    io::Write as _,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

const MIB: u64 = 1024 * 1024;
/// Default warning threshold in MiB.
pub const DEFAULT_WARN_MIB: u64 = 1024;
/// Default sustained hard restart threshold in MiB.
pub const DEFAULT_LIMIT_MIB: u64 = 2048;
/// Immediate restart ceiling as a multiple of the sustained limit (default: 4 GiB).
const EMERGENCY_MULTIPLIER: u64 = 2;
/// Default Tokio runtime stall timeout in seconds (`0` disables).
pub const DEFAULT_STALL_TIMEOUT_SECS: u64 = 30;
/// How often the watchdog samples resident memory and checks Tokio runtime liveness.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// Consecutive samples above the hard limit required before exiting (15 seconds at 5s interval).
const BREACHES_BEFORE_EXIT: u32 = 3;
/// Minimum interval between `node.memory_high` warning log records.
const WARN_COOLDOWN: Duration = Duration::from_secs(60);
/// Sliding window and threshold for the global panic storm circuit breaker.
const PANIC_STORM_WINDOW: Duration = Duration::from_secs(60);
const PANIC_STORM_THRESHOLD: usize = 16;
/// Non-zero exit code (`EX_TEMPFAIL`) so `systemd` (`Restart=on-failure`) and `launchd`
/// (`KeepAlive`) restart the service cleanly without generating a multi-GB crash dump.
pub const MEMORY_GUARD_EXIT_CODE: i32 = 75;

const ENV_LIMIT_MIB: &str = "VIBEFACE_MEMORY_LIMIT_MIB";
const ENV_WARN_MIB: &str = "VIBEFACE_MEMORY_WARN_MIB";
const ENV_STALL_TIMEOUT_SECS: &str = "VIBEFACE_STALL_TIMEOUT_SECS";

static WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);
static TOTAL_PANICS: AtomicU64 = AtomicU64::new(0);
static PANIC_WINDOW: OnceLock<Mutex<PanicWindow>> = OnceLock::new();

/// Current resident memory footprint of this process in bytes, when supported by the OS.
pub fn current_rss_bytes() -> Option<u64> {
    vibeface_bridge::platform::memory::resident_bytes()
}

/// Configured sustained memory limit in MiB (`0` means disabled).
pub fn configured_limit_mib() -> u64 {
    GuardConfig::from_env().limit_mib
}

/// Configured Tokio runtime stall timeout in seconds (`0` means disabled).
pub fn configured_stall_timeout_secs() -> u64 {
    GuardConfig::from_env().stall_timeout_secs
}

/// Total number of panics observed by the global panic hook in this process.
pub fn observed_panic_count() -> u64 {
    TOTAL_PANICS.load(Ordering::Relaxed)
}

/// Records a panic from the global panic hook and triggers an immediate restart if a panic storm
/// is detected while the live Node watchdog is armed.
pub(crate) fn note_panic() {
    TOTAL_PANICS.fetch_add(1, Ordering::Relaxed);
    let storm = {
        let window = PANIC_WINDOW.get_or_init(|| {
            Mutex::new(PanicWindow::new(PANIC_STORM_WINDOW, PANIC_STORM_THRESHOLD))
        });
        let mut guard = window
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.record(Instant::now())
    };
    if storm && WATCHDOG_ARMED.load(Ordering::Acquire) {
        trigger_process_restart(
            "node.panic_storm",
            &format!(
                "observed >= {PANIC_STORM_THRESHOLD} panics within {}s; exiting for automatic restart",
                PANIC_STORM_WINDOW.as_secs()
            ),
        );
    }
}

/// Triggers a clean non-zero process exit (`MEMORY_GUARD_EXIT_CODE`) when the live Node watchdog
/// is armed so the OS service manager restarts the Node. No-op when unarmed (e.g. unit tests).
pub(crate) fn trigger_process_restart(event: &'static str, detail: &str) {
    if !WATCHDOG_ARMED.load(Ordering::Acquire) {
        return;
    }
    tracing::error!(
        event,
        exit_code = MEMORY_GUARD_EXIT_CODE,
        detail,
        "Node stability guardrail triggered; exiting for automatic restart"
    );
    crate::logging::flush();
    let _ = writeln!(
        std::io::stderr(),
        "vibeface-core: {event}: {detail} (exit {MEMORY_GUARD_EXIT_CODE})"
    );
    std::process::exit(MEMORY_GUARD_EXIT_CODE);
}

#[derive(Debug)]
struct PanicWindow {
    window: Duration,
    threshold: usize,
    timestamps: VecDeque<Instant>,
}

impl PanicWindow {
    fn new(window: Duration, threshold: usize) -> Self {
        Self {
            window,
            threshold,
            timestamps: VecDeque::with_capacity(threshold),
        }
    }

    fn record(&mut self, now: Instant) -> bool {
        while let Some(&oldest) = self.timestamps.front() {
            if now.saturating_duration_since(oldest) > self.window {
                self.timestamps.pop_front();
            } else {
                break;
            }
        }
        self.timestamps.push_back(now);
        self.timestamps.len() >= self.threshold
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GuardConfig {
    warn_mib: u64,
    limit_mib: u64,
    stall_timeout_secs: u64,
    breaches_before_exit: u32,
    warn_cooldown: Duration,
}

impl GuardConfig {
    fn from_env() -> Self {
        let limit_mib = parse_env_u64(ENV_LIMIT_MIB).unwrap_or(DEFAULT_LIMIT_MIB);
        let default_warn = if limit_mib == 0 {
            0
        } else {
            DEFAULT_WARN_MIB.min(limit_mib / 2).max(1)
        };
        let warn_mib = parse_env_u64(ENV_WARN_MIB).unwrap_or(default_warn);
        let stall_timeout_secs =
            parse_env_u64(ENV_STALL_TIMEOUT_SECS).unwrap_or(DEFAULT_STALL_TIMEOUT_SECS);
        Self {
            warn_mib,
            limit_mib,
            stall_timeout_secs,
            breaches_before_exit: BREACHES_BEFORE_EXIT,
            warn_cooldown: WARN_COOLDOWN,
        }
    }

    fn warn_bytes(self) -> Option<u64> {
        (self.warn_mib > 0).then(|| self.warn_mib.saturating_mul(MIB))
    }

    fn limit_bytes(self) -> Option<u64> {
        (self.limit_mib > 0).then(|| self.limit_mib.saturating_mul(MIB))
    }

    fn emergency_bytes(self) -> Option<u64> {
        self.limit_bytes()
            .map(|limit| limit.saturating_mul(EMERGENCY_MULTIPLIER))
    }

    fn stall_timeout(self) -> Option<Duration> {
        (self.stall_timeout_secs > 0).then(|| Duration::from_secs(self.stall_timeout_secs))
    }
}

fn parse_env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardDecision {
    Ok,
    Warn,
    Exit {
        emergency: bool,
        consecutive_breaches: u32,
    },
}

#[derive(Debug)]
struct GuardState {
    config: GuardConfig,
    consecutive_breaches: u32,
    last_warn: Option<Instant>,
}

impl GuardState {
    fn new(config: GuardConfig) -> Self {
        Self {
            config,
            consecutive_breaches: 0,
            last_warn: None,
        }
    }

    fn observe(&mut self, rss_bytes: u64, now: Instant) -> GuardDecision {
        if let Some(emergency) = self.config.emergency_bytes()
            && rss_bytes >= emergency
        {
            self.consecutive_breaches = self.consecutive_breaches.saturating_add(1);
            return GuardDecision::Exit {
                emergency: true,
                consecutive_breaches: self.consecutive_breaches,
            };
        }

        if let Some(limit) = self.config.limit_bytes() {
            if rss_bytes >= limit {
                self.consecutive_breaches = self.consecutive_breaches.saturating_add(1);
                if self.consecutive_breaches >= self.config.breaches_before_exit {
                    return GuardDecision::Exit {
                        emergency: false,
                        consecutive_breaches: self.consecutive_breaches,
                    };
                }
            } else {
                self.consecutive_breaches = 0;
            }
        }

        if let Some(warn) = self.config.warn_bytes()
            && rss_bytes >= warn
        {
            let should_warn = self.last_warn.is_none_or(|prev| {
                now.saturating_duration_since(prev) >= self.config.warn_cooldown
            });
            if should_warn {
                self.last_warn = Some(now);
                return GuardDecision::Warn;
            }
        }

        GuardDecision::Ok
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StallAction {
    SendProbe(u64),
    Waiting,
    Stalled(Duration),
}

#[derive(Debug)]
struct StallTracker {
    timeout: Duration,
    sent_seq: u64,
    pending_since: Option<Instant>,
}

impl StallTracker {
    fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            sent_seq: 0,
            pending_since: None,
        }
    }

    fn tick(&mut self, acked_seq: u64, now: Instant) -> StallAction {
        if acked_seq >= self.sent_seq {
            self.sent_seq = self.sent_seq.saturating_add(1);
            self.pending_since = Some(now);
            return StallAction::SendProbe(self.sent_seq);
        }
        let elapsed = self
            .pending_since
            .map(|since| now.saturating_duration_since(since))
            .unwrap_or_default();
        if elapsed >= self.timeout {
            StallAction::Stalled(elapsed)
        } else {
            StallAction::Waiting
        }
    }
}

/// Handle owning the dedicated watchdog OS thread. Dropping it disarms the circuit breakers and
/// stops/joins the watchdog thread cleanly.
pub struct MemoryGuard {
    stop_tx: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl MemoryGuard {
    /// Starts the dedicated OS watchdog thread and arms the process stability circuit breakers.
    pub fn start(runtime: tokio::runtime::Handle) -> Self {
        WATCHDOG_ARMED.store(true, Ordering::Release);
        let config = GuardConfig::from_env();
        if config.limit_mib == 0 && config.warn_mib == 0 && config.stall_timeout_secs == 0 {
            return Self {
                stop_tx: None,
                handle: None,
            };
        }
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let handle = std::thread::Builder::new()
            .name("node-watchdog".into())
            .spawn(move || run_loop(config, runtime, stop_rx))
            .ok();
        Self {
            stop_tx: Some(stop_tx),
            handle,
        }
    }
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        WATCHDOG_ARMED.store(false, Ordering::Release);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_loop(config: GuardConfig, runtime: tokio::runtime::Handle, stop_rx: mpsc::Receiver<()>) {
    let mut mem_state = GuardState::new(config);
    let mut stall_tracker = config.stall_timeout().map(StallTracker::new);
    let acked_seq = Arc::new(AtomicU64::new(0));

    loop {
        match stop_rx.recv_timeout(CHECK_INTERVAL) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();

        if let Some(rss_bytes) = current_rss_bytes() {
            let rss_mib = rss_bytes / MIB;
            match mem_state.observe(rss_bytes, now) {
                GuardDecision::Ok => {}
                GuardDecision::Warn => {
                    tracing::warn!(
                        event = "node.memory_high",
                        rss_bytes,
                        rss_mib,
                        warn_mib = config.warn_mib,
                        limit_mib = config.limit_mib,
                        "Node resident memory is high"
                    );
                }
                GuardDecision::Exit {
                    emergency,
                    consecutive_breaches,
                } => {
                    tracing::error!(
                        event = "node.memory_limit_exceeded",
                        rss_bytes,
                        rss_mib,
                        limit_mib = config.limit_mib,
                        consecutive_breaches,
                        emergency,
                        exit_code = MEMORY_GUARD_EXIT_CODE,
                        "Node resident memory exceeded guardrail; exiting for automatic restart"
                    );
                    crate::logging::flush();
                    let _ = writeln!(
                        std::io::stderr(),
                        "vibeface-core: resident memory ({rss_mib} MiB) exceeded guardrail ({} MiB, emergency={emergency}); exiting ({MEMORY_GUARD_EXIT_CODE}) for automatic restart",
                        config.limit_mib
                    );
                    std::process::exit(MEMORY_GUARD_EXIT_CODE);
                }
            }
        }

        if let Some(tracker) = &mut stall_tracker {
            let acked = acked_seq.load(Ordering::Acquire);
            match tracker.tick(acked, now) {
                StallAction::SendProbe(seq) => {
                    let acked_clone = acked_seq.clone();
                    runtime.spawn(async move {
                        acked_clone.store(seq, Ordering::Release);
                    });
                }
                StallAction::Waiting => {}
                StallAction::Stalled(elapsed) => {
                    let stalled_secs = elapsed.as_secs();
                    tracing::error!(
                        event = "node.runtime_stalled",
                        stalled_secs,
                        stall_timeout_secs = config.stall_timeout_secs,
                        exit_code = MEMORY_GUARD_EXIT_CODE,
                        "Tokio runtime failed liveness probe; exiting for automatic restart"
                    );
                    crate::logging::flush();
                    let _ = writeln!(
                        std::io::stderr(),
                        "vibeface-core: Tokio runtime stalled for {stalled_secs}s (limit {}s); exiting ({MEMORY_GUARD_EXIT_CODE}) for automatic restart",
                        config.stall_timeout_secs
                    );
                    std::process::exit(MEMORY_GUARD_EXIT_CODE);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> GuardConfig {
        GuardConfig {
            warn_mib: 1024,
            limit_mib: 2048,
            stall_timeout_secs: 30,
            breaches_before_exit: 3,
            warn_cooldown: Duration::from_secs(60),
        }
    }

    #[test]
    fn brief_spike_does_not_exit_and_resets_counter() {
        let mut state = GuardState::new(test_config());
        let t0 = Instant::now();

        assert_eq!(state.observe(512 * MIB, t0), GuardDecision::Ok);
        assert_eq!(
            state.observe(2100 * MIB, t0 + Duration::from_secs(5)),
            GuardDecision::Warn
        );
        assert_eq!(
            state.observe(2200 * MIB, t0 + Duration::from_secs(10)),
            GuardDecision::Ok
        );
        // Drops back below limit before 3rd consecutive breach.
        assert_eq!(
            state.observe(900 * MIB, t0 + Duration::from_secs(15)),
            GuardDecision::Ok
        );
        assert_eq!(state.consecutive_breaches, 0);
        // Needs a fresh 3 consecutive samples to trigger exit.
        assert_eq!(
            state.observe(2100 * MIB, t0 + Duration::from_secs(20)),
            GuardDecision::Ok
        );
        assert_eq!(
            state.observe(2100 * MIB, t0 + Duration::from_secs(25)),
            GuardDecision::Ok
        );
        assert_eq!(
            state.observe(2100 * MIB, t0 + Duration::from_secs(30)),
            GuardDecision::Exit {
                emergency: false,
                consecutive_breaches: 3
            }
        );
    }

    #[test]
    fn emergency_ceiling_exits_immediately() {
        let mut state = GuardState::new(test_config());
        let t0 = Instant::now();
        assert_eq!(
            state.observe(4096 * MIB, t0),
            GuardDecision::Exit {
                emergency: true,
                consecutive_breaches: 1
            }
        );
    }

    #[test]
    fn warning_respects_cooldown() {
        let mut state = GuardState::new(test_config());
        let t0 = Instant::now();
        assert_eq!(state.observe(1200 * MIB, t0), GuardDecision::Warn);
        assert_eq!(
            state.observe(1200 * MIB, t0 + Duration::from_secs(30)),
            GuardDecision::Ok
        );
        assert_eq!(
            state.observe(1200 * MIB, t0 + Duration::from_secs(60)),
            GuardDecision::Warn
        );
    }

    #[test]
    fn disabled_config_never_warns_or_exits() {
        let mut state = GuardState::new(GuardConfig {
            warn_mib: 0,
            limit_mib: 0,
            stall_timeout_secs: 0,
            breaches_before_exit: 3,
            warn_cooldown: Duration::from_secs(60),
        });
        let t0 = Instant::now();
        for i in 0..5 {
            assert_eq!(
                state.observe(64 * 1024 * MIB, t0 + Duration::from_secs(i * 5)),
                GuardDecision::Ok
            );
        }
    }

    #[test]
    fn stall_tracker_detects_unresponsive_runtime_and_recovers_on_ack() {
        let mut tracker = StallTracker::new(Duration::from_secs(30));
        let t0 = Instant::now();

        assert_eq!(tracker.tick(0, t0), StallAction::SendProbe(1));
        // Ack arrives before next tick: sends probe 2.
        assert_eq!(
            tracker.tick(1, t0 + Duration::from_secs(5)),
            StallAction::SendProbe(2)
        );
        // Probe 2 is never acked: waits until 30s elapsed, then reports stalled.
        assert_eq!(
            tracker.tick(1, t0 + Duration::from_secs(20)),
            StallAction::Waiting
        );
        assert_eq!(
            tracker.tick(1, t0 + Duration::from_secs(35)),
            StallAction::Stalled(Duration::from_secs(30))
        );
    }

    #[test]
    fn panic_window_triggers_on_burst_and_expires_old_entries() {
        let mut window = PanicWindow::new(Duration::from_secs(60), 3);
        let t0 = Instant::now();
        assert!(!window.record(t0));
        assert!(!window.record(t0 + Duration::from_secs(10)));
        // After 61s the first timestamp expires, so a 3rd panic does not trip the burst limit.
        assert!(!window.record(t0 + Duration::from_secs(61)));
        // A 4th panic within 60s of the 2nd and 3rd trips the storm breaker.
        assert!(window.record(t0 + Duration::from_secs(62)));
    }
}
