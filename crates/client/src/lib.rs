//! Native personal-network client. Network and durable writes run off the render thread.
mod api;
pub mod connection;
mod identity;
pub mod outbox;
mod presentation;
pub mod replay;
pub use api::*;
pub use connection::{Connection, Endpoint, ProbeOutcome, Refused};
pub use identity::{
    ClientKey, Directory, Enrollment, Entry, IdentityOperationState, IdentityPlan,
    IdentityPlanInfo, IdentityPlanKind, Progress, RecoveryOptions, RecoveryReview, Session,
    prepare_create, prepare_key_rotation, prepare_recovery, review_recovery,
};
pub use presentation::pending_input_label;
pub use vibeface_protocol::workspace as wire;

pub mod local;
pub use local::{LocalGrant, LocalTarget};

mod profile;
mod write_gate;

mod settings;

#[cfg(test)]
mod test_support;
pub use settings::{SettingsField, SettingsKind, SettingsReview};

pub use vibeface_protocol::history;

use std::time::Duration;

/// Reconnect schedule shared by native clients. The constants mirror
/// `packages/client/src/lib/reconnect.ts:35-46`.
pub fn reconnect_delay(attempt: u32, immediate: bool, jitter: f64) -> Duration {
    let exponent = attempt.saturating_sub(1).min(5);
    let base_ms = 500u64.saturating_mul(1u64 << exponent).min(10_000);
    let factor = if immediate {
        1.0
    } else {
        jitter.clamp(0.7, 1.3)
    };
    Duration::from_secs_f64((base_ms as f64 / 1000.0) * factor)
}

#[cfg(test)]
mod reconnect_delay_tests {
    use super::reconnect_delay;
    use std::time::Duration;

    #[test]
    fn follows_ts_schedule_and_caps() {
        assert_eq!(reconnect_delay(0, true, 1.3), Duration::from_millis(500));
        assert_eq!(reconnect_delay(1, true, 0.7), Duration::from_millis(500));
        assert_eq!(reconnect_delay(2, true, 0.7), Duration::from_secs(1));
        assert_eq!(reconnect_delay(6, true, 0.7), Duration::from_secs(10));
        assert_eq!(reconnect_delay(2, false, 1.3), Duration::from_millis(1300));
    }
}
