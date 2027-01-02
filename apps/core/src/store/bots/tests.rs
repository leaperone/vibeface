use super::*;

struct Pair {
    a: LocalIdentity,
    b: LocalIdentity,
    first: Store,
    second: Store,
    network: String,
    bot: String,
}

fn pair() -> Result<Pair> {
    let a = LocalIdentity::generate();
    let b = LocalIdentity::generate();
    let state = a.sign_network_fixture(1, vec![a.device_id()?, b.device_id()?])?;
    let network = state.genesis.network_id.clone();
    let mut first = Store::open(":memory:")?;
    let mut second = Store::open(":memory:")?;
    first.install_trust_bundle(&network, &state)?;
    second.install_trust_bundle(&network, &state)?;
    let bot = bot_id_for(&network, "create");
    let create = profile(&bot, "create", None, "initial");
    assert!(first.append_bot(&a, &network, create.clone())?.is_some());
    assert!(first.append_bot(&a, &network, create)?.is_none());
    let entries = first.ticket_entries_from(&network, &a.device_id()?, 1, 64)?;
    assert_eq!(
        second
            .ingest_ticket_entries(&network, &entries)?
            .stored
            .len(),
        1
    );
    Ok(Pair {
        a,
        b,
        first,
        second,
        network,
        bot,
    })
}

fn profile(bot: &str, key: &str, previous: Option<String>, memory: &str) -> BotRecord {
    BotRecord::Profile {
        bot_id: bot.into(),
        version: 1,
        previous,
        config: BotCreateRequest {
            call_ref: key.into(),
            name: "Build".into(),
            memory: memory.into(),
            ..Default::default()
        },
    }
}

fn question(bot: &str, key: &str) -> BotRecord {
    BotRecord::Question {
        position: 0,
        request: BotSendRequest {
            work: None,
            bot_id: bot.into(),
            content: format!("ask {key}"),
            call_ref: key.into(),
            intent: BotIntent::Chat,
        },
    }
}

fn get(bot: &str) -> BotGetRequest {
    BotGetRequest {
        bot_id: bot.into(),
        before: None,
        limit: None,
    }
}

#[test]
fn concurrent_profiles_converge_and_stale_edits_or_conflicting_receipts_are_refused() -> Result<()>
{
    let Pair {
        a,
        b,
        mut first,
        mut second,
        network,
        bot,
    } = pair()?;
    let initial = first.bot_profile(&network, &bot)?.0;
    let left = profile(&bot, "edit-a", Some(initial.revision.clone()), "left");
    let right = profile(&bot, "edit-b", Some(initial.revision.clone()), "right");
    first.append_bot(&a, &network, left.clone())?;
    second.append_bot(&b, &network, right)?;
    assert!(first.append_bot(&a, &network, left)?.is_none());
    assert!(
        first
            .append_bot(
                &a,
                &network,
                profile(&bot, "edit-c", Some(initial.revision), "stale")
            )
            .is_err()
    );
    assert!(
        first
            .append_bot(&a, &network, question(&bot, "edit-a"))
            .is_err()
    );
    let ea = first.ticket_entries_from(&network, &a.device_id()?, 2, 64)?;
    let eb = second.ticket_entries_from(&network, &b.device_id()?, 1, 64)?;
    first.ingest_ticket_entries(&network, &eb)?;
    second.ingest_ticket_entries(&network, &ea)?;
    assert_eq!(
        first.bot_profile(&network, &bot)?,
        second.bot_profile(&network, &bot)?
    );
    assert!(first.bot_profile("other-network", &bot).is_err());
    assert!(first.bot_list("other-network", None)?.bots.is_empty());
    Ok(())
}

#[test]
fn long_bot_profiles_page_by_stable_id_under_the_transport_budget() -> Result<()> {
    let Pair {
        a,
        mut first,
        network,
        bot,
        ..
    } = pair()?;
    let mut expected = vec![bot];
    let memory = "a test project ".repeat(1000);
    for i in 0..50 {
        let key = format!("profile-{i}");
        let id = bot_id_for(&network, &key);
        first.append_bot(&a, &network, profile(&id, &key, None, &memory))?;
        expected.push(id);
    }
    expected.sort();
    let mut cursor = None;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let page = first.bot_list(&network, cursor.as_deref())?;
        assert!(serde_json::to_vec(&page)?.len() < 700 * 1024);
        pages += 1;
        seen.extend(page.bots.into_iter().map(|bot| bot.bot_id));
        if let Some(next) = page.next_after {
            assert_eq!(Some(&next), seen.last());
            assert!(Some(&next) > cursor.as_ref());
            cursor = Some(next);
        } else {
            break;
        }
    }
    assert!(pages > 1);
    assert_eq!(seen, expected);
    Ok(())
}

#[test]
fn only_adapter_that_accepted_turn_can_reply_or_decide_and_replays_are_pure() -> Result<()> {
    let Pair {
        a,
        b,
        mut first,
        mut second,
        network,
        bot,
    } = pair()?;
    let q = question(&bot, "request-a");
    let turn = first.append_bot(&a, &network, q.clone())?.unwrap();
    assert!(first.append_bot(&a, &network, q)?.is_none());
    assert!(
        first
            .append_bot(&a, &network, question(&bot, "second"))
            .is_err()
    );
    let thread = first.bot_thread(&network, &get(&bot))?;
    let turn_id = thread.pending.unwrap();
    let draft = TicketDraft {
        depends_on: Vec::new(),
        title: "Compile".into(),
        prompt: "build".into(),
        cwd: "/project".into(),
        target_node: Some(b.device_id()?),
        agent: "codex".into(),
        model: None,
    };
    let reply = BotRecord::Reply {
        replaces: None,
        bot_id: bot.clone(),
        turn_id: turn_id.clone(),
        text: "Review".into(),
        failed: false,
        drafts: vec![draft.clone()],
    };
    assert!(first.append_bot(&b, &network, reply.clone()).is_err());
    first.append_bot(&a, &network, reply)?;
    let proposal_id = proposal_id_for(&turn_id, 0);
    let decision = BotRecord::Decision {
        request: BotDecideRequest {
            bot_id: bot.clone(),
            proposal_id: proposal_id.clone(),
            call_ref: "accept".into(),
            decision: BotDecision::Dispatch,
            draft: Some(draft.clone()),
        },
    };
    assert!(first.append_bot(&b, &network, decision.clone()).is_err());
    first.append_bot(&a, &network, decision.clone())?;
    assert!(first.append_bot(&a, &network, decision)?.is_none());
    let dismiss = BotRecord::Decision {
        request: BotDecideRequest {
            bot_id: bot.clone(),
            proposal_id: proposal_id.clone(),
            call_ref: "late-dismiss".into(),
            decision: BotDecision::Dismiss,
            draft: None,
        },
    };
    assert!(first.append_bot(&a, &network, dismiss).is_err());
    let call_ref = dispatch_ref(&proposal_id);
    let tid = ticket_id_for(&b.device_id()?, &call_ref);
    let created = EntryBody::TicketCreated {
        ticket_id: tid.clone(),
        call_ref,
        title: draft.title,
        prompt: draft.prompt,
        target_node: b.device_id()?,
        dispatcher: a.device_id()?,
        agent: draft.agent,
        model: None,
        effort: None,
        cwd: draft.cwd,
        isolation: None,
    };
    second.append_entry(&b, &network, created)?;
    second.append_entry(
        &b,
        &network,
        EntryBody::TicketFinished {
            ticket_id: tid,
            outcome: TicketOutcome::Completed,
            result_text: "controlled result".into(),
            failure_reason: None,
            failure_kind: None,
            finished_at_ms: 42,
        },
    )?;
    let ea = first.ticket_entries_from(&network, &a.device_id()?, turn.entry.seq, 64)?;
    let eb = second.ticket_entries_from(&network, &b.device_id()?, 1, 64)?;
    // First sees the decision before the result. Second sees the same facts in reverse order.
    assert_eq!(
        first.bot_thread(&network, &get(&bot))?.messages[1].proposals[0].state,
        ProposalState::Dispatching
    );
    assert_eq!(first.ingest_ticket_entries(&network, &eb)?.stored.len(), 2);
    assert_eq!(second.ingest_ticket_entries(&network, &ea)?.stored.len(), 3);
    assert_eq!(second.ingest_ticket_entries(&network, &ea)?.duplicates, 3);
    let result = first.bot_thread(&network, &get(&bot))?;
    assert_eq!(result, second.bot_thread(&network, &get(&bot))?);
    assert_eq!(result.messages.len(), 3);
    assert_eq!(result.messages[0].call_ref.as_deref(), Some("request-a"));
    assert_eq!(
        result.messages[1].proposals[0].decision_ref.as_deref(),
        Some("accept")
    );
    assert_eq!(result.messages[1].proposals[0].state, ProposalState::Linked);
    assert!(result.messages[2].content.contains("controlled result"));
    // The most recent result is still available when its originating turn is on an older page.
    first.append_bot(&a, &network, question(&bot, "another-page"))?;
    let mut latest = get(&bot);
    latest.limit = Some(1);
    assert_eq!(first.bot_thread(&network, &latest)?.messages.len(), 1);
    assert_eq!(
        first.bot_results(&network, &bot)?,
        vec![result.messages[2].clone()]
    );
    assert!(first.bot_results(&network, "another-bot")?.is_empty());
    assert!(first.bot_results("another-network", &bot)?.is_empty());
    assert!(first.running_ticket_ids()?.is_empty());
    assert!(second.running_ticket_ids()?.is_empty());
    Ok(())
}

#[test]
fn restart_only_settles_own_pending_turn_and_pagination_preserves_pairs() -> Result<()> {
    let Pair {
        a,
        b,
        mut first,
        mut second,
        network,
        bot,
    } = pair()?;
    first.append_bot(&a, &network, question(&bot, "one"))?;
    let pulled = first.ticket_entries_from(&network, &a.device_id()?, 2, 10)?;
    second.ingest_ticket_entries(&network, &pulled)?;
    assert_eq!(second.reconcile_bot_turns(&b, &network)?, 0);
    assert_eq!(first.reconcile_bot_turns(&a, &network)?, 1);
    assert_eq!(first.reconcile_bot_turns(&a, &network)?, 0);
    first.append_bot(&a, &network, question(&bot, "two"))?;
    let mut req = get(&bot);
    req.limit = Some(1);
    let last = first.bot_thread(&network, &req)?;
    assert_eq!(last.messages.len(), 1);
    assert_eq!(last.messages[0].content, "ask two");
    req.before = last.next_before;
    let previous = first.bot_thread(&network, &req)?;
    assert_eq!(previous.messages.len(), 2);
    assert_eq!(previous.messages[1].role, BotRole::Error);
    assert!(previous.next_before.is_none());
    req.before = Some("wrong-cursor".into());
    assert!(first.bot_thread(&network, &req).is_err());
    Ok(())
}

#[test]
fn credentials_are_removed_before_projection_and_signature() -> Result<()> {
    let Pair {
        a,
        mut first,
        network,
        bot,
        ..
    } = pair()?;
    let revision = first.bot_profile(&network, &bot)?.0.revision;
    let secret = "synthetic-credential-not-for-sync";
    crate::logging::add_credential(secret);
    first.append_bot(&a, &network, profile(&bot, "edit", Some(revision), secret))?;
    assert!(!first.bot_profile(&network, &bot)?.0.memory.contains(secret));
    let records = first.ticket_entries_from(&network, &a.device_id()?, 1, 10)?;
    assert!(!serde_json::to_string(&records)?.contains(secret));
    Ok(())
}

#[test]
fn pasted_invites_remote_tokens_and_connection_passwords_do_not_sync() -> Result<()> {
    let Pair {
        a,
        mut first,
        network,
        bot,
        ..
    } = pair()?;
    for (i, secret) in [
        "vibeface1fixtureinvite",
        "vfm_deadbeef_123456789",
        "vfmo_deadbeef_123456789",
        "sk-test-fixture-credential-123456",
        "postgres://user:fixture@localhost/db",
    ]
    .into_iter()
    .enumerate()
    {
        let revision = first.bot_profile(&network, &bot)?.0.revision;
        let text = format!("Please remember {secret}");
        first.append_bot(
            &a,
            &network,
            profile(&bot, &format!("edit-{i}"), Some(revision), &text),
        )?;
        let records = first.ticket_entries_from(&network, &a.device_id()?, 1, 16)?;
        assert!(!serde_json::to_string(&records)?.contains(secret));
    }
    Ok(())
}

#[test]
fn model_credentials_are_rejected_before_signing_and_workspace_paths_survive() -> Result<()> {
    let Pair {
        a,
        mut first,
        network,
        bot,
        ..
    } = pair()?;
    let revision = first.bot_profile(&network, &bot)?.0.revision;
    let cwd = "/Projects/BuildSystems/Workspace2026/Service";
    let mut record = profile(&bot, "edit-path", Some(revision), "Use the shared checkout");
    let BotRecord::Profile { config, .. } = &mut record else {
        unreachable!()
    };
    config.cwd = cwd.to_owned();
    first.append_bot(&a, &network, record)?;
    let saved = first.bot_profile(&network, &bot)?.0;
    assert_eq!(saved.cwd, cwd);
    let mut bad = profile(&bot, "bad-model", Some(saved.revision), "");
    let BotRecord::Profile { config, .. } = &mut bad else {
        unreachable!()
    };
    let secret = format!("sk-{}", "fixture".repeat(5));
    config.model = Some(secret.clone());
    assert!(first.append_bot(&a, &network, bad).is_err());
    first.append_bot(&a, &network, question(&bot, "proposal"))?;
    let turn_id = first.bot_thread(&network, &get(&bot))?.pending.unwrap();
    let reply = BotRecord::Reply {
        replaces: None,
        bot_id: bot.clone(),
        turn_id,
        text: "Review".into(),
        failed: false,
        drafts: vec![TicketDraft {
            depends_on: Vec::new(),
            title: "Build".into(),
            prompt: "Test".into(),
            cwd: cwd.into(),
            target_node: Some(a.device_id()?),
            agent: "codex".into(),
            model: Some(secret.clone()),
        }],
    };
    assert!(first.append_bot(&a, &network, reply).is_err());
    let journal = first.ticket_entries_from(&network, &a.device_id()?, 1, 16)?;
    assert!(!serde_json::to_string(&journal)?.contains(&secret));
    Ok(())
}

#[test]
fn imported_turns_project_replicate_dedup_and_preserve_history_without_side_effects() -> Result<()>
{
    let Pair {
        a,
        b,
        mut first,
        mut second,
        network,
        bot,
    } = pair()?;
    let author_a = a.device_id()?;

    // Missing bot is rejected before local append.
    let missing_bot = bot_id_for(&network, "does-not-exist");
    let missing_req = BotImportTurnRequest {
        bot_id: missing_bot.clone(),
        call_ref: "import-missing".into(),
        content: "hi".into(),
        reply: "hello".into(),
    };
    assert!(
        first
            .append_bot(
                &a,
                &network,
                BotRecord::ImportedTurn {
                    position: 0,
                    request: missing_req.clone(),
                },
            )
            .is_err()
    );
    assert_eq!(
        first.bot_import_status(&network, &missing_req)?,
        BotImportTurnResponse {
            bot_id: missing_bot,
            call_ref: "import-missing".into(),
            stored: false,
        }
    );

    // Ordinary turn first so we verify ordering with imported turns.
    first.append_bot(&a, &network, question(&bot, "ordinary-1"))?;
    let ordinary_turn_id = first.bot_thread(&network, &get(&bot))?.pending.unwrap();
    first.append_bot(
        &a,
        &network,
        BotRecord::Reply {
            replaces: None,
            bot_id: bot.clone(),
            turn_id: ordinary_turn_id,
            text: "ordinary answer".into(),
            failed: false,
            drafts: Vec::new(),
        },
    )?;

    let secret = format!("sk-{}", "fixture".repeat(5));
    let import_req = BotImportTurnRequest {
        bot_id: bot.clone(),
        call_ref: "direct-turn-1".into(),
        content: format!("phone prompt with {secret}"),
        reply: format!("phone reply with {secret}"),
    };
    assert_eq!(
        first.bot_import_status(&network, &import_req)?,
        BotImportTurnResponse {
            bot_id: bot.clone(),
            call_ref: "direct-turn-1".into(),
            stored: false,
        }
    );

    let record = BotRecord::ImportedTurn {
        position: 0,
        request: import_req.clone(),
    };
    let entry = first.append_bot(&a, &network, record.clone())?.unwrap();
    assert_eq!(entry.entry.body.kind(), "bot_imported_turn");
    let encoded_entry = serde_json::to_value(&entry.entry.body)?;
    assert_eq!(encoded_entry["change"], "imported_turn");
    assert!(!serde_json::to_string(&entry)?.contains(&secret));

    // Duplicate same key with identical payload is a no-op and status reports stored=true.
    assert!(first.append_bot(&a, &network, record.clone())?.is_none());
    assert_eq!(
        first.bot_import_status(&network, &import_req)?,
        BotImportTurnResponse {
            bot_id: bot.clone(),
            call_ref: "direct-turn-1".into(),
            stored: true,
        }
    );

    // Conflicting payload with the same call_ref is rejected by both append and status.
    let conflicting_reply = BotImportTurnRequest {
        bot_id: bot.clone(),
        call_ref: "direct-turn-1".into(),
        content: import_req.content.clone(),
        reply: "different reply".into(),
    };
    assert!(
        first
            .append_bot(
                &a,
                &network,
                BotRecord::ImportedTurn {
                    position: 0,
                    request: conflicting_reply.clone(),
                },
            )
            .is_err()
    );
    assert!(
        first
            .bot_import_status(&network, &conflicting_reply)
            .is_err()
    );
    assert!(
        first
            .append_bot(&a, &network, question(&bot, "direct-turn-1"))
            .is_err()
    );

    // Replicate to peer and replay the same entries: history converges with no side effects.
    let entries = first.ticket_entries_from(&network, &author_a, 2, 64)?;
    assert_eq!(
        second
            .ingest_ticket_entries(&network, &entries)?
            .stored
            .len(),
        3
    );
    assert_eq!(
        second.ingest_ticket_entries(&network, &entries)?.duplicates,
        3
    );

    // A replicated receipt also prevents importing the same pair at a different Node.
    assert!(second.bot_import_status(&network, &import_req)?.stored);
    assert!(second.append_bot(&b, &network, record)?.is_none());

    let thread_a = first.bot_thread(&network, &get(&bot))?;
    let thread_b = second.bot_thread(&network, &get(&bot))?;
    assert_eq!(thread_a, thread_b);
    assert!(thread_a.pending.is_none());
    assert_eq!(thread_a.messages.len(), 4);
    assert_eq!(thread_a.messages[0].role, BotRole::User);
    assert_eq!(thread_a.messages[0].content, "ask ordinary-1");
    assert_eq!(thread_a.messages[1].role, BotRole::Assistant);
    assert_eq!(thread_a.messages[1].content, "ordinary answer");
    assert_eq!(thread_a.messages[2].role, BotRole::User);
    assert_eq!(
        thread_a.messages[2].call_ref.as_deref(),
        Some("direct-turn-1")
    );
    assert!(!thread_a.messages[2].content.contains(&secret));
    assert!(thread_a.messages[2].proposals.is_empty());
    assert_eq!(thread_a.messages[3].role, BotRole::Assistant);
    assert_eq!(thread_a.messages[3].call_ref, None);
    assert!(!thread_a.messages[3].content.contains(&secret));
    assert!(thread_a.messages[3].proposals.is_empty());
    assert_eq!(
        thread_a.messages[2].created_at_ms,
        thread_a.messages[3].created_at_ms
    );

    assert_eq!(first.reconcile_bot_turns(&a, &network)?, 0);
    assert_eq!(second.reconcile_bot_turns(&b, &network)?, 0);
    assert!(first.running_ticket_ids()?.is_empty());
    assert!(second.running_ticket_ids()?.is_empty());
    Ok(())
}

fn draft(target: &LocalIdentity, depends_on: Vec<usize>) -> TicketDraft {
    TicketDraft {
        depends_on,
        title: "Compile".into(),
        prompt: "build".into(),
        cwd: "/project".into(),
        target_node: Some(target.device_id().unwrap()),
        agent: "codex".into(),
        model: None,
    }
}

fn answer(
    store: &mut Store,
    id: &LocalIdentity,
    net: &str,
    bot: &str,
    key: &str,
    drafts: Vec<TicketDraft>,
) -> Result<String> {
    let turn = turn_id_for(&id.device_id()?, bot, key);
    store.append_bot(
        id,
        net,
        BotRecord::Reply {
            replaces: None,
            bot_id: bot.into(),
            turn_id: turn.clone(),
            text: format!("answer {key}"),
            failed: false,
            drafts,
        },
    )?;
    Ok(turn)
}

fn act(
    store: &mut Store,
    id: &LocalIdentity,
    net: &str,
    bot: &str,
    key: &str,
    work: BotWork,
) -> Result<String> {
    store.append_bot(
        id,
        net,
        BotRecord::Question {
            position: 0,
            request: BotSendRequest {
                work: Some(work),
                bot_id: bot.into(),
                content: key.into(),
                call_ref: key.into(),
                intent: BotIntent::Chat,
            },
        },
    )?;
    Ok(turn_id_for(&id.device_id()?, bot, key))
}

/// Decides on `a` and creates the ticket on `b`, returning its id.
fn dispatch(p: &mut Pair, proposal: &str, call_ref: String, draft: TicketDraft) -> Result<String> {
    p.first.append_bot(
        &p.a,
        &p.network,
        BotRecord::Decision {
            request: BotDecideRequest {
                bot_id: p.bot.clone(),
                proposal_id: proposal.into(),
                call_ref,
                decision: BotDecision::Dispatch,
                draft: Some(draft.clone()),
            },
        },
    )?;
    let call_ref = dispatch_ref(proposal);
    let target = p.b.device_id()?;
    let ticket_id = ticket_id_for(&target, &call_ref);
    p.second.append_entry(
        &p.b,
        &p.network,
        EntryBody::TicketCreated {
            ticket_id: ticket_id.clone(),
            call_ref,
            title: draft.title,
            prompt: draft.prompt,
            target_node: target,
            dispatcher: p.a.device_id()?,
            agent: draft.agent,
            model: None,
            effort: None,
            cwd: draft.cwd,
            isolation: None,
        },
    )?;
    pull(p)?;
    Ok(ticket_id)
}

fn pull(p: &mut Pair) -> Result<()> {
    let entries = p
        .second
        .ticket_entries_from(&p.network, &p.b.device_id()?, 1, 64)?;
    p.first.ingest_ticket_entries(&p.network, &entries)?;
    Ok(())
}

fn complete(p: &mut Pair, ticket_id: &str, finished_at_ms: i64) -> Result<()> {
    p.second.append_entry(
        &p.b,
        &p.network,
        EntryBody::TicketFinished {
            ticket_id: ticket_id.into(),
            outcome: TicketOutcome::Completed,
            result_text: "ok".into(),
            failure_reason: None,
            failure_kind: None,
            finished_at_ms,
        },
    )?;
    pull(p)
}

fn order(p: &Pair) -> Result<Vec<String>> {
    Ok(p.first
        .bot_thread(&p.network, &get(&p.bot))?
        .messages
        .into_iter()
        .filter(|m| m.role != BotRole::User)
        .map(|m| m.message_id)
        .collect())
}

#[test]
fn reports_follow_the_actions_that_caused_them_despite_clock_skew() -> Result<()> {
    let mut p = pair()?;
    let revision = p.first.bot_profile(&p.network, &p.bot)?.0.revision;
    let steps = vec![draft(&p.b, vec![]), draft(&p.b, vec![1])];
    p.first
        .append_bot(&p.a, &p.network, question(&p.bot, "draft"))?;
    let origin = answer(
        &mut p.first,
        &p.a,
        &p.network,
        &p.bot,
        "draft",
        steps.clone(),
    )?;
    let (one, two) = (proposal_id_for(&origin, 0), proposal_id_for(&origin, 1));

    let run = BotWork::RunPlan {
        proposal_id: one.clone(),
        revision: revision.clone(),
    };
    act(&mut p.first, &p.a, &p.network, &p.bot, "run", run)?;
    let run = answer(&mut p.first, &p.a, &p.network, &p.bot, "run", vec![])?;
    let first = dispatch(&mut p, &one, format!("plan-{one}"), steps[0].clone())?;
    complete(&mut p, &first, 1)?;
    assert_eq!(
        order(&p)?,
        [
            format!("reply-{origin}"),
            format!("reply-{run}"),
            format!("report-{first}")
        ]
    );

    let confirm = BotWork::Confirm {
        proposal_id: two.clone(),
        revision: revision.clone(),
    };
    let confirm = act(&mut p.first, &p.a, &p.network, &p.bot, "confirm", confirm)?;
    let second = dispatch(&mut p, &two, format!("review-{confirm}"), steps[1].clone())?;
    answer(&mut p.first, &p.a, &p.network, &p.bot, "confirm", vec![])?;
    let cancel = BotWork::Cancel {
        ticket_id: second.clone(),
        revision,
    };
    act(&mut p.first, &p.a, &p.network, &p.bot, "cancel", cancel)?;
    let cancel = answer(&mut p.first, &p.a, &p.network, &p.bot, "cancel", vec![])?;
    p.second.append_entry(
        &p.b,
        &p.network,
        EntryBody::TicketCancelled {
            ticket_id: second.clone(),
            cancelled_by: p.a.device_id()?,
            reason: None,
            cancelled_at_ms: 2,
        },
    )?;
    pull(&mut p)?;
    assert_eq!(
        order(&p)?,
        [
            format!("reply-{origin}"),
            format!("reply-{run}"),
            format!("report-{first}"),
            format!("reply-{confirm}"),
            format!("reply-{cancel}"),
            format!("report-{second}"),
        ]
    );
    Ok(())
}

#[test]
fn reports_sit_at_their_finish_time_and_stay_on_their_page() -> Result<()> {
    let mut p = pair()?;
    let card = draft(&p.b, vec![]);
    p.first
        .append_bot(&p.a, &p.network, question(&p.bot, "draft"))?;
    let origin = answer(
        &mut p.first,
        &p.a,
        &p.network,
        &p.bot,
        "draft",
        vec![card.clone()],
    )?;
    let proposal = proposal_id_for(&origin, 0);
    let ticket = dispatch(&mut p, &proposal, "button".into(), card)?;
    let mut later = Vec::new();
    for key in ["before", "after"] {
        p.first
            .append_bot(&p.a, &p.network, question(&p.bot, key))?;
        later.push(answer(&mut p.first, &p.a, &p.network, &p.bot, key, vec![])?);
    }
    let now = crate::clock::now_ms();
    p.first.connection.execute(
        "UPDATE bot_turns SET created_at_ms=? WHERE turn_id=?",
        params![now + 60_000, later[1]],
    )?;
    complete(&mut p, &ticket, now + 30_000)?;
    assert_eq!(
        order(&p)?,
        [
            format!("reply-{origin}"),
            format!("reply-{}", later[0]),
            format!("report-{ticket}"),
            format!("reply-{}", later[1]),
        ]
    );
    let mut req = get(&p.bot);
    req.limit = Some(2);
    let newest = p.first.bot_thread(&p.network, &req)?;
    assert_eq!(newest.messages.len(), 4);
    req.before = newest.next_before;
    let oldest = p.first.bot_thread(&p.network, &req)?;
    assert_eq!(oldest.messages[2].message_id, format!("report-{ticket}"));
    Ok(())
}

#[test]
fn restart_reports_an_interrupted_plan_once_without_resuming() -> Result<()> {
    let mut p = pair()?;
    let revision = p.first.bot_profile(&p.network, &p.bot)?.0.revision;
    let steps = vec![draft(&p.b, vec![]), draft(&p.b, vec![1])];
    p.first
        .append_bot(&p.a, &p.network, question(&p.bot, "draft"))?;
    let origin = answer(
        &mut p.first,
        &p.a,
        &p.network,
        &p.bot,
        "draft",
        steps.clone(),
    )?;
    let one = proposal_id_for(&origin, 0);
    let run = BotWork::RunPlan {
        proposal_id: one.clone(),
        revision,
    };
    let run = act(&mut p.first, &p.a, &p.network, &p.bot, "run", run)?;
    p.first
        .mark_active_plan(&p.network, &p.bot, &run, &origin)?;
    answer(&mut p.first, &p.a, &p.network, &p.bot, "run", vec![])?;
    let ticket = dispatch(&mut p, &one, format!("plan-{one}"), steps[0].clone())?;
    complete(&mut p, &ticket, 1)?;

    let heads = p.first.ticket_heads(&p.network)?;
    p.first.reconcile_bot_turns(&p.a, &p.network)?;
    p.first.reconcile_bot_turns(&p.a, &p.network)?;
    let author = p.a.device_id()?;
    assert_eq!(
        p.first.ticket_heads(&p.network)?[&author].0,
        heads[&author].0 + 1
    );
    let thread = p.first.bot_thread(&p.network, &get(&p.bot))?;
    let notice = thread
        .messages
        .iter()
        .find(|m| m.message_id == format!("reply-{run}"))
        .context("missing notice")?;
    assert_eq!(notice.content, PlanPause::Interrupted.message());
    assert_eq!(
        thread.messages[1].proposals[1].state,
        ProposalState::Pending
    );

    // A plan with nothing left to dispatch needs no notice.
    p.first.append_bot(
        &p.a,
        &p.network,
        BotRecord::Decision {
            request: BotDecideRequest {
                bot_id: p.bot.clone(),
                proposal_id: proposal_id_for(&origin, 1),
                call_ref: "drop".into(),
                decision: BotDecision::Dismiss,
                draft: None,
            },
        },
    )?;
    p.first
        .mark_active_plan(&p.network, &p.bot, &origin, &origin)?;
    let heads = p.first.ticket_heads(&p.network)?;
    p.first.reconcile_bot_turns(&p.a, &p.network)?;
    assert_eq!(p.first.ticket_heads(&p.network)?, heads);
    Ok(())
}

#[test]
fn restart_reports_a_plan_with_a_failed_step_as_stopped() -> Result<()> {
    let mut p = pair()?;
    let steps = vec![draft(&p.b, vec![]), draft(&p.b, vec![1])];
    p.first
        .append_bot(&p.a, &p.network, question(&p.bot, "draft"))?;
    let origin = answer(
        &mut p.first,
        &p.a,
        &p.network,
        &p.bot,
        "draft",
        steps.clone(),
    )?;
    p.first
        .mark_active_plan(&p.network, &p.bot, &origin, &origin)?;
    let one = proposal_id_for(&origin, 0);
    let ticket = dispatch(&mut p, &one, format!("plan-{one}"), steps[0].clone())?;
    p.second.append_entry(
        &p.b,
        &p.network,
        EntryBody::TicketCancelled {
            ticket_id: ticket,
            cancelled_by: p.b.device_id()?,
            reason: None,
            cancelled_at_ms: 1,
        },
    )?;
    pull(&mut p)?;
    p.first.reconcile_bot_turns(&p.a, &p.network)?;
    let thread = p.first.bot_thread(&p.network, &get(&p.bot))?;
    assert_eq!(thread.messages[1].content, PlanPause::Blocked.message());
    Ok(())
}

#[test]
fn an_interrupted_plan_reads_as_stopped_once_a_remote_step_fails() -> Result<()> {
    for automatic in [false, true] {
        let mut p = pair()?;
        let revision = p.first.bot_profile(&p.network, &p.bot)?.0.revision;
        let steps = vec![draft(&p.b, vec![]), draft(&p.b, vec![1])];
        p.first
            .append_bot(&p.a, &p.network, question(&p.bot, "draft"))?;
        let origin = answer(
            &mut p.first,
            &p.a,
            &p.network,
            &p.bot,
            "draft",
            steps.clone(),
        )?;
        let one = proposal_id_for(&origin, 0);
        let run = if automatic {
            origin.clone()
        } else {
            let work = BotWork::RunPlan {
                proposal_id: one.clone(),
                revision,
            };
            act(&mut p.first, &p.a, &p.network, &p.bot, "run", work)?;
            answer(&mut p.first, &p.a, &p.network, &p.bot, "run", vec![])?
        };
        p.first
            .mark_active_plan(&p.network, &p.bot, &run, &origin)?;
        let ticket = dispatch(&mut p, &one, format!("plan-{one}"), steps[0].clone())?;
        p.first.reconcile_bot_turns(&p.a, &p.network)?;
        let notice = |store: &Store, network: &str, bot: &str| -> Result<String> {
            Ok(store
                .bot_thread(network, &get(bot))?
                .messages
                .into_iter()
                .find(|m| m.message_id == format!("reply-{run}"))
                .context("missing notice")?
                .content)
        };
        assert_eq!(
            notice(&p.first, &p.network, &p.bot)?,
            PlanPause::Interrupted.message()
        );

        p.second.append_entry(
            &p.b,
            &p.network,
            EntryBody::TicketFinished {
                ticket_id: ticket,
                outcome: TicketOutcome::Failed,
                result_text: String::new(),
                failure_reason: Some("broken".into()),
                failure_kind: None,
                finished_at_ms: 1,
            },
        )?;
        pull(&mut p)?;
        let stopped = PlanPause::Blocked.message();
        assert_eq!(notice(&p.first, &p.network, &p.bot)?, stopped);
        let entries = p
            .first
            .ticket_entries_from(&p.network, &p.a.device_id()?, 1, 64)?;
        p.second.ingest_ticket_entries(&p.network, &entries)?;
        assert_eq!(notice(&p.second, &p.network, &p.bot)?, stopped);

        p.first.append_bot(
            &p.a,
            &p.network,
            BotRecord::Decision {
                request: BotDecideRequest {
                    bot_id: p.bot.clone(),
                    proposal_id: proposal_id_for(&origin, 1),
                    call_ref: "drop".into(),
                    decision: BotDecision::Dismiss,
                    draft: None,
                },
            },
        )?;
        assert_eq!(notice(&p.first, &p.network, &p.bot)?, stopped);
    }
    Ok(())
}
