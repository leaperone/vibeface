use super::*;
use crate::model::bots::{BotRecord, bot_id_for};
use vibeface_protocol::bots::BotCreateRequest;

struct TestDirectory(PathBuf);
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn peer() -> Result<(Arc<Runtime>, TestDirectory)> {
    let dir = TestDirectory(std::env::temp_dir().join(format!("vf-pull-{}", uuid::Uuid::new_v4())));
    config::private_dir(&dir.0)?;
    let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![], false);
    cfg.web_enabled = false;
    cfg.network.bind = Some("127.0.0.1:0".parse()?);
    cfg.network.mesh.enabled = false;
    config::private_write(
        &dir.0.join("data-epoch.json"),
        &serde_json::to_vec(&json!({"data_epoch": config::DATA_EPOCH}))?,
    )?;
    config::private_write(
        &dir.0.join("identity.json"),
        &serde_json::to_vec(&LocalIdentity::generate())?,
    )?;
    cfg.save(&dir.0)?;
    let node = Arc::new(Runtime::open(&dir.0).await?);
    // No background sync loop. Only the explicit round below can advance the receiver.
    node.start_network().await?;
    Ok((node, dir))
}

#[tokio::test]
#[ignore = "real loopback QUIC and more signed entries than one pull can carry"]
async fn a_round_left_behind_pulls_again_without_waiting_for_hello() -> Result<()> {
    let (sender, _sender_dir) = peer().await?;
    let (receiver, _receiver_dir) = peer().await?;
    let author = sender.identity.device_id()?;
    let state = sender
        .identity
        .sign_network_fixture(1, vec![author.clone(), receiver.identity.device_id()?])?;
    let net = state.genesis.network_id.clone();
    sender.install_membership(state.clone()).await?;
    receiver.install_membership(state).await?;
    receiver.net()?.learn(&sender.net()?.addr()).await;
    let identity = sender.identity.clone();
    let network = net.clone();
    let last_id = sender
        .store
        .call("test.backlog", move |store| {
            let mut last = String::new();
            for i in 0..=crate::store::MAX_PULL_ENTRIES {
                let call_ref = format!("bot-{i}");
                last = bot_id_for(&network, &call_ref);
                let entry = store.append_bot(
                    &identity,
                    &network,
                    BotRecord::Profile {
                        bot_id: last.clone(),
                        version: 1,
                        previous: None,
                        config: BotCreateRequest {
                            name: format!("Helper {i}"),
                            call_ref,
                            ..Default::default()
                        },
                    },
                )?;
                assert!(entry.is_some());
            }
            Ok(last)
        })
        .await?;

    let result = async {
        let changed =
            tokio::time::timeout(HELLO_INTERVAL / 2, receiver.sync_peer_events(&net, &author))
                .await??;
        assert!(changed);
        assert!(!receiver.sync_peer_events(&net, &author).await?);
        receiver
            .store
            .read("test.caught_up", move |store| {
                let head = store.ticket_heads(&net)?[&author].0;
                assert_eq!(head as usize, crate::store::MAX_PULL_ENTRIES + 1);
                assert_eq!(
                    store.bot_profile(&net, &last_id)?.0.name,
                    format!("Helper {}", crate::store::MAX_PULL_ENTRIES)
                );
                assert!(store.running_ticket_ids()?.is_empty());
                Ok(())
            })
            .await
    }
    .await;
    receiver.shutdown().await;
    sender.shutdown().await;
    result
}

#[tokio::test]
#[ignore = "requires real loopback QUIC"]
async fn remote_receipt_makes_signed_ticket_readable_without_replaying_work() -> Result<()> {
    let (target, _target_dir) = peer().await?;
    let (reader, _reader_dir) = peer().await?;
    let author = target.identity.device_id()?;
    let dispatcher = reader.identity.device_id()?;
    let state = target
        .identity
        .sign_network_fixture(1, vec![author.clone(), dispatcher.clone()])?;
    let net = state.genesis.network_id.clone();
    target.install_membership(state.clone()).await?;
    reader.install_membership(state).await?;
    reader.net()?.learn(&target.net()?.addr()).await;
    let identity = target.identity.clone();
    let network = net.clone();
    let id = target
        .store
        .call("test.receipt", move |store| {
            let target_node = identity.device_id()?;
            let ticket_id = ticket_id_for(&target_node, "check-receipt");
            store.append_entry(
                &identity,
                &network,
                EntryBody::TicketCreated {
                    ticket_id: ticket_id.clone(),
                    call_ref: "check-receipt".into(),
                    title: "Read only".into(),
                    prompt: "Reply OK".into(),
                    target_node,
                    dispatcher,
                    agent: "codex".into(),
                    model: None,
                    effort: None,
                    cwd: "/tmp".into(),
                    isolation: None,
                },
            )?;
            store.append_entry(
                &identity,
                &network,
                EntryBody::TicketFinished {
                    ticket_id: ticket_id.clone(),
                    outcome: TicketOutcome::Completed,
                    result_text: "OK".into(),
                    failure_reason: None,
                    failure_kind: None,
                    finished_at_ms: now_ms(),
                },
            )?;
            Ok(ticket_id)
        })
        .await?;
    let result = async {
        assert!(reader.ticket_list(&net, None, None, 10).await?.is_empty());
        let receipt = reader
            .ticket_receipt(&net, &author, "check-receipt")
            .await?
            .context("missing receipt")?;
        assert_eq!(receipt.ticket_id, id);
        assert_eq!(reader.ticket_get(&net, &id).await?.result_text, "OK");
        assert_eq!(reader.ticket_list(&net, None, None, 10).await?.len(), 1);
        reader
            .store
            .read("test.no_replay", |s| {
                assert!(s.running_ticket_ids()?.is_empty());
                Ok(())
            })
            .await
    }
    .await;
    reader.shutdown().await;
    target.shutdown().await;
    result
}

#[tokio::test]
#[ignore = "requires real loopback QUIC"]
async fn dropping_the_receipt_waiter_does_not_cancel_signed_sync() -> Result<()> {
    let (target, _target_dir) = peer().await?;
    let (reader, _reader_dir) = peer().await?;
    let author = target.identity.device_id()?;
    let state = target
        .identity
        .sign_network_fixture(1, vec![author.clone(), reader.identity.device_id()?])?;
    let net = state.genesis.network_id.clone();
    target.install_membership(state.clone()).await?;
    reader.install_membership(state).await?;
    reader.net()?.learn(&target.net()?.addr()).await;
    let result = async {
        target
            .bot_rpc(
                &net,
                "bot_create",
                json!({"call_ref":"receipt-sync", "name":"Example"}),
            )
            .await?;
        tokio::select! {
            biased;
            () = reader.sync_ticket_receipt(&net, &author) => bail!("expected a pending read"),
            () = std::future::ready(()) => {}
        }
        tokio::time::timeout(PROBE_TIMEOUT, async {
            loop {
                let response = reader.bot_rpc(&net, "bot_list", json!({})).await?;
                if response["bots"][0]["name"] == "Example" {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    }
    .await;
    reader.shutdown().await;
    target.shutdown().await;
    result
}

#[tokio::test]
#[ignore = "requires real loopback QUIC"]
async fn a_stopped_peer_is_shown_offline_without_waiting_for_hello() -> Result<()> {
    let (target, _target_dir) = peer().await?;
    let (reader, _reader_dir) = peer().await?;
    let author = target.identity.device_id()?;
    let state = target
        .identity
        .sign_network_fixture(1, vec![author.clone(), reader.identity.device_id()?])?;
    let net = state.genesis.network_id.clone();
    target.install_membership(state.clone()).await?;
    reader.install_membership(state).await?;
    reader.net()?.learn(&target.net()?.addr()).await;
    let online = || async {
        let nodes = reader.nodes_list(&net).await?;
        let found = nodes["nodes"]
            .as_array()
            .context("missing nodes")?
            .iter()
            .find(|n| n["device_id"] == author.as_str())
            .cloned()
            .context("missing peer")?;
        Ok::<_, anyhow::Error>(found["online"] == true)
    };
    let result = async {
        reader.sync_peer_events(&net, &author).await?;
        assert!(online().await?);
        // Connections cached for a killed peer stay open for a while after a failed probe.
        reader.note_peer_reachability(&net, &author, false);
        assert!(reader.net()?.link(&author).0.is_some());
        assert!(!online().await?);
        target.net()?.learn(&reader.net()?.addr()).await;
        target
            .sync_peer_events(&net, &reader.identity.device_id()?)
            .await?;
        assert!(online().await?);
        target.shutdown().await;
        tokio::time::timeout(HELLO_INTERVAL / 3, async {
            while online().await? {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        // The sync time itself is kept for diagnostics.
        let synced = reader.sync_peers.lock().unwrap()[&author].last_synced_at_ms;
        assert!(synced.is_some());
        Ok(())
    }
    .await;
    reader.shutdown().await;
    result
}

#[tokio::test]
async fn a_restarted_peer_loses_its_old_connections_before_it_is_shown_online() -> Result<()> {
    let (target, _target_dir) = peer().await?;
    let (reader, _reader_dir) = peer().await?;
    let author = target.identity.device_id()?;
    let local = reader.identity.device_id()?;
    let state = target
        .identity
        .sign_network_fixture(1, vec![author.clone(), local.clone()])?;
    let net = state.genesis.network_id.clone();
    target.install_membership(state.clone()).await?;
    reader.install_membership(state).await?;
    reader.net()?.learn(&target.net()?.addr()).await;
    target.net()?.learn(&reader.net()?.addr()).await;
    let result = async {
        reader.sync_peer_events(&net, &author).await?;
        let rpc = reader.net()?.connect(&author, net::RPC).await?;
        reader.sync_peer_events(&net, &author).await?;
        assert!(
            rpc.close_reason().is_none(),
            "the same boot keeps its links"
        );

        for path in ["sync", "probe", "have", "hello"] {
            let rpc = reader.net()?.connect(&author, net::RPC).await?;
            let sync = reader.net()?.connect(&author, net::SYNC).await?;
            // As if these links belonged to an earlier run of the target.
            reader
                .sync_peers
                .lock()
                .unwrap()
                .get_mut(&author)
                .unwrap()
                .boot = Some("earlier".into());
            reader.note_peer_reachability(&net, &author, false);
            match path {
                "sync" => {
                    reader.sync_peer_events(&net, &author).await?;
                }
                "probe" => reader.probe_peer(&net, &author).await,
                "have" => reader.notify_ticket_have(&net, &local, 1).await,
                _ => {
                    target.sync_peer_events(&net, &local).await?;
                }
            }
            assert!(
                !reader.sync_peers.lock().unwrap()[&author].unreachable,
                "{path}"
            );
            assert!(rpc.close_reason().is_some(), "{path} kept the old RPC link");
            assert_eq!(sync.close_reason().is_some(), path == "hello", "{path}");
            let mut ask = json!({"type": "capabilities"});
            reader.peer_rpc_readonly(&net, &author, &mut ask).await?;
        }
        Ok(())
    }
    .await;
    reader.shutdown().await;
    target.shutdown().await;
    result
}
