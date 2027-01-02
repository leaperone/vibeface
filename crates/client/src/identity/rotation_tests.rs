use super::*;
use crate::test_support::{receive, send, server};
use vibeface_secure::membership::Genesis;

#[tokio::test]
async fn rotation_preserves_members_and_saved_replacement_after_lost_acknowledgement() -> Result<()>
{
    let dir = std::env::temp_dir().join(format!("native-rotation-{}", uuid::Uuid::new_v4()));
    let mut key = ClientKey::create(&dir, "client password")?;
    let root = Identity::generate()?;
    let manager = Identity::generate()?;
    let node = Identity::generate()?;
    let mut state = NetworkState::new(Genesis::create(
        &root,
        Member::client(&manager, "manager", true)?,
        Member::node(&node, "node")?,
    )?)?;
    state.events.push(
        GovernanceEvent::unsigned(
            &state.project()?,
            &manager.device_id(),
            GovernanceAction::Grant {
                member: Member::client(&key.identity, "ordinary member", false)?,
            },
        )?
        .sign(&manager)?,
    );
    let before = state.project()?.members;
    let client_id = key.device_id().to_owned();
    let old_file = dir.join("old-recovery.json");
    let material = RecoveryMaterial {
        version: 1,
        network_id: state.genesis.network_id.clone(),
        root_secret_key: Zeroizing::new(root.secret_hex()),
        genesis: state.genesis.clone(),
        checkpoints: state.checkpoints.clone(),
        events: state.events.clone(),
    };
    durable::publish_new(&old_file, &recovery_file_bytes(&material, "old password")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let entry = Entry {
        origin: format!("http://{}", listener.local_addr()?),
        node_id: node.device_id(),
    };
    key.remember(&state.genesis.network_id, entry.clone())?;
    let task = tokio::spawn(async move {
        let (mut socket, mut channel) = server(&listener, &node).await?;
        let request = receive(&mut socket, &mut channel).await?;
        assert_eq!(request["method"], "directory");
        send(
            &mut socket,
            &mut channel,
            json!({"id":request["id"],"result":{"state":state,"now_ms":now_ms()}}),
        )
        .await?;
        socket.close(None).await?;
        let (mut socket, mut channel) = server(&listener, &node).await?;
        let request = receive(&mut socket, &mut channel).await?;
        assert_eq!(request["method"], "recover");
        let received: NetworkState = serde_json::from_value(request["params"].clone())?;
        let checkpoint = received.checkpoints.last().context("rotation checkpoint")?;
        assert!(checkpoint.directory.is_none());
        let view = received.project()?;
        assert_eq!(view.members, before);
        assert!(!view.client(&client_id)?.manage);
        let new_root = view.recovery_key.clone();
        socket.close(None).await?;
        let (mut socket, mut channel) = server(&listener, &node).await?;
        let request = receive(&mut socket, &mut channel).await?;
        assert_eq!(
            request["method"], "authenticate",
            "lost acknowledgement must reconcile, never resubmit recover"
        );
        send(&mut socket, &mut channel, json!({"id":request["id"],"result":{"network_id":received.genesis.network_id,"state":received,"now_ms":now_ms()}})).await?;
        Ok::<_, anyhow::Error>(new_root)
    });
    let replacement = dir.join("new-recovery.json");
    let mut plan = prepare_key_rotation(
        &key,
        &old_file,
        "old password",
        &replacement,
        "new password",
    )
    .await?;
    assert_eq!(plan.state(), IdentityOperationState::Prepared);
    assert!(plan.recovery_members().is_none());
    assert!(
        plan.validate_recovery_intent(&entry, &replacement, "ordinary member", None)
            .is_err(),
        "a pending key rotation cannot be retried as a member recovery"
    );
    let backup = read_recovery_file(&replacement, "new password")?;
    assert!(read_recovery_file(&replacement, "old password").is_err());
    let saved = std::fs::read(&replacement)?;
    plan.submit(&mut key).await?;
    assert_eq!(plan.state(), IdentityOperationState::Applied);
    assert_eq!(
        Identity::from_secret_hex(&backup.root_secret_key)?.device_id(),
        task.await??
    );
    assert_eq!(std::fs::read(&replacement)?, saved);
    drop(plan);
    let reopened = IdentityPlan::load(&key, "new password")?;
    assert_eq!(reopened.state(), IdentityOperationState::Applied);
    reopened.discard()?;
    assert!(replacement.exists());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

struct Fixture {
    dir: PathBuf,
    key: ClientKey,
    root: Identity,
    node: Identity,
    state: NetworkState,
    listener: tokio::net::TcpListener,
}

async fn fixture() -> Result<Fixture> {
    let dir = std::env::temp_dir().join(format!("native-governance-{}", uuid::Uuid::new_v4()));
    let mut key = ClientKey::create(&dir, "client password")?;
    let root = Identity::generate()?;
    let node = Identity::generate()?;
    let state = NetworkState::new(Genesis::create(
        &root,
        Member::client(&key.identity, "desktop", true)?,
        Member::node(&node, "node")?,
    )?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    key.remember(
        &state.genesis.network_id,
        Entry {
            origin: format!("http://{}", listener.local_addr()?),
            node_id: node.device_id(),
        },
    )?;
    Ok(Fixture {
        dir,
        key,
        root,
        node,
        state,
        listener,
    })
}

enum Step {
    Read,
    /// Takes the write, applies it when `lands`, and drops the channel without replying.
    Lose(&'static str, bool),
    Apply(&'static str),
}

/// Serves `steps` in order over as many channels as the client opens.
fn serve(
    listener: tokio::net::TcpListener,
    node: Identity,
    mut state: NetworkState,
    steps: Vec<Step>,
) -> tokio::task::JoinHandle<Result<NetworkState>> {
    tokio::spawn(async move {
        let mut open = None;
        for step in steps {
            if open.is_none() {
                open = Some(server(&listener, &node).await?);
            }
            let (socket, channel) = open.as_mut().context("channel")?;
            let request = receive(socket, channel).await?;
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let (expected, lands, replies) = match step {
                Step::Read => (method.as_str(), false, true),
                Step::Lose(expected, lands) => (expected, lands, false),
                Step::Apply(expected) => (expected, true, true),
            };
            assert_eq!(method, expected);
            if lands {
                if method == "recover" {
                    state = serde_json::from_value(request["params"].clone())?;
                } else {
                    state.append(serde_json::from_value(request["params"]["event"].clone())?)?;
                }
            }
            if replies {
                send(socket, channel, json!({"id":request["id"],"result":{"network_id":state.genesis.network_id,"state":state,"now_ms":now_ms(),"recovery_since_ms":7}})).await?;
            } else {
                socket.close(None).await?;
                open = None;
            }
        }
        Ok(state)
    })
}

#[tokio::test]
async fn recovery_decisions_bind_to_the_shown_checkpoint_and_settle_lost_replies() -> Result<()> {
    for (approve, lands, replies) in [
        (true, true, true),
        (false, true, false),
        (true, true, false),
        (true, false, false),
        (false, false, false),
    ] {
        let Fixture {
            dir,
            key,
            root,
            node,
            mut state,
            listener,
        } = fixture().await?;
        let now = now_ms() as u64;
        let members = state.project_at(now)?.members;
        let checkpoint = RootCheckpoint::recovery(
            &state,
            &root,
            &Identity::generate()?.device_id(),
            members,
            vec![],
            now,
        )?;
        state.recover_at(checkpoint.clone(), now)?;
        let method = if approve { "approve_recovery" } else { "veto" };
        let mut steps = vec![Step::Read, Step::Read];
        if replies {
            steps.push(Step::Apply(method));
        } else {
            steps.extend([Step::Lose(method, lands), Step::Read]);
        }
        let task = serve(listener, node, state, steps);
        let mut session = key.connect(None).await?;
        let other = "8".repeat(64);
        let refused = session.decide_recovery(&other, approve).await;
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("no longer waiting")
        );
        let decided = session.decide_recovery(&checkpoint.hash()?, approve).await;
        assert_eq!(decided.is_ok(), lands, "{method}: {decided:?}");
        task.await??;
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_revoke_reply_is_settled_from_the_signed_directory() -> Result<()> {
    for lands in [true, false] {
        let Fixture {
            dir,
            key,
            node,
            mut state,
            listener,
            ..
        } = fixture().await?;
        let phone = Identity::generate()?;
        let grant = GovernanceEvent::unsigned(
            &state.project()?,
            key.device_id(),
            GovernanceAction::Grant {
                member: Member::client(&phone, "phone", true)?,
            },
        )?
        .sign(&key.identity)?;
        state.append(grant)?;
        let task = serve(
            listener,
            node,
            state,
            vec![
                Step::Read,
                Step::Read,
                Step::Lose("revoke", lands),
                Step::Read,
            ],
        );
        let mut session = key.connect(None).await?;
        assert_eq!(session.revoke(&phone.device_id()).await.is_ok(), lands);
        task.await??;
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn an_unrecorded_rotation_finishes_with_its_original_request() -> Result<()> {
    let Fixture {
        dir,
        mut key,
        root,
        node,
        state,
        listener,
    } = fixture().await?;
    let old_file = dir.join("old.json");
    write_recovery_file(
        &old_file,
        &RecoveryMaterial {
            version: 1,
            network_id: state.genesis.network_id.clone(),
            root_secret_key: Zeroizing::new(root.secret_hex()),
            genesis: state.genesis.clone(),
            checkpoints: vec![],
            events: vec![],
        },
        "old password",
    )?;
    let task = tokio::spawn(async move {
        let mut sent = Vec::new();
        let mut state = state;
        for step in 0..5 {
            let (mut socket, mut channel) = server(&listener, &node).await?;
            let request = receive(&mut socket, &mut channel).await?;
            if step == 1 || step == 4 {
                assert_eq!(request["method"], "recover");
                sent.push(request.clone());
            } else {
                assert!(matches!(
                    request["method"].as_str(),
                    Some("directory" | "authenticate")
                ));
            }
            if step == 4 {
                state = serde_json::from_value(request["params"].clone())?;
            }
            if step != 1 {
                send(&mut socket, &mut channel, json!({"id":request["id"],"result":{"network_id":state.genesis.network_id,"state":state,"now_ms":now_ms()}})).await?;
            }
            let _ = socket.close(None).await;
        }
        Ok::<_, anyhow::Error>(sent)
    });
    let replacement = dir.join("new.json");
    let mut plan = prepare_key_rotation(
        &key,
        &old_file,
        "old password",
        &replacement,
        "new password",
    )
    .await?;
    assert!(plan.finish_rotation(&mut key).await.is_err());
    assert_eq!(plan.state(), IdentityOperationState::Unknown);
    drop(plan);
    let mut plan = IdentityPlan::load(&key, "new password")?;
    assert_eq!(
        plan.finish_rotation(&mut key).await?,
        IdentityOperationState::Applied
    );
    let sent = task.await??;
    assert_eq!(sent[0], sent[1]);
    plan.discard()?;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
