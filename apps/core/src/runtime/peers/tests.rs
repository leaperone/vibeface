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
