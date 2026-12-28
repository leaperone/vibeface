use super::*;

fn journal(key: &ClientKey, entry: Entry) -> Result<Journal> {
    let ticket = Ticket::new(NodeLink::new(&entry.node_id, vec![], None)?, [7; 32])?;
    Ok(Journal {
        device_id: key.device_id().into(),
        entry,
        link: Zeroizing::new(ticket.encode()?),
        name: "fixture client".into(),
        join_id: invite_id(&ticket.invite_hash())?,
        nonce: Zeroizing::new("12".repeat(32)),
        admin: None,
        request: vec![],
        sent: true,
        joined: None,
        terminal: false,
    })
}

fn journal_with_request(key: &ClientKey, entry: Entry) -> Result<Journal> {
    let mut journal = journal(key, entry)?;
    let ticket = Ticket::from_link(&journal.link)?;
    journal.request = serde_json::to_vec(&json!({
        "id": format!("join-{}", journal.join_id),
        "method": "join",
        "params": {
            "secret": hex::encode(ticket.secret),
            "public_key": key.device_id(),
            "kind": "client",
            "name": journal.name,
            "commit": join_commit(key.device_id(), &journal.nonce)?,
        }
    }))?;
    Ok(journal)
}

enum MockReply {
    Result(Value),
    Refuse(&'static str),
    Drop,
}

fn unenrolled_auth() -> Value {
    json!({"principal": null, "initialized": true, "revoked": false})
}

async fn serve_connection<F>(
    listener: &tokio::net::TcpListener,
    node: &Identity,
    expected_device: &str,
    mut handler: F,
) -> Result<Vec<String>>
where
    F: FnMut(&[u8], &Value) -> Result<MockReply>,
{
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    use vibeface_secure::Handshake;

    let (stream, _) = listener.accept().await?;
    let mut socket = tokio_tungstenite::accept_async(stream).await?;
    assert!(matches!(
        socket.next().await.context("missing preface")??,
        Message::Text(_)
    ));
    let mut handshake = Handshake::signed(false, node, None, PROLOGUE)?;
    handshake.read(
        &socket
            .next()
            .await
            .context("missing handshake")??
            .into_data(),
    )?;
    socket
        .send(Message::Binary(handshake.write(&[])?.into()))
        .await?;
    handshake.read(
        &socket
            .next()
            .await
            .context("missing client proof")??
            .into_data(),
    )?;
    assert_eq!(handshake.remote_id().as_deref(), Some(expected_device));
    let mut channel = handshake.finish()?;
    let mut methods = Vec::new();
    while let Some(frame) = socket.next().await {
        let frame = match frame {
            Ok(Message::Close(_)) => break,
            Ok(frame) => frame,
            Err(_) => break,
        };
        let Some(plain) = channel.open_record(&frame.into_data())? else {
            continue;
        };
        let request: Value = serde_json::from_slice(&plain)?;
        let method = request["method"]
            .as_str()
            .context("request method missing")?
            .to_owned();
        methods.push(method);
        let response = match handler(&plain, &request)? {
            MockReply::Result(result) => json!({"id": request["id"], "result": result}),
            MockReply::Refuse(error) => json!({"id": request["id"], "error": error}),
            MockReply::Drop => break,
        };
        for record in channel.seal_message(&serde_json::to_vec(&response)?)? {
            socket.send(Message::Binary(record.into())).await?;
        }
    }
    Ok(methods)
}

fn reply(key: &ClientKey, journal: &Journal, status: &str) -> Result<Value> {
    Ok(json!({
        "join_id":journal.join_id,
        "invite_id":journal.join_id,
        "device_id":key.device_id(),
        "commit":join_commit(key.device_id(), &journal.nonce)?,
        "status":status,
        "admin_nonce":"fixture manager nonce",
        "joiner_nonce":journal.nonce.as_str(),
    }))
}

#[test]
fn withdrawal_receipts_bind_the_original_request_and_omit_nonces() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("withdraw-receipt-{}", uuid::Uuid::new_v4()));
    let key = ClientKey::create(&dir, "fixture client passphrase")?;
    let journal = journal(
        &key,
        Entry {
            origin: "http://127.0.0.1:9".into(),
            node_id: Identity::generate()?.device_id(),
        },
    )?;
    for status in ["withdrawn", "expired", "rejected", "joined"] {
        assert_eq!(
            journal.withdrawal_receipt(&key, &reply(&key, &journal, status)?)?,
            json!({"join_id":journal.join_id,"status":status})
        );
    }
    for field in ["join_id", "invite_id", "device_id", "commit"] {
        let mut wrong = reply(&key, &journal, "withdrawn")?;
        wrong[field] = "another request".into();
        assert!(journal.withdrawal_receipt(&key, &wrong).is_err());
    }
    for status in ["pending", "confirming", "unknown"] {
        assert!(
            journal
                .withdrawal_receipt(&key, &reply(&key, &journal, status)?)
                .is_err()
        );
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn withdrawal_requires_a_saved_submitted_request_without_creating_one() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("withdraw-unsent-{}", uuid::Uuid::new_v4()));
    let key = ClientKey::create(&dir, "fixture client passphrase")?;
    assert!(
        Enrollment::withdraw_pending(&key)
            .await
            .unwrap_err()
            .to_string()
            .contains("no saved enrollment")
    );
    assert!(!Enrollment::pending(&key));
    let mut journal = journal(
        &key,
        Entry {
            origin: "http://127.0.0.1:9".into(),
            node_id: Identity::generate()?.device_id(),
        },
    )?;
    journal.sent = false;
    journal.save(&key)?;
    let original = std::fs::read(dir.join(FILE))?;
    assert!(
        Enrollment::withdraw_pending(&key)
            .await
            .unwrap_err()
            .to_string()
            .contains("never submitted")
    );
    assert_eq!(std::fs::read(dir.join(FILE))?, original);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn lost_withdrawal_reply_retains_the_original_id_and_reports_an_approval_race() -> Result<()>
{
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    use vibeface_secure::Handshake;

    for status in ["withdrawn", "joined"] {
        let dir = std::env::temp_dir().join(format!("withdraw-retry-{}", uuid::Uuid::new_v4()));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        let original = std::fs::read(dir.join(FILE))?;
        let original_id = journal.join_id.clone();
        let expected_device = key.device_id().to_owned();
        let expected_params = json!({"join_id":original_id});
        let result = reply(&key, &journal, status)?;
        let serving = tokio::spawn(async move {
            for attempt in 0..2 {
                let (stream, _) = listener.accept().await?;
                let mut socket = tokio_tungstenite::accept_async(stream).await?;
                assert!(matches!(
                    socket.next().await.context("missing preface")??,
                    Message::Text(_)
                ));
                let mut handshake = Handshake::signed(false, &node, None, PROLOGUE)?;
                handshake.read(
                    &socket
                        .next()
                        .await
                        .context("missing handshake")??
                        .into_data(),
                )?;
                socket
                    .send(Message::Binary(handshake.write(&[])?.into()))
                    .await?;
                handshake.read(
                    &socket
                        .next()
                        .await
                        .context("missing client proof")??
                        .into_data(),
                )?;
                assert_eq!(
                    handshake.remote_id().as_deref(),
                    Some(expected_device.as_str())
                );
                let mut channel = handshake.finish()?;
                loop {
                    let frame = socket.next().await.context("missing withdrawal")??;
                    let Some(plain) = channel.open_record(&frame.into_data())? else {
                        continue;
                    };
                    let request: Value = serde_json::from_slice(&plain)?;
                    assert_eq!(request["method"], "join_withdraw", "never resubmit join");
                    assert_eq!(request["params"], expected_params);
                    if attempt != 0 {
                        let response = json!({"id":request["id"],"result":result});
                        for record in channel.seal_message(&serde_json::to_vec(&response)?)? {
                            socket.send(Message::Binary(record.into())).await?;
                        }
                    }
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        });
        assert!(Enrollment::withdraw_pending(&key).await.is_err());
        assert_eq!(
            std::fs::read(dir.join(FILE))?,
            original,
            "unknown preserves the journal byte for byte"
        );
        assert_eq!(
            Enrollment::withdraw_pending(&key).await?,
            json!({"join_id":original_id,"status":status})
        );
        serving.await??;
        let saved = Journal::load(&key)?;
        assert_eq!(saved.join_id, original_id);
        assert_eq!(saved.terminal, status == "withdrawn");
        assert!(
            saved.joined.is_none() && key.network_id().is_none(),
            "a race never installs unverified membership"
        );
        if status == "joined" {
            assert_eq!(std::fs::read(dir.join(FILE))?, original);
        }
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn resume_submits_exact_saved_request_when_process_died_before_reaching_server() -> Result<()>
{
    let dir =
        std::env::temp_dir().join(format!("resume-lost-before-send-{}", uuid::Uuid::new_v4()));
    let key = ClientKey::create(&dir, "fixture client passphrase")?;
    let node = Identity::generate()?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let journal = journal_with_request(
        &key,
        Entry {
            origin: format!("http://{}", listener.local_addr()?),
            node_id: node.device_id(),
        },
    )?;
    journal.save(&key)?;
    assert!(Enrollment::discard_finished(&key).is_err());

    let expected_device = key.device_id().to_owned();
    let expected_id = journal.join_id.clone();
    let expected_nonce = journal.nonce.clone();
    let expected_request = journal.request.clone();
    let pending_reply = reply(&key, &journal, "pending")?;
    let serving =
        tokio::spawn(async move {
            let mut submitted = false;
            serve_connection(&listener, &node, &expected_device, |raw, request| {
                match request["method"].as_str() {
                    Some("join_status") if !submitted => {
                        assert_eq!(request["params"], json!({"join_id": expected_id}));
                        Ok(MockReply::Refuse("join request belongs to another device"))
                    }
                    Some("join_status") => {
                        assert_eq!(request["params"], json!({"join_id": expected_id}));
                        Ok(MockReply::Result(pending_reply.clone()))
                    }
                    Some("authenticate") => Ok(MockReply::Result(unenrolled_auth())),
                    Some("join_check") => Ok(MockReply::Result(json!({"invite": "open"}))),
                    Some("join") => {
                        assert_eq!(
                            raw,
                            expected_request.as_slice(),
                            "resume must submit the exact saved idempotent join bytes"
                        );
                        submitted = true;
                        Ok(MockReply::Result(pending_reply.clone()))
                    }
                    other => bail!("unexpected method: {other:?}"),
                }
            })
            .await
        });

    let mut enrollment = Enrollment::resume(&key).await?;
    assert_eq!(enrollment.join_id, journal.join_id);
    assert!(matches!(enrollment.poll().await?, Progress::Waiting));
    enrollment.session.connection.close();
    drop(enrollment);

    let methods = serving.await??;
    assert_eq!(
        methods,
        vec![
            "join_status",
            "authenticate",
            "join_check",
            "join",
            "join_status"
        ]
    );
    let saved = Journal::load(&key)?;
    assert_eq!(saved.join_id, journal.join_id);
    assert_eq!(saved.nonce.as_str(), expected_nonce.as_str());
    assert_eq!(saved.request, journal.request);
    assert!(saved.sent && !saved.terminal && saved.joined.is_none());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn resume_reuses_submitted_join_after_lost_receipt_without_repeating_write() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("resume-lost-receipt-{}", uuid::Uuid::new_v4()));
    let key = ClientKey::create(&dir, "fixture client passphrase")?;
    let node = Identity::generate()?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let ticket = Ticket::new(NodeLink::new(&node.device_id(), vec![], None)?, [9; 32])?;
    let link = ticket.encode()?;
    let expected_device = key.device_id().to_owned();
    let expected_id = invite_id(&ticket.invite_hash())?;

    let serving = tokio::spawn(async move {
        let mut stored_commit: Option<String> = None;
        let first = serve_connection(&listener, &node, &expected_device, |_raw, request| {
            match request["method"].as_str() {
                Some("authenticate") => Ok(MockReply::Result(unenrolled_auth())),
                Some("join_check") => Ok(MockReply::Result(json!({"invite": "open"}))),
                Some("join") => {
                    stored_commit = request["params"]["commit"].as_str().map(str::to_owned);
                    Ok(MockReply::Drop)
                }
                other => bail!("unexpected first-connection method: {other:?}"),
            }
        })
        .await?;
        let commit = stored_commit.context("initial join never reached server")?;
        let pending_reply = json!({
            "join_id": expected_id,
            "invite_id": expected_id,
            "device_id": expected_device,
            "commit": commit,
            "status": "pending",
        });
        let second = serve_connection(&listener, &node, &expected_device, |_raw, request| {
            match request["method"].as_str() {
                Some("join_status") => {
                    assert_eq!(request["params"], json!({"join_id": expected_id}));
                    Ok(MockReply::Result(pending_reply.clone()))
                }
                other => bail!("must not repeat join or check on resolved status: {other:?}"),
            }
        })
        .await?;
        Ok::<_, anyhow::Error>((first, second))
    });

    assert!(
        Enrollment::start(&key, &origin, &link, "fixture client")
            .await
            .is_err()
    );
    assert!(Enrollment::pending(&key));
    assert!(Enrollment::discard_finished(&key).is_err());
    let saved_after_loss = Journal::load(&key)?;
    assert!(saved_after_loss.sent && !saved_after_loss.terminal);

    let mut enrollment = Enrollment::resume(&key).await?;
    assert_eq!(enrollment.join_id, saved_after_loss.join_id);
    assert!(matches!(enrollment.poll().await?, Progress::Waiting));
    enrollment.session.connection.close();
    drop(enrollment);

    let (first_methods, second_methods) = serving.await??;
    assert_eq!(first_methods, vec!["authenticate", "join_check", "join"]);
    assert_eq!(second_methods, vec!["join_status", "join_status"]);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn resume_marks_used_by_other_and_expired_enrollments_terminal_for_discard() -> Result<()> {
    for (invite_state, refusal, expected_err) in [
        (
            "used",
            "join request belongs to another device",
            "already been used",
        ),
        ("expired", "join request not found", "has expired"),
    ] {
        let dir =
            std::env::temp_dir().join(format!("resume-{invite_state}-{}", uuid::Uuid::new_v4()));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal_with_request(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        assert!(Enrollment::discard_finished(&key).is_err());

        let expected_device = key.device_id().to_owned();
        let serving = tokio::spawn(async move {
            serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => Ok(MockReply::Refuse(refusal)),
                    Some("authenticate") => Ok(MockReply::Result(unenrolled_auth())),
                    Some("join_check") => Ok(MockReply::Result(json!({"invite": invite_state}))),
                    other => bail!("must not submit join for ended invite: {other:?}"),
                }
            })
            .await
        });

        let error = Enrollment::resume(&key).await.err().context("must fail")?;
        assert!(
            error.to_string().contains(expected_err),
            "unexpected error for {invite_state}: {error:#}"
        );
        let methods = serving.await??;
        assert_eq!(methods, vec!["join_status", "authenticate", "join_check"]);

        let saved = Journal::load(&key)?;
        assert_eq!(saved.join_id, journal.join_id);
        assert!(saved.terminal);
        assert!(
            Enrollment::resume(&key)
                .await
                .err()
                .context("terminal resume must fail")?
                .to_string()
                .contains("enrollment already ended")
        );
        Enrollment::discard_finished(&key)?;
        assert!(!Enrollment::pending(&key));
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn resume_never_retries_or_discards_on_transport_failure_stale_reply_or_approval_race()
-> Result<()> {
    // 1. Transport drop during join_status: no join_check, no join, journal unchanged.
    {
        let dir =
            std::env::temp_dir().join(format!("resume-transport-drop-{}", uuid::Uuid::new_v4()));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal_with_request(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        let original = std::fs::read(dir.join(FILE))?;
        let expected_device = key.device_id().to_owned();
        let serving = tokio::spawn(async move {
            serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => Ok(MockReply::Drop),
                    other => bail!("unexpected method after transport drop: {other:?}"),
                }
            })
            .await
        });
        assert!(Enrollment::resume(&key).await.is_err());
        assert_eq!(serving.await??, vec!["join_status"]);
        assert_eq!(std::fs::read(dir.join(FILE))?, original);
        assert!(Enrollment::discard_finished(&key).is_err());
        std::fs::remove_dir_all(dir)?;
    }

    // 2. Stale / mismatched join_status reply: no join, journal unchanged.
    {
        let dir = std::env::temp_dir().join(format!("resume-stale-reply-{}", uuid::Uuid::new_v4()));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal_with_request(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        let original = std::fs::read(dir.join(FILE))?;
        let mut wrong = reply(&key, &journal, "pending")?;
        wrong["commit"] = "00".repeat(32).into();
        let expected_device = key.device_id().to_owned();
        let serving = tokio::spawn(async move {
            serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => Ok(MockReply::Result(wrong.clone())),
                    other => bail!("unexpected method on stale reply: {other:?}"),
                }
            })
            .await
        });
        assert!(Enrollment::resume(&key).await.is_err());
        assert_eq!(serving.await??, vec!["join_status"]);
        assert_eq!(std::fs::read(dir.join(FILE))?, original);
        assert!(Enrollment::discard_finished(&key).is_err());
        std::fs::remove_dir_all(dir)?;
    }

    // 3. Approval race: join_status reports joined, or join_status is refused while
    // authenticate reports an active principal. Neither discards nor repeats join.
    {
        let dir =
            std::env::temp_dir().join(format!("resume-approval-race-{}", uuid::Uuid::new_v4()));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal_with_request(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        let original = std::fs::read(dir.join(FILE))?;
        let joined_reply = reply(&key, &journal, "joined")?;
        let expected_device = key.device_id().to_owned();
        let serving = tokio::spawn(async move {
            let first = serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => Ok(MockReply::Result(joined_reply.clone())),
                    other => bail!("must not resubmit on joined status: {other:?}"),
                }
            })
            .await?;
            let second = serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => {
                        Ok(MockReply::Refuse("join request belongs to another device"))
                    }
                    Some("authenticate") => Ok(MockReply::Result(json!({
                        "principal": {"device_id": expected_device},
                        "revoked": false,
                    }))),
                    other => {
                        bail!("must not check or resubmit for existing member: {other:?}")
                    }
                }
            })
            .await?;
            Ok::<_, anyhow::Error>((first, second))
        });

        let enrollment = Enrollment::resume(&key).await?;
        assert!(key.network_id().is_none());
        assert_eq!(std::fs::read(dir.join(FILE))?, original);
        enrollment.session.connection.close();
        drop(enrollment);

        let error = Enrollment::resume(&key)
            .await
            .err()
            .context("member refusal expected")?;
        assert!(error.to_string().contains("already a member"));
        assert_eq!(std::fs::read(dir.join(FILE))?, original);
        assert!(Enrollment::discard_finished(&key).is_err());

        let (first, second) = serving.await??;
        assert_eq!(first, vec!["join_status"]);
        assert_eq!(second, vec!["join_status", "authenticate"]);
        std::fs::remove_dir_all(dir)?;
    }

    Ok(())
}

#[tokio::test]
async fn resumed_join_refusal_keeps_open_invite_resumable_and_closes_used_invite() -> Result<()> {
    for (post_refusal_invite, expect_terminal) in [("open", false), ("used", true)] {
        let dir = std::env::temp_dir().join(format!(
            "resume-join-refusal-{post_refusal_invite}-{}",
            uuid::Uuid::new_v4()
        ));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal_with_request(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        let expected_device = key.device_id().to_owned();
        let serving = tokio::spawn(async move {
            let mut checks = 0;
            serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => {
                        Ok(MockReply::Refuse("join request belongs to another device"))
                    }
                    Some("authenticate") => Ok(MockReply::Result(unenrolled_auth())),
                    Some("join_check") => {
                        checks += 1;
                        let state = if checks == 1 {
                            "open"
                        } else {
                            post_refusal_invite
                        };
                        Ok(MockReply::Result(json!({"invite": state})))
                    }
                    Some("join") => Ok(MockReply::Refuse("join refused")),
                    other => bail!("unexpected method: {other:?}"),
                }
            })
            .await
        });

        assert!(Enrollment::resume(&key).await.is_err());
        let methods = serving.await??;
        assert_eq!(
            methods,
            vec![
                "join_status",
                "authenticate",
                "join_check",
                "join",
                "join_check"
            ]
        );
        let saved = Journal::load(&key)?;
        assert_eq!(saved.terminal, expect_terminal);
        assert_eq!(Enrollment::discard_finished(&key).is_ok(), expect_terminal);
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn poll_closes_terminal_on_refused_used_invite_and_retains_on_transport_error() -> Result<()>
{
    for transport_drop in [true, false] {
        let dir = std::env::temp_dir().join(format!(
            "poll-closure-{transport_drop}-{}",
            uuid::Uuid::new_v4()
        ));
        let key = ClientKey::create(&dir, "fixture client passphrase")?;
        let node = Identity::generate()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let journal = journal_with_request(
            &key,
            Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: node.device_id(),
            },
        )?;
        journal.save(&key)?;
        let original = std::fs::read(dir.join(FILE))?;
        let pending_reply = reply(&key, &journal, "pending")?;
        let expected_device = key.device_id().to_owned();
        let serving = tokio::spawn(async move {
            let mut status_calls = 0;
            serve_connection(&listener, &node, &expected_device, |_raw, request| {
                match request["method"].as_str() {
                    Some("join_status") => {
                        status_calls += 1;
                        if status_calls == 1 {
                            Ok(MockReply::Result(pending_reply.clone()))
                        } else if transport_drop {
                            Ok(MockReply::Drop)
                        } else {
                            Ok(MockReply::Refuse("join request belongs to another device"))
                        }
                    }
                    Some("authenticate") if !transport_drop => {
                        Ok(MockReply::Result(unenrolled_auth()))
                    }
                    Some("join_check") if !transport_drop => {
                        Ok(MockReply::Result(json!({"invite": "used"})))
                    }
                    other => bail!("unexpected poll method: {other:?}"),
                }
            })
            .await
        });

        let mut enrollment = Enrollment::resume(&key).await?;
        assert!(enrollment.poll().await.is_err());
        enrollment.session.connection.close();
        drop(enrollment);

        let methods = serving.await??;
        if transport_drop {
            assert_eq!(methods, vec!["join_status", "join_status"]);
            assert_eq!(std::fs::read(dir.join(FILE))?, original);
            assert!(Enrollment::discard_finished(&key).is_err());
        } else {
            assert_eq!(
                methods,
                vec!["join_status", "join_status", "authenticate", "join_check"]
            );
            assert!(Journal::load(&key)?.terminal);
            Enrollment::discard_finished(&key)?;
            assert!(!Enrollment::pending(&key));
        }
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}
