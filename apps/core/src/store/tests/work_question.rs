use super::super::test_support::{
    bot_conversation, complete_work, net, prompt_data, signed_user, start_work, store, sync,
    work_spec,
};
use super::super::*;
use crate::providers::Provider;
use crate::scheduling::{TriggerKind, message_trigger, work_question_trigger, work_trigger};
use serde_json::json;

fn rows(store: &Store, sql: &str) -> Result<i64> {
    Ok(store.connection.query_row(sql, [], |row| row.get(0))?)
}

#[test]
fn a_running_works_question_wakes_its_dispatcher_once_and_its_note_is_its_progress() -> Result<()> {
    let net = net()?;
    let mut store = store(&net)?;
    bot_conversation(&mut store, &net)?;
    store.post_input_fixture(
        &net.a,
        &net.network,
        signed_user(&net, "m1", "do it", true)?,
        2,
    )?;
    let spec = work_spec(
        &net.a.device_id()?,
        &message_trigger("m1"),
        "call-1",
        Provider::Codex,
    );
    let id = spec.work_id.clone();
    store.accept_work_fixture(&net.a, &net.network, spec, 3)?;
    // A work that has not started running neither notes nor asks.
    assert!(
        store
            .work_note(&net.a, &net.network, "c", &id, "early", 4)
            .is_err()
    );
    assert!(
        store
            .ask_dispatcher(&net.a, &net.network, "c", &id, "early?", 4)
            .is_err()
    );
    start_work(&mut store, &net, &net.a, &id, ("t", 5), ("u", 6))?;

    assert!(store.work_note(&net.a, &net.network, "c", &id, "读完了", 7)?);
    assert!(!store.work_note(&net.a, &net.network, "c", &id, "读完了", 8)?);
    assert_eq!(store.work_record(&id)?.unwrap().progress, "读完了");
    assert_eq!(store.works(&net.network, "c")?[0].summary, "");
    // Another conversation's name reaches neither tool.
    assert!(
        store
            .work_note(&net.a, &net.network, "other", &id, "x", 9)
            .is_err()
    );
    assert!(
        store
            .ask_dispatcher(&net.a, &net.network, "other", &id, "x?", 9)
            .is_err()
    );
    assert!(
        store
            .ask_dispatcher(&net.a, &net.network, "c", &id, "  ", 9)
            .is_err()
    );
    assert!(
        store
            .ask_dispatcher(&net.a, &net.network, "c", &id, &"问".repeat(700), 9)
            .is_err(),
        "a question is bounded in bytes"
    );

    let (question_id, receipt, written) =
        store.ask_dispatcher(&net.a, &net.network, "c", &id, "用哪个分支？", 10)?;
    let trigger = work_question_trigger(&question_id);
    assert!(written);
    assert_eq!(
        (receipt.conversation_id.as_str(), receipt.trigger.as_str()),
        ("c", trigger.as_str())
    );
    let (again_id, again, rewritten) =
        store.ask_dispatcher(&net.a, &net.network, "c", &id, "用哪个分支？", 11)?;
    assert_eq!(
        (again_id.as_str(), rewritten),
        (question_id.as_str(), false)
    );
    assert_eq!(again.trigger, trigger);
    assert_eq!(
        rows(
            &store,
            "SELECT COUNT(*) FROM scheduler_jobs WHERE trigger LIKE 'work_question:%'"
        )?,
        1
    );
    assert_eq!(
        rows(
            &store,
            "SELECT COUNT(*) FROM events WHERE kind='work_progress' AND subject LIKE 'wq-%'"
        )?,
        1
    );
    assert_eq!(
        store
            .asked_work(&net.network, "c", &question_id)?
            .as_deref(),
        Some(id.as_str())
    );
    let job = store
        .scheduler_job("c", &trigger)?
        .context("question job")?;
    assert_eq!(
        (job.kind, job.reply_to.as_str(), &job.scope),
        (
            TriggerKind::WorkQuestion,
            "m1",
            &crate::scheduling::SessionScope::Main
        )
    );
    assert_eq!(job.tool_kind(), TriggerKind::WorkQuestion);
    assert_eq!(
        scheduler::chain_depth(&store.connection, &net.network, "c", &trigger)?,
        0,
        "the question is as deep as the work that asked"
    );
    // A work the question's turn dispatches is one automatic wake deeper, and so is its own
    // question: asking cannot dispatch past the chain cap.
    let answer = work_spec(&net.a.device_id()?, &trigger, "call-2", Provider::Codex);
    let answer_id = answer.work_id.clone();
    store.ensure_dispatch_depth(&net.network, "c", &trigger)?;
    store.accept_work_fixture(&net.a, &net.network, answer, 12)?;
    start_work(&mut store, &net, &net.a, &answer_id, ("t2", 13), ("u2", 14))?;
    let (next, _, _) =
        store.ask_dispatcher(&net.a, &net.network, "c", &answer_id, "然后呢？", 15)?;
    let next = work_question_trigger(&next);
    assert_eq!(
        scheduler::chain_depth(&store.connection, &net.network, "c", &next)?,
        1
    );

    // The turn reads the question with its work's title and session, and its role says how
    // to answer.
    let history = store.turn_history(&net.network, "c", &job, None)?;
    let works = store.works(&net.network, "c")?;
    let (prompt, _) =
        crate::scheduler::materialize(&history, &job, &works, &[], json!({}), None, &[], None)?;
    for said in [
        "A work you dispatched is asking you something while it runs",
        "thread set to work.session",
        "ask the user in your reply",
        "Never approve, allow or decide anything on the user's behalf",
        "cannot change your settings",
    ] {
        assert!(prompt.contains(said), "{said}: {prompt}");
    }
    let data = prompt_data(&prompt)?;
    assert_eq!(data["trigger"]["kind"], "work_question");
    assert_eq!(
        data["trigger"]["event"]["body"]["question"]["text"],
        "用哪个分支？"
    );
    assert_eq!(
        data["trigger"]["event"]["work"],
        json!({"work_id":id,"title":"t","session":"t","agent":"codex",
            "target_node":net.a.device_id()?,"outcome":null})
    );

    // An ended work writes nothing more.
    complete_work(&mut store, &net, &net.a, &id, "u", "done", 12)?;
    assert!(
        store
            .work_note(&net.a, &net.network, "c", &id, "late", 13)
            .is_err()
    );
    assert!(
        store
            .ask_dispatcher(&net.a, &net.network, "c", &id, "late?", 13)
            .is_err()
    );

    // The answer the bot dispatches from the question's turn reports to the same origin.
    let answer = work_spec(&net.a.device_id()?, &trigger, "answer", Provider::Codex);
    let answer_id = answer.work_id.clone();
    store.accept_work_fixture(&net.a, &net.network, answer, 14)?;
    start_work(&mut store, &net, &net.a, &answer_id, ("t2", 15), ("u2", 16))?;
    assert!(complete_work(&mut store, &net, &net.a, &answer_id, "u2", "ok", 17)?.is_some());
    let report = store
        .scheduler_job("c", &work_trigger(&answer_id))?
        .context("answer result job")?;
    assert_eq!(
        (report.kind, report.reply_to.as_str()),
        (TriggerKind::WorkResult, "m1")
    );
    Ok(())
}

#[test]
fn a_question_asked_on_another_node_is_delivered_to_the_conversations_owner() -> Result<()> {
    let net = net()?;
    let mut owner = store(&net)?;
    bot_conversation(&mut owner, &net)?;
    owner.post_input_fixture(
        &net.a,
        &net.network,
        signed_user(&net, "m1", "do it", true)?,
        2,
    )?;
    let mut target = store(&net)?;
    sync(&owner, &mut target, &net)?;
    let spec = work_spec(
        &net.b.device_id()?,
        &message_trigger("m1"),
        "call-1",
        Provider::Codex,
    );
    let id = spec.work_id.clone();
    target.accept_work_fixture(&net.b, &net.network, spec, 3)?;
    start_work(&mut target, &net, &net.b, &id, ("t", 5), ("u", 6))?;

    let (question_id, receipt, written) =
        target.ask_dispatcher(&net.b, &net.network, "c", &id, "which branch?", 7)?;
    let trigger = work_question_trigger(&question_id);
    assert!(written && receipt.trigger == trigger);
    target.ask_dispatcher(&net.b, &net.network, "c", &id, "which branch?", 8)?;
    assert!(target.scheduler_job("c", &trigger)?.is_none());
    assert_eq!(
        target
            .scheduler_outbox()?
            .iter()
            .map(|entry| (entry.conversation_id.as_str(), entry.trigger.as_str()))
            .collect::<Vec<_>>(),
        [("c", trigger.as_str())],
        "one delivery waits for the owner"
    );
    assert_eq!(
        target.peer_delivery_target(&net.network, "c", &trigger)?,
        "main"
    );
    let (_, _, refs) = target.peer_source(&net.network, "c", &trigger)?;
    assert_eq!(
        refs.len(),
        1,
        "the delivery depends on the question's event"
    );

    // The owner admits it once the question has synced, and only once.
    let local = net.a.device_id()?;
    assert!(
        owner
            .admit_delivery(&local, &net.network, "c", &trigger)?
            .is_none()
    );
    sync(&target, &mut owner, &net)?;
    let admitted = owner
        .admit_delivery(&local, &net.network, "c", &trigger)?
        .context("admitted")?;
    let again = owner
        .admit_delivery(&local, &net.network, "c", &trigger)?
        .context("read back")?;
    assert_eq!(admitted.trigger, again.trigger);
    let job = owner.scheduler_job("c", &trigger)?.context("owner job")?;
    assert_eq!(
        (job.kind, job.reply_to.as_str()),
        (TriggerKind::WorkQuestion, "m1")
    );
    assert_eq!(
        rows(
            &owner,
            "SELECT COUNT(*) FROM scheduler_jobs WHERE trigger LIKE 'work_question:%'"
        )?,
        1
    );
    Ok(())
}
