use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

/// Highest event sequence observed from each author.
pub type Vector = Map<String, Value>;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Replay {
    Events,
    Resync,
    None,
    Missing,
}

impl Replay {
    /// Unknown or missing values are treated as a resync for older Nodes.
    pub fn parse(value: &Value) -> Self {
        match value.as_str() {
            Some("events") => Self::Events,
            Some("none") => Self::None,
            Some("resync") => Self::Resync,
            _ => Self::Missing,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Notices {
    pub boot: String,
    pub n: u64,
}

fn safe_integer(value: &Value) -> Option<u64> {
    let n = value.as_u64()?;
    (n <= MAX_SAFE_INTEGER).then_some(n)
}

/// Whether `seen` contains an event absent from the Node's vector.
pub fn behind(seen: &Vector, vector: &Value) -> bool {
    let Some(have) = vector.as_object() else {
        return false;
    };
    seen.iter().any(|(author, seq)| {
        have.get(author)
            .and_then(safe_integer)
            .is_none_or(|remote| remote < safe_integer(seq).unwrap_or(0))
    })
}

fn absorb(seen: &mut Vector, vector: &Value) {
    let Some(vector) = vector.as_object() else {
        return;
    };
    for (author, seq) in vector {
        let Some(next) = safe_integer(seq) else {
            continue;
        };
        let current = seen.get(author).and_then(safe_integer).unwrap_or(0);
        if next > current {
            seen.insert(author.clone(), Value::from(next));
        }
    }
}

/// Apply the subscribe answer's vector unless events are being replayed.
pub fn settle(seen: &mut Vector, replay: Replay, vector: &Value) {
    if !matches!(replay, Replay::Events) {
        absorb(seen, vector);
    }
}

/// A push names the event it carries and advances the watermark monotonically.
pub fn absorb_push(seen: &mut Vector, payload: &Value) {
    let Some(payload) = payload.as_object() else {
        return;
    };
    let Some(author) = payload.get("author").and_then(Value::as_str) else {
        return;
    };
    let Some(seq) = payload.get("seq").and_then(safe_integer) else {
        return;
    };
    let current = seen.get(author).and_then(safe_integer).unwrap_or(0);
    if seq > current {
        seen.insert(author.to_owned(), Value::from(seq));
    }
}

/// The later notice count for one boot wins. A new boot replaces the held value.
pub fn note_notices(held: Option<&Notices>, value: &Value) -> Option<Notices> {
    let Some(object) = value.as_object() else {
        return held.cloned();
    };
    let Some(boot) = object.get("boot").and_then(Value::as_str) else {
        return held.cloned();
    };
    let Some(n) = object.get("n").and_then(safe_integer) else {
        return held.cloned();
    };
    match held {
        Some(previous) if previous.boot == boot && previous.n >= n => Some(previous.clone()),
        _ => Some(Notices {
            boot: boot.to_owned(),
            n,
        }),
    }
}

/// A catch-up check carries only the vector, so notices in flight do not force rereads.
pub fn catch_up_params(seen: &Vector) -> Value {
    json!({"vector": seen})
}

pub fn subscribe_params(seen: &Vector, notices: Option<&Notices>) -> Value {
    let mut params = Map::new();
    params.insert("vector".into(), Value::Object(seen.clone()));
    if let Some(notices) = notices {
        params.insert(
            "notices".into(),
            json!({"boot": notices.boot, "n": notices.n}),
        );
    }
    Value::Object(params)
}

/// Hold pushes until listeners are attached. Once the bounded backlog overflows,
/// one resync marker represents the whole omitted range.
pub fn hold(backlog: &mut Vec<Value>, event: Value, limit: usize) {
    if backlog.len() < limit {
        backlog.push(event);
    } else {
        backlog.clear();
        backlog.push(json!({"type":"resync"}));
    }
}

/// Whether a completed read can be retained for a replaying session of the same scope.
pub fn keeps_read(replay: Option<Replay>, previous_scope: Option<&str>, scope: &str) -> bool {
    matches!(replay, Some(Replay::Events | Replay::None))
        && previous_scope.is_some_and(|previous| previous == scope)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReadState {
    pub initial_read: bool,
    pub refreshing: bool,
    pub refresh_scheduled: bool,
    pub push_reads: usize,
}

pub fn read_finished(state: ReadState) -> bool {
    state.initial_read && !state.refreshing && !state.refresh_scheduled && state.push_reads == 0
}

/// State shared by reader generations that stay on one personal network.
#[derive(Debug, Default)]
pub(crate) struct ReplayState {
    state: Mutex<ReplaySnapshot>,
}

#[derive(Clone, Debug)]
pub(crate) struct ReplayAttempt {
    pub generation: u64,
    buffer: Arc<Mutex<PendingReplay>>,
}

#[derive(Debug, Default)]
struct PendingReplay {
    vector: Vector,
    notices: Option<Notices>,
    changed_boot: bool,
}

#[derive(Debug, Default)]
struct ReplaySnapshot {
    vector: Vector,
    notices: Option<Notices>,
    active: u64,
    reserved: u64,
    resync_pending: bool,
}

impl ReplayState {
    pub(crate) fn params(&self) -> Value {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        subscribe_params(&state.vector, state.notices.as_ref())
    }

    pub(crate) fn reserve(&self) -> ReplayAttempt {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.reserved = state.reserved.saturating_add(1);
        ReplayAttempt {
            generation: state.reserved,
            buffer: Arc::default(),
        }
    }

    pub(crate) fn push(&self, attempt: &ReplayAttempt, payload: &Value) {
        let payload = payload.get("payload").unwrap_or(payload);
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.active == attempt.generation {
            absorb_push(&mut state.vector, payload);
            state.notices = note_notices(
                state.notices.as_ref(),
                payload.get("notices").unwrap_or(&Value::Null),
            );
        } else if state.reserved == attempt.generation {
            let mut pending = attempt
                .buffer
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            absorb_push(&mut pending.vector, payload);
            if let Some(notice) = payload.get("notices") {
                let previous = pending.notices.as_ref();
                let next = note_notices(previous, notice);
                pending.changed_boot |= previous
                    .zip(next.as_ref())
                    .is_some_and(|(a, b)| a.boot != b.boot);
                pending.notices = next;
            }
        }
    }

    pub(crate) fn commit(&self, attempt: &ReplayAttempt, replay: Replay, answer: &Value) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.reserved != attempt.generation {
            return false;
        }
        state.active = attempt.generation;
        settle(&mut state.vector, replay, &answer["vector"]);
        state.notices = note_notices(state.notices.as_ref(), &answer["notices"]);
        // A Node without replay metadata gets a client-side resync; an explicit `resync`
        // arrives as the Node's own push, so only the missing case raises the flag. Any
        // committed answer replaces a flag left by an earlier, superseded attempt.
        state.resync_pending = matches!(replay, Replay::Missing);
        let pending = std::mem::take(
            &mut *attempt
                .buffer
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        absorb(&mut state.vector, &Value::Object(pending.vector));
        if let Some(mut notice) = pending.notices {
            // A different boot in the middle resets even a matching answer's high count.
            if !pending.changed_boot
                && let Some(held) = &state.notices
                && held.boot == notice.boot
            {
                notice.n = notice.n.max(held.n);
            }
            state.notices = Some(notice);
        }
        true
    }

    pub(crate) fn take_resync(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let pending = state.resync_pending;
        state.resync_pending = false;
        pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_moves_vector_forward_and_never_back() {
        let mut seen = serde_json::from_value(json!({"a": 3})).unwrap();
        absorb_push(&mut seen, &json!({"type":"records","author":"a","seq":5}));
        absorb_push(&mut seen, &json!({"type":"records","author":"b","seq":1}));
        absorb_push(&mut seen, &json!({"type":"records","author":"a","seq":4}));
        absorb_push(&mut seen, &json!({"type":"records"}));
        absorb_push(&mut seen, &json!({"author":"c","seq":"2"}));
        assert_eq!(seen, serde_json::from_value(json!({"a":5,"b":1})).unwrap());
        assert!(behind(&seen, &json!({"a":4,"b":1})));
        assert!(!behind(&seen, &json!({"a":5,"b":1})));
    }

    #[test]
    fn replay_settlement_and_notice_merging_match_ts() {
        assert!(keeps_read(Some(Replay::Events), Some("scope"), "scope"));
        assert!(keeps_read(Some(Replay::None), Some("scope"), "scope"));
        assert!(!keeps_read(Some(Replay::Resync), Some("scope"), "scope"));
        assert!(!keeps_read(None, Some("scope"), "scope"));
        assert!(!keeps_read(Some(Replay::Events), None, "scope"));
        assert!(!keeps_read(
            Some(Replay::Events),
            Some("scope"),
            "other entry"
        ));

        let mut seen = serde_json::from_value(json!({"a":3})).unwrap();
        settle(&mut seen, Replay::Events, &json!({"a":6}));
        assert_eq!(seen, serde_json::from_value(json!({"a":3})).unwrap());
        absorb_push(&mut seen, &json!({"author":"a","seq":4}));
        settle(&mut seen, Replay::Resync, &json!({"a":6}));
        settle(&mut seen, Replay::None, &json!({"a":6,"b":1}));
        assert_eq!(seen, serde_json::from_value(json!({"a":6,"b":1})).unwrap());

        let mut held = note_notices(None, &json!({"boot":"x","n":2}));
        held = note_notices(held.as_ref(), &json!({"boot":"x","n":1}));
        assert_eq!(
            held,
            Some(Notices {
                boot: "x".into(),
                n: 2
            })
        );
        held = note_notices(held.as_ref(), &json!({"boot":"y","n":0}));
        assert_eq!(
            held,
            Some(Notices {
                boot: "y".into(),
                n: 0
            })
        );
        assert_eq!(
            note_notices(held.as_ref(), &json!({"boot":"y","n":"3"})),
            held
        );
        assert_eq!(note_notices(held.as_ref(), &Value::Null), held);
    }

    #[test]
    fn catch_up_params_copies_vector_and_subscribe_omits_empty_notices() {
        let mut seen = serde_json::from_value(json!({"a":3})).unwrap();
        let params = catch_up_params(&seen);
        seen.insert("a".into(), Value::from(4));
        assert_eq!(params, json!({"vector":{"a":3}}));
        assert_eq!(subscribe_params(&seen, None), json!({"vector":{"a":4}}));
        assert_eq!(
            subscribe_params(
                &seen,
                Some(&Notices {
                    boot: "x".into(),
                    n: 1
                })
            ),
            json!({"vector":{"a":4},"notices":{"boot":"x","n":1}})
        );
    }

    #[test]
    fn read_finished_requires_all_read_work_done() {
        let done = ReadState {
            initial_read: true,
            ..ReadState::default()
        };
        assert!(read_finished(done));
        assert!(!read_finished(ReadState {
            initial_read: false,
            ..done
        }));
        assert!(!read_finished(ReadState {
            refreshing: true,
            ..done
        }));
        assert!(!read_finished(ReadState {
            refresh_scheduled: true,
            ..done
        }));
        assert!(!read_finished(ReadState {
            push_reads: 1,
            ..done
        }));
    }

    #[test]
    fn hold_overflow_replaces_backlog_with_one_resync_marker() {
        let mut backlog = Vec::new();
        hold(&mut backlog, json!({"type":"invalidate"}), 2);
        hold(&mut backlog, json!({"type":"changed","id":1}), 2);
        assert_eq!(backlog.len(), 2);
        hold(&mut backlog, json!({"type":"changed","id":2}), 2);
        assert_eq!(backlog, vec![json!({"type":"resync"})]);
    }

    #[test]
    fn only_a_missing_replay_requests_a_client_resync_and_later_commits_clear_it() {
        let state = ReplayState::default();
        let legacy = state.reserve();
        assert!(state.commit(&legacy, Replay::Missing, &json!({"vector":{}})));
        let resumed = state.reserve();
        assert!(state.commit(&resumed, Replay::Events, &json!({"vector":{}})));
        assert!(
            !state.take_resync(),
            "a later events answer replaces the stale flag"
        );
        let explicit = state.reserve();
        assert!(state.commit(&explicit, Replay::Resync, &json!({"vector":{}})));
        assert!(
            !state.take_resync(),
            "an explicit resync arrives as the Node's own push"
        );
        let missing = state.reserve();
        assert!(state.commit(&missing, Replay::Missing, &json!({"vector":{}})));
        assert!(state.take_resync());
    }

    #[test]
    fn stale_generation_cannot_advance_vector_or_notices() {
        let state = ReplayState::default();
        let old = state.reserve();
        let new = state.reserve();
        state.push(
            &old,
            &json!({"payload":{"author":"a","seq":9,"notices":{"boot":"old","n":9}}}),
        );
        assert!(state.commit(&new, Replay::None, &json!({"vector":{}})));
        state.push(
            &new,
            &json!({"payload":{"author":"a","seq":2,"notices":{"boot":"new","n":2}}}),
        );
        assert_eq!(
            state.params(),
            json!({"vector":{"a":2},"notices":{"boot":"new","n":2}})
        );
    }

    #[test]
    fn latest_reservation_wins_and_precommit_pushes_are_absorbed_in_order() {
        let state = ReplayState::default();
        let first = state.reserve();
        let second = state.reserve();
        state.push(&second, &json!({"author":"a","seq":1}));
        state.push(&second, &json!({"author":"a","seq":3}));
        assert!(!state.commit(&first, Replay::None, &json!({"vector":{"a":9}})));
        assert!(state.commit(&second, Replay::None, &json!({"vector":{"a":2}})));
        assert_eq!(state.params(), json!({"vector":{"a":3}}));
    }

    #[test]
    fn pending_pushes_keep_only_watermarks_and_preserve_boot_changes() {
        for boots in [["a", "a", "a"], ["a", "b", "a"], ["b", "b", "b"]] {
            let state = ReplayState::default();
            let attempt = state.reserve();
            let answer = json!({"vector":{"a":4}, "notices":{"boot":"a","n":99}});
            let mut expected = note_notices(None, &answer["notices"]);
            let mut push = json!({"author":"a","seq":5,"body":"p".repeat(8192)});
            for _ in 0..10000 {
                state.push(&attempt, &push);
            }
            for (boot, n) in boots.into_iter().zip([7, 3, 2]) {
                push["notices"] = json!({"boot":boot,"n":n});
                expected = note_notices(expected.as_ref(), &push["notices"]);
                state.push(&attempt, &push);
            }
            assert_eq!(attempt.buffer.lock().unwrap().vector.len(), 1);
            assert!(state.commit(&attempt, Replay::None, &answer));
            assert!(attempt.buffer.lock().unwrap().vector.is_empty());
            assert_eq!(
                state.params(),
                subscribe_params(
                    &serde_json::from_value(json!({"a":5})).unwrap(),
                    expected.as_ref()
                )
            );
        }
    }
}
