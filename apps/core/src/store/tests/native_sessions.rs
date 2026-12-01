use super::super::test_support::{
    Net, answer_signature, bot_conversation, listed, net, owner, prompt_data, question, say, store,
    work_spec,
};
use super::super::*;
use crate::providers::Provider;
use crate::scheduling::{
    ClaimedJob, JobOutcome, SessionConfig, SessionInvalidation, SessionKey, SessionScope, Shown,
};
use serde_json::json;

fn config(provider: Provider, revision: &str) -> SessionConfig {
    SessionConfig {
        stable_fingerprint: format!("stable-{revision}"),
        runtime_fingerprint: format!("runtime-{revision}"),
        provider,
    }
}

fn claim(
    store: &mut Store,
    net: &Net,
    config: &SessionConfig,
    message: &str,
) -> Result<ClaimedJob> {
    say(store, net, message, true)?;
    store
        .claim_next_in_session(
            &net.a,
            &net.network,
            &SessionKey {
                conversation_id: "c".into(),
                scope: SessionScope::Main,
            },
            "boot",
            config,
            &crate::config::SchedulingLimits::default(),
        )?
        .context("claimed turn")
}

/// The claimed turn runs on `native` and completes with the reply `reply to <message>`.
fn complete(store: &mut Store, net: &Net, claimed: &ClaimedJob, native: &str) -> Result<()> {
    let trigger = &claimed.job.trigger;
    let attempt = claimed.job.state.attempt().context("attempt")?.id.clone();
    store.mark_started("c", trigger, &attempt)?;
    store.save_scheduler_native_id(
        "c",
        trigger,
        &attempt,
        native,
        &format!("token-{native}"),
        false,
    )?;
    let shown = Shown {
        bot: Some(format!("bot-{native}")),
        session_generation: claimed.session_generation,
        ..claimed.shown.clone()
    };
    store.record_manager_turn(&attempt, "fixture", native, Some("turn"), &shown)?;
    store.finish_job(
        &net.a,
        &net.network,
        "c",
        trigger,
        &attempt,
        JobOutcome::Completed,
        &format!("reply to {}", claimed.job.reply_to),
        5,
    )?;
    Ok(())
}

fn turn(
    store: &mut Store,
    net: &Net,
    config: &SessionConfig,
    message: &str,
    native: &str,
) -> Result<ClaimedJob> {
    let claimed = claim(store, net, config, message)?;
    complete(store, net, &claimed, native)?;
    Ok(claimed)
}

fn parked(store: &Store) -> Result<Vec<(String, String)>> {
    let mut statement = store.connection.prepare(
        "SELECT provider,native_id FROM scheduler_native_sessions WHERE conversation_id='c' ORDER BY provider",
    )?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The conversation messages the claimed turn's prompt carries, as the scheduler compiles it.
fn messages(store: &Store, net: &Net, claimed: &ClaimedJob) -> Result<Vec<Value>> {
    let local = net.a.device_id()?;
    let mut history = store.turn_history(
        &net.network,
        "c",
        &claimed.job,
        claimed
            .covers
            .as_ref()
            .map(|covers| (covers, local.as_str())),
    )?;
    history.parked_at = claimed.parked_at.clone();
    let (prompt, _) = crate::scheduler::materialize(
        &history,
        &claimed.job,
        &[],
        &[],
        json!({}),
        None,
        &[],
        Some(&claimed.shown),
    )?;
    Ok(listed(
        &prompt_data(&prompt)?,
        "/conversation/messages",
        "text",
    ))
}

#[test]
fn a_provider_that_comes_back_resumes_its_parked_session_from_its_own_cursor() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (codex, opencode) = (
        config(Provider::Codex, "a"),
        config(Provider::Opencode, "b"),
    );
    let first = turn(&mut store, &net, &codex, "m1", "thread-a")?;

    let away = turn(&mut store, &net, &opencode, "m2", "ses-b")?;
    assert_eq!(
        away.invalidation.as_ref().context("invalidation")?.reason,
        "provider_changed"
    );
    assert!(away.previous_native_id.is_none() && away.covers.is_none());
    assert_eq!(parked(&store)?, [("codex".into(), "thread-a".into())]);
    assert_eq!(
        store.native_thread_conversation("thread-a")?.as_deref(),
        Some("c"),
        "a parked thread is still the bot's own"
    );

    let back = claim(&mut store, &net, &codex, "m3")?;
    assert_eq!(back.previous_native_id.as_deref(), Some("thread-a"));
    assert_eq!(back.previous_token.as_deref(), Some("token-thread-a"));
    assert_eq!(back.covers.as_ref(), Some(&first.job.basis));
    assert_eq!(back.shown.bot.as_deref(), Some("bot-thread-a"));
    assert_eq!(back.parked_at.as_ref(), Some(&away.job.basis));
    let invalidation = back.invalidation.as_ref().context("invalidation")?;
    assert_eq!(invalidation.reason, "provider_changed");
    assert_eq!(invalidation.source_provider, Some(Provider::Opencode));
    assert_eq!(back.session_generation, away.session_generation + 1);
    assert_eq!(parked(&store)?, [("opencode".into(), "ses-b".into())]);
    assert_eq!(
        messages(&store, &net, &back)?,
        [json!("m2"), json!("reply to m2")],
        "the thread holds m1 and its own reply; m3 is the trigger"
    );

    complete(&mut store, &net, &back, "thread-a")?;
    let next = claim(&mut store, &net, &codex, "m4")?;
    assert!(next.invalidation.is_none() && next.parked_at.is_none());
    assert_eq!(next.previous_native_id.as_deref(), Some("thread-a"));
    assert_eq!(next.covers.as_ref(), Some(&back.job.basis));
    assert_eq!(messages(&store, &net, &next)?, Vec::<Value>::new());
    Ok(())
}

#[test]
fn a_parked_session_that_did_not_catch_up_keeps_what_it_missed() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (codex, opencode) = (
        config(Provider::Codex, "a"),
        config(Provider::Opencode, "b"),
    );
    turn(&mut store, &net, &codex, "m1", "thread-a")?;
    let away = turn(&mut store, &net, &opencode, "m2", "ses-b")?;
    // The thread comes back for m3, but its turn fails before Codex takes the prompt.
    let failed = claim(&mut store, &net, &codex, "m3")?;
    let attempt = failed.job.state.attempt().context("attempt")?.id.clone();
    store.finish_job(
        &net.a,
        &net.network,
        "c",
        &failed.job.trigger,
        &attempt,
        JobOutcome::Failed(vibeface_bridge::failure::ExecFailure::new(
            vibeface_bridge::failure::FailureKind::Transport,
            "offline",
        )),
        "",
        6,
    )?;
    turn(&mut store, &net, &opencode, "m4", "ses-b")?;
    let back = claim(&mut store, &net, &codex, "m5")?;
    assert_eq!(back.previous_native_id.as_deref(), Some("thread-a"));
    assert_eq!(back.parked_at.as_ref(), Some(&away.job.basis));
    let shown = messages(&store, &net, &back)?;
    assert!(
        shown.contains(&json!("reply to m2")) && shown.contains(&json!("reply to m4")),
        "{shown:?}"
    );
    assert!(!shown.contains(&json!("reply to m1")), "{shown:?}");
    Ok(())
}

#[test]
fn a_parked_session_built_under_other_fingerprints_starts_fresh() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let opencode = config(Provider::Opencode, "b");
    turn(
        &mut store,
        &net,
        &config(Provider::Codex, "a"),
        "m1",
        "thread-a",
    )?;
    turn(&mut store, &net, &opencode, "m2", "ses-b")?;

    let changed = SessionConfig {
        runtime_fingerprint: "runtime-a".into(),
        ..config(Provider::Codex, "a2")
    };
    let fresh = claim(&mut store, &net, &changed, "m3")?;
    assert!(fresh.previous_native_id.is_none() && fresh.previous_token.is_none());
    assert!(fresh.covers.is_none() && fresh.parked_at.is_none());
    assert_eq!(fresh.shown.bot, None);
    assert_eq!(
        parked(&store)?,
        [("opencode".into(), "ses-b".into())],
        "the stale thread is not kept"
    );
    assert_eq!(store.native_thread_conversation("thread-a")?, None);
    assert_eq!(
        messages(&store, &net, &fresh)?,
        [
            json!("m1"),
            json!("reply to m1"),
            json!("m2"),
            json!("reply to m2")
        ]
    );
    Ok(())
}

#[test]
fn a_configuration_that_returns_on_the_same_provider_resumes_its_session() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (one, two) = (
        config(Provider::Codex, "one"),
        config(Provider::Codex, "two"),
    );
    let first = turn(&mut store, &net, &one, "m1", "thread-one")?;
    let other = turn(&mut store, &net, &two, "m2", "thread-two")?;
    assert_eq!(
        other.invalidation.context("invalidation")?.reason,
        "stable_prompt_changed"
    );
    assert_eq!(parked(&store)?, [("codex".into(), "thread-one".into())]);
    let back = claim(&mut store, &net, &one, "m3")?;
    assert_eq!(back.previous_native_id.as_deref(), Some("thread-one"));
    assert_eq!(back.covers.as_ref(), Some(&first.job.basis));
    assert_eq!(parked(&store)?, [("codex".into(), "thread-two".into())]);
    Ok(())
}

#[test]
fn a_new_owner_epoch_ends_every_parked_session() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (codex, opencode) = (
        config(Provider::Codex, "a"),
        config(Provider::Opencode, "b"),
    );
    turn(&mut store, &net, &codex, "m1", "thread-a")?;
    turn(&mut store, &net, &opencode, "m2", "ses-b")?;
    assert_eq!(parked(&store)?.len(), 1);
    for (node, epoch, at) in [(&net.b, 2, 7), (&net.a, 3, 8)] {
        store.append_event(
            &net.a,
            &net.network,
            "c",
            owner(&net, node, epoch)?,
            vec![],
            at,
        )?;
    }
    let returned = claim(&mut store, &net, &opencode, "m3")?;
    assert_eq!(
        returned
            .invalidation
            .as_ref()
            .context("invalidation")?
            .reason,
        "conversation_owner_changed"
    );
    assert!(returned.previous_native_id.is_none());
    assert_eq!(parked(&store)?, []);
    complete(&mut store, &net, &returned, "ses-c")?;
    let fresh = claim(&mut store, &net, &codex, "m4")?;
    assert!(fresh.previous_native_id.is_none() && fresh.covers.is_none());
    Ok(())
}

#[test]
fn a_turn_fenced_for_a_moved_conversation_ends_its_parked_sessions() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (codex, opencode) = (
        config(Provider::Codex, "a"),
        config(Provider::Opencode, "b"),
    );
    turn(&mut store, &net, &codex, "m1", "thread-a")?;
    let running = claim(&mut store, &net, &opencode, "m2")?;
    let attempt = running.job.state.attempt().context("attempt")?.id.clone();
    store.mark_started("c", &running.job.trigger, &attempt)?;
    assert_eq!(parked(&store)?.len(), 1);
    store.append_event(
        &net.a,
        &net.network,
        "c",
        owner(&net, &net.b, 2)?,
        vec![],
        7,
    )?;
    let fenced = store.fence_moved_turns(&net.network, &net.a.device_id()?)?;
    assert_eq!(fenced.len(), 1);
    assert_eq!(parked(&store)?, []);
    Ok(())
}

#[test]
fn a_restored_session_the_provider_no_longer_has_is_replaced_whole() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (codex, opencode) = (
        config(Provider::Codex, "a"),
        config(Provider::Opencode, "b"),
    );
    turn(&mut store, &net, &codex, "m1", "thread-a")?;
    turn(&mut store, &net, &opencode, "m2", "ses-b")?;
    let back = claim(&mut store, &net, &codex, "m3")?;
    assert_eq!(back.previous_native_id.as_deref(), Some("thread-a"));
    let attempt = back.job.state.attempt().context("attempt")?.id.clone();
    store.mark_started("c", &back.job.trigger, &attempt)?;
    // Codex answered the resume with a new thread: the adapter sent it the fresh prompt.
    store.save_scheduler_native_id(
        "c",
        &back.job.trigger,
        &attempt,
        "thread-new",
        "token-thread-a",
        false,
    )?;
    let (native, covers, shown): (String, String, String) = store.connection.query_row(
        "SELECT native_id,covers,shown FROM scheduler_sessions WHERE conversation_id='c' AND scope='main'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let shown: Shown = serde_json::from_str(&shown)?;
    assert_eq!((native.as_str(), covers.as_str()), ("thread-new", "{}"));
    assert_eq!((shown.bot, shown.works.len()), (None, 0));
    let fresh = Shown {
        session_generation: back.session_generation,
        ..Shown::default()
    };
    store.record_manager_turn(&attempt, "fixture", "thread-new", Some("turn"), &fresh)?;
    store.finish_job(
        &net.a,
        &net.network,
        "c",
        &back.job.trigger,
        &attempt,
        JobOutcome::Completed,
        "reply to m3",
        9,
    )?;
    let next = claim(&mut store, &net, &codex, "m4")?;
    assert_eq!(next.previous_native_id.as_deref(), Some("thread-new"));
    assert_eq!(next.covers.as_ref(), Some(&back.job.basis));
    assert!(next.parked_at.is_none());
    assert_eq!(messages(&store, &net, &next)?, Vec::<Value>::new());
    Ok(())
}

#[test]
fn a_confirmed_stop_keeps_the_native_session_and_an_unconfirmed_end_drops_it() -> Result<()> {
    for confirmed in [true, false] {
        let net = net()?;
        let mut store = store(&net)?;
        bot_conversation(&mut store, &net)?;
        let codex = config(Provider::Codex, "a");
        turn(&mut store, &net, &codex, "m1", "thread-a")?;
        let stopped = claim(&mut store, &net, &codex, "m2")?;
        let attempt = stopped.job.state.attempt().context("attempt")?.clone();
        let trigger = stopped.job.trigger.clone();
        store.mark_started("c", &trigger, &attempt.id)?;
        store.record_manager_turn(
            &attempt.id,
            "fixture",
            "thread-a",
            Some("turn"),
            &stopped.shown,
        )?;
        store.request_manager_cancel(&net.a, &net.network, "c", &trigger)?;
        assert!(
            !store.manager_attempt_allowed_with_version(
                &net.network,
                &net.a.device_id()?,
                "c",
                &trigger,
                &attempt.id,
                attempt.permission_version
            )?,
            "the stop ends the attempt's tool permission at once"
        );
        let outcome = if confirmed {
            JobOutcome::Cancelled("用户停止了回复".into())
        } else {
            JobOutcome::Interrupted {
                failure: vibeface_bridge::failure::ExecFailure::new(
                    vibeface_bridge::failure::FailureKind::Unknown,
                    "the provider did not confirm the stop",
                ),
                process_unconfirmed: true,
            }
        };
        store.finish_job(
            &net.a,
            &net.network,
            "c",
            &trigger,
            &attempt.id,
            outcome,
            "partial",
            9,
        )?;
        let native: Option<String> = store.connection.query_row(
            "SELECT native_id FROM scheduler_sessions WHERE conversation_id='c' AND scope='main'",
            [],
            |row| row.get(0),
        )?;
        if !confirmed {
            assert_eq!(native, None, "nobody knows where the thread's turn stands");
            continue;
        }
        assert_eq!(native.as_deref(), Some("thread-a"));
        let next = claim(&mut store, &net, &codex, "m3")?;
        assert!(next.invalidation.is_none());
        assert_eq!(next.previous_native_id.as_deref(), Some("thread-a"));
        assert_eq!(next.previous_token.as_deref(), Some("token-thread-a"));
        assert_eq!(next.covers.as_ref(), Some(&stopped.job.basis));
        assert_ne!(
            next.job
                .state
                .attempt()
                .context("attempt")?
                .permission_version,
            attempt.permission_version,
            "the next attempt runs under its own permission"
        );
        assert_eq!(
            messages(&store, &net, &next)?,
            [json!("partial")],
            "the thread took m2; the stopped reply is news to it"
        );
    }
    Ok(())
}

#[test]
fn a_handoff_carries_the_users_decisions_and_the_open_works() -> Result<()> {
    use crate::scheduling::message_trigger;
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    let (codex, opencode) = (
        config(Provider::Codex, "a"),
        config(Provider::Opencode, "b"),
    );
    turn(&mut store, &net, &codex, "m1", "thread-a")?;
    store.ask(
        &net.a,
        &net.network,
        "c",
        question(&store, &net, "c", "q-1", "t1")?,
        6,
    )?;
    let signed = Some(answer_signature(&net, "c", "q-1", "用方案 B")?);
    store.accept_answer(&net.a, &net.network, "q-1", "用方案 B", signed, 7)?;
    let local = net.a.device_id()?;
    let work = |call: &str, title: String| crate::work::WorkSpec {
        title,
        ..work_spec(&local, &message_trigger("m1"), call, Provider::Codex)
    };
    let open = work("open", "修复登录页".into());
    store.accept_work_fixture(&net.a, &net.network, open.clone(), 8)?;

    // The answer is the next turn; another provider takes it.
    let away = store
        .claim_next_in_session(
            &net.a,
            &net.network,
            &SessionKey {
                conversation_id: "c".into(),
                scope: SessionScope::Main,
            },
            "boot",
            &opencode,
            &crate::config::SchedulingLimits::default(),
        )?
        .context("answer turn")?;
    let invalidation = away.invalidation.as_ref().context("invalidation")?;
    let history = store.turn_history(&net.network, "c", &away.job, None)?;
    let works = store.works(&net.network, "c")?;
    let handoff =
        crate::scheduler::context_handoff(invalidation, &history, &works)?.context("handoff")?;
    assert_eq!(
        (handoff.source_provider, handoff.target_provider),
        (Provider::Codex, Provider::Opencode)
    );
    assert_eq!(handoff.reason, "provider_changed");
    assert_eq!(handoff.decisions.len(), 1, "{:?}", handoff.decisions);
    assert!(handoff.decisions[0].contains("q-1") && handoff.decisions[0].contains("用方案 B"));
    assert_eq!(
        handoff.open_work,
        [crate::agent_context::HandoffWork {
            work_id: open.work_id.clone(),
            title: "修复登录页".into(),
            state: crate::model::WorkStatus::Accepted,
        }]
    );
    assert_eq!(
        (handoff.decisions_omitted, handoff.open_work_omitted),
        (0, 0)
    );

    // More open works than the handoff carries: the newest stay and the rest are counted.
    for index in 0..40 {
        let spec = work(
            &format!("more-{index}"),
            format!("{index:02} {}", "长".repeat(30)),
        );
        store.accept_work_fixture(&net.a, &net.network, spec, 10 + index)?;
    }
    let works = store.works(&net.network, "c")?;
    let handoff =
        crate::scheduler::context_handoff(invalidation, &history, &works)?.context("handoff")?;
    assert!(handoff.open_work_omitted > 0);
    assert_eq!(handoff.open_work.len() + handoff.open_work_omitted, 41);
    assert!(
        handoff
            .open_work
            .last()
            .is_some_and(|work| work.title.starts_with("39 "))
    );
    assert!(
        serde_json::to_string(&handoff)?.len() <= 4_000,
        "the handoff fits its prompt section whole"
    );
    let first = SessionInvalidation {
        source_provider: None,
        ..invalidation.clone()
    };
    assert!(crate::scheduler::context_handoff(&first, &history, &works)?.is_none());
    Ok(())
}
