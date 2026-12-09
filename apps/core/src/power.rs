//! Sleep-aware awake clock, wake detection, macOS full-wake gate, and idle-sleep assertion.
//!
//! `std::time::Instant` pauses during system sleep on macOS (`CLOCK_UPTIME_RAW`) and Linux
//! (`CLOCK_MONOTONIC`), whereas `SystemTime::now()` jumps forward across sleep. Comparing the two
//! detects sleep/wake transitions reliably so wall-clock deadlines stored in SQLite or memory can
//! be extended by the slept duration instead of firing false timeouts immediately after lid-open.
//!
//! On macOS, scheduled background runs additionally require:
//! 1. Post-wake settle cooldown (`WAKE_SETTLE`, skipped on fresh boot).
//! 2. Full user wake (`pmset -g systemstate` reporting `Graphics` capability) rather than Dark
//!    Wake / Power Nap, failing closed if the power state cannot be verified.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::{
    process::Child,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::broadcast;

/// How often the power monitor samples `(SystemTime, Instant)` to detect sleep/wake jumps.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum divergence between wall clock and monotonic clock that indicates system sleep.
pub const WAKE_GAP: Duration = Duration::from_secs(10);
/// On platforms where monotonic clock may advance during Modern Standby (e.g. Windows S0ix), a
/// single heartbeat tick longer than this threshold also indicates a standby pause.
pub const STANDBY_TICK_GAP: Duration = Duration::from_secs(60);
/// Cooldown after a detected sleep/wake transition before starting background scheduled runs.
pub const WAKE_SETTLE: Duration = Duration::from_secs(120);
/// Upper bound on any single sleep-delta extension applied to persisted deadlines (7 days).
pub const MAX_SLEEP_EXTENSION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Timeout for querying macOS `pmset -g systemstate`.
#[cfg(target_os = "macos")]
const PMSET_TIMEOUT: Duration = Duration::from_secs(2);

/// Notification emitted whenever the host wakes from sleep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeEvent {
    pub epoch: u64,
    pub sleep_ms: i64,
}

/// Whether the host is in a full user wake or a maintenance/dark wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeCapability {
    /// Interactive / full wake (or platform without dark-wake distinction).
    Full,
    /// Maintenance / Power Nap dark wake without display/graphics capability.
    Dark,
    /// Power state could not be determined; callers gate background work fail-closed.
    Unavailable,
}

#[derive(Debug)]
struct PowerState {
    wake_epoch: u64,
    last_wake: Option<Instant>,
    last_sleep_ms: i64,
    total_sleep_ms: i64,
    standby_offset_ms: u64,
    last_clocks: (SystemTime, Instant),
    active_holds: usize,
    caffeinate: Option<Child>,
    #[cfg(test)]
    capability_override: Option<WakeCapability>,
}

/// Process-wide sleep/wake tracker, awake clock, full-wake gate, and idle-sleep assertion holder.
pub struct PowerMonitor {
    boot_at: Instant,
    settle_window: Duration,
    state: Mutex<PowerState>,
    wake_tx: broadcast::Sender<WakeEvent>,
}

impl std::fmt::Debug for PowerMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.lock_state();
        f.debug_struct("PowerMonitor")
            .field("wake_epoch", &state.wake_epoch)
            .field("total_sleep_ms", &state.total_sleep_ms)
            .field("active_holds", &state.active_holds)
            .finish()
    }
}

impl Default for PowerMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerMonitor {
    pub fn new() -> Self {
        Self::with_settle_window(WAKE_SETTLE)
    }

    pub fn with_settle_window(settle_window: Duration) -> Self {
        let now_mono = Instant::now();
        let now_wall = SystemTime::now();
        let (wake_tx, _) = broadcast::channel(32);
        Self {
            boot_at: now_mono,
            settle_window,
            state: Mutex::new(PowerState {
                wake_epoch: 0,
                last_wake: None,
                last_sleep_ms: 0,
                total_sleep_ms: 0,
                standby_offset_ms: 0,
                last_clocks: (now_wall, now_mono),
                active_holds: 0,
                caffeinate: None,
                #[cfg(test)]
                capability_override: None,
            }),
            wake_tx,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PowerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Awake duration in milliseconds since this Node started, excluding detected sleep/standby.
    pub fn awake_ms(&self) -> u64 {
        let elapsed = self.boot_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let offset = self.lock_state().standby_offset_ms;
        elapsed.saturating_sub(offset)
    }

    /// Monotonically increasing count of detected sleep/wake transitions.
    pub fn wake_epoch(&self) -> u64 {
        self.lock_state().wake_epoch
    }

    /// Whether the host slept at least once after `epoch` was captured.
    pub fn slept_since(&self, epoch: u64) -> bool {
        self.wake_epoch() > epoch
    }

    /// Total accumulated sleep duration detected during this process lifetime.
    pub fn total_sleep_ms(&self) -> i64 {
        self.lock_state().total_sleep_ms
    }

    /// Subscribe to detected sleep/wake transitions.
    pub fn subscribe_wake(&self) -> broadcast::Receiver<WakeEvent> {
        self.wake_tx.subscribe()
    }

    /// Whether post-wake stabilization has finished. Fresh process boot is immediately settled.
    pub fn settled(&self) -> bool {
        self.settled_at(Instant::now())
    }

    fn settled_at(&self, now: Instant) -> bool {
        let state = self.lock_state();
        state
            .last_wake
            .is_none_or(|woke| now.saturating_duration_since(woke) >= self.settle_window)
    }

    /// Samples current clocks against the previous observation and records a wake event if the
    /// host slept between samples.
    pub fn sample_now(&self) -> Option<WakeEvent> {
        self.sample_clocks(SystemTime::now(), Instant::now())
    }

    pub fn sample_clocks(&self, now_wall: SystemTime, now_mono: Instant) -> Option<WakeEvent> {
        let mut state = self.lock_state();
        let (prev_wall, prev_mono) = state.last_clocks;
        state.last_clocks = (now_wall, now_mono);

        let wall_delta = now_wall.duration_since(prev_wall).unwrap_or_default();
        let mono_delta = now_mono.saturating_duration_since(prev_mono);
        let wall_excess = wall_delta.saturating_sub(mono_delta);

        let detected_sleep = if wall_excess > WAKE_GAP {
            Some((wall_excess, false))
        } else if cfg!(windows) && mono_delta > STANDBY_TICK_GAP {
            Some((mono_delta.saturating_sub(HEARTBEAT_INTERVAL), true))
        } else {
            None
        };

        let (sleep_duration, mono_advanced) = detected_sleep?;
        let sleep_ms = sleep_duration
            .as_millis()
            .min(MAX_SLEEP_EXTENSION_MS as u128) as i64;
        if sleep_ms <= 0 {
            return None;
        }
        if mono_advanced {
            state.standby_offset_ms = state.standby_offset_ms.saturating_add(sleep_ms as u64);
        }
        state.wake_epoch = state.wake_epoch.saturating_add(1);
        state.last_wake = Some(now_mono);
        state.last_sleep_ms = sleep_ms;
        state.total_sleep_ms = state.total_sleep_ms.saturating_add(sleep_ms);
        let event = WakeEvent {
            epoch: state.wake_epoch,
            sleep_ms,
        };
        drop(state);
        let _ = self.wake_tx.send(event);
        Some(event)
    }

    /// Checks whether the host is currently in a full user wake.
    pub async fn check_full_wake(&self) -> WakeCapability {
        #[cfg(test)]
        if let Some(override_cap) = self.lock_state().capability_override {
            return override_cap;
        }
        query_platform_wake_capability().await
    }

    /// Gate for background scheduled runs: requires wake stabilization plus full user wake.
    pub async fn can_start_scheduled_run(&self) -> Result<(), &'static str> {
        if !self.settled() {
            return Err("wake_settling");
        }
        match self.check_full_wake().await {
            WakeCapability::Full => Ok(()),
            WakeCapability::Dark => Err("dark_wake"),
            WakeCapability::Unavailable => Err("wake_state_unavailable"),
        }
    }

    /// Acquires an idle-sleep prevention guard for the duration of active background/local work.
    pub fn hold_awake(self: &Arc<Self>) -> AwakeGuard {
        let mut state = self.lock_state();
        state.active_holds = state.active_holds.saturating_add(1);
        if state.active_holds == 1 && state.caffeinate.is_none() {
            state.caffeinate = spawn_idle_sleep_assertion();
        }
        AwakeGuard {
            monitor: Arc::clone(self),
        }
    }

    fn release_awake(&self) {
        let mut child_to_stop = None;
        {
            let mut state = self.lock_state();
            state.active_holds = state.active_holds.saturating_sub(1);
            if state.active_holds == 0 {
                child_to_stop = state.caffeinate.take();
            }
        }
        stop_assertion_child(child_to_stop);
    }

    /// Releases any held OS idle-sleep assertion on shutdown.
    pub fn shutdown(&self) {
        let child = self.lock_state().caffeinate.take();
        stop_assertion_child(child);
    }

    #[cfg(test)]
    pub(crate) fn set_capability_override(&self, capability: Option<WakeCapability>) {
        self.lock_state().capability_override = capability;
    }

    #[cfg(test)]
    pub(crate) fn active_holds(&self) -> usize {
        self.lock_state().active_holds
    }
}

impl Drop for PowerMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// RAII handle holding an OS idle-sleep assertion while active local work or scheduled turns run.
pub struct AwakeGuard {
    monitor: Arc<PowerMonitor>,
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        self.monitor.release_awake();
    }
}

fn stop_assertion_child(child: Option<Child>) {
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn spawn_idle_sleep_assertion() -> Option<Child> {
    if cfg!(test) || std::env::var_os("VIBEFACE_DISABLE_CAFFEINATE").is_some() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        match Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => Some(child),
            Err(error) => {
                tracing::debug!(
                    event = "power.caffeinate_unavailable",
                    %error,
                    "could not start macOS idle sleep assertion"
                );
                None
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

async fn query_platform_wake_capability() -> WakeCapability {
    #[cfg(target_os = "macos")]
    {
        if cfg!(test) || std::env::var_os("VIBEFACE_DISABLE_PMSET").is_some() {
            return WakeCapability::Full;
        }
        let mut command = tokio::process::Command::new("/usr/bin/pmset");
        command
            .args(["-g", "systemstate"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(PMSET_TIMEOUT, command.output()).await {
            Ok(Ok(output)) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                parse_pmset_systemstate(&text)
            }
            Ok(Ok(output)) => {
                tracing::debug!(
                    event = "power.pmset_failed",
                    code = output.status.code(),
                    "pmset -g systemstate exited unsuccessfully"
                );
                WakeCapability::Unavailable
            }
            Ok(Err(error)) => {
                tracing::debug!(
                    event = "power.pmset_error",
                    %error,
                    "failed to spawn pmset -g systemstate"
                );
                WakeCapability::Unavailable
            }
            Err(_) => {
                tracing::debug!(
                    event = "power.pmset_timeout",
                    "pmset -g systemstate timed out"
                );
                WakeCapability::Unavailable
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        WakeCapability::Full
    }
}

/// Parses `pmset -g systemstate` output.
///
/// Full user wake exposes `Graphics` in `Current System Capabilities are: ...`.
/// Dark Wake / Power Nap omits `Graphics` (e.g. `CPU Disk Network`).
/// Missing or unparseable capability lines fail closed as `Unavailable`.
pub fn parse_pmset_systemstate(stdout: &str) -> WakeCapability {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Current System Capabilities are:") else {
            continue;
        };
        let tokens: Vec<&str> = rest
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return WakeCapability::Dark;
        }
        if tokens
            .iter()
            .any(|token| token.eq_ignore_ascii_case("Graphics"))
        {
            return WakeCapability::Full;
        }
        return WakeCapability::Dark;
    }
    WakeCapability::Unavailable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pmset_recognizes_full_dark_and_unavailable() {
        let full = "Current Power State: 3\nCurrent System Capabilities are: CPU Disk Network Graphics Audio\n";
        assert_eq!(parse_pmset_systemstate(full), WakeCapability::Full);

        let dark = "Current Power State: 2\nCurrent System Capabilities are: CPU Disk Network\n";
        assert_eq!(parse_pmset_systemstate(dark), WakeCapability::Dark);

        let empty_caps = "Current Power State: 1\nCurrent System Capabilities are:   \n";
        assert_eq!(parse_pmset_systemstate(empty_caps), WakeCapability::Dark);

        let malformed = "System-wide power settings:\n";
        assert_eq!(
            parse_pmset_systemstate(malformed),
            WakeCapability::Unavailable
        );
    }

    #[test]
    fn sample_clocks_detects_sleep_gap_and_enforces_settle_window() {
        let monitor = PowerMonitor::with_settle_window(Duration::from_secs(120));
        assert!(monitor.settled(), "fresh boot is immediately settled");
        assert_eq!(monitor.wake_epoch(), 0);

        let base_wall = SystemTime::now();
        let base_mono = Instant::now();
        monitor.lock_state().last_clocks = (base_wall, base_mono);

        // Normal 5s tick without sleep: no wake event.
        assert_eq!(
            monitor.sample_clocks(
                base_wall + Duration::from_secs(5),
                base_mono + Duration::from_secs(5),
            ),
            None
        );
        assert_eq!(monitor.wake_epoch(), 0);
        assert!(monitor.settled_at(base_mono + Duration::from_secs(5)));

        // Laptop slept for 10 minutes: wall jumped 605s while Instant only ticked 5s.
        let mut rx = monitor.subscribe_wake();
        let wake_mono = base_mono + Duration::from_secs(10);
        let event = monitor
            .sample_clocks(base_wall + Duration::from_secs(610), wake_mono)
            .expect("sleep jump must emit wake event");
        assert_eq!(event.epoch, 1);
        assert_eq!(event.sleep_ms, 600_000);
        assert_eq!(rx.try_recv().unwrap(), event);
        assert!(monitor.slept_since(0));
        assert!(!monitor.slept_since(1));
        assert_eq!(monitor.total_sleep_ms(), 600_000);

        // Immediately after wake: settling; after 120s awake: settled again.
        assert!(!monitor.settled_at(wake_mono + Duration::from_secs(30)));
        assert!(monitor.settled_at(wake_mono + Duration::from_secs(120)));
    }

    #[tokio::test]
    async fn scheduled_run_gate_blocks_dark_wake_and_settling() {
        let monitor = Arc::new(PowerMonitor::with_settle_window(Duration::from_secs(120)));
        monitor.set_capability_override(Some(WakeCapability::Dark));
        assert_eq!(monitor.can_start_scheduled_run().await, Err("dark_wake"));

        monitor.set_capability_override(Some(WakeCapability::Unavailable));
        assert_eq!(
            monitor.can_start_scheduled_run().await,
            Err("wake_state_unavailable")
        );

        monitor.set_capability_override(Some(WakeCapability::Full));
        assert_eq!(monitor.can_start_scheduled_run().await, Ok(()));

        // Trigger a wake event -> blocked while settling even under Full wake.
        let (prev_wall, prev_mono) = monitor.lock_state().last_clocks;
        let _ = monitor.sample_clocks(
            prev_wall + Duration::from_secs(120),
            prev_mono + Duration::from_secs(5),
        );
        assert_eq!(
            monitor.can_start_scheduled_run().await,
            Err("wake_settling")
        );
    }

    #[test]
    fn awake_guard_tracks_reference_count() {
        let monitor = Arc::new(PowerMonitor::new());
        assert_eq!(monitor.active_holds(), 0);
        let g1 = monitor.hold_awake();
        let g2 = monitor.hold_awake();
        assert_eq!(monitor.active_holds(), 2);
        drop(g1);
        assert_eq!(monitor.active_holds(), 1);
        drop(g2);
        assert_eq!(monitor.active_holds(), 0);
    }
}
