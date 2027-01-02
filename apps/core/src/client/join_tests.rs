use super::*;
use crate::{
    api::{Site, browser_router},
    config::{self, Config},
    crypto::random_hex,
    identity::Genesis,
};
use std::path::PathBuf;
use vibeface_secure::{
    join::{INVITE_DOMAIN, invite_hash},
    link::NodeLink,
};

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn node(change: impl FnOnce(&mut Config)) -> Result<(Arc<Runtime>, Dir)> {
    let dir = Dir(std::env::temp_dir().join(format!("vibeface-join-{}", random_hex(8))));
    config::private_dir(&dir.0)?;
    let mut cfg = Config::local("127.0.0.1:4794".parse()?, vec![], true);
    cfg.local_listen = "127.0.0.1:0".parse()?;
    cfg.network.bind = Some("127.0.0.1:0".parse()?);
    cfg.network.mesh.enabled = false;
    cfg.network.mesh.allow_private = true;
    change(&mut cfg);
    cfg.save(&dir.0)?;
    config::private_write(&dir.0.join("data-epoch.json"), &config::data_epoch_marker())?;
    config::private_write(
        &dir.0.join("identity.json"),
        &serde_json::to_vec(&LocalIdentity::generate())?,
    )?;
    Ok((Arc::new(Runtime::open(&dir.0).await?), dir))
}

async fn start_net(node: &Runtime) -> Result<()> {
    let net = Net::bind(
        &node.identity.secret_key_hex,
        &node.config.network,
        0,
        vec![],
    )
    .await?;
    node.set_net(Arc::new(net));
    Ok(())
}

struct Abort(tokio::task::JoinHandle<()>);
impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn attach(node: &Arc<Runtime>, origin: &str) -> Result<Abort> {
    let task = Abort(tokio::spawn(
        node.gateway_client
            .clone()
            .run_loop(node.clone(), origin.to_owned()),
    ));
    ensure!(
        node.gateway_client
            .wait_connected(Duration::from_secs(5))
            .await
    );
    Ok(task)
}

struct Fixture {
    origin: String,
    entry: Arc<Runtime>,
    admin: LocalIdentity,
    network: String,
    /// Takes UDP packets and never answers.
    silent: std::net::UdpSocket,
    _keep: (Vec<Dir>, Vec<Abort>),
}

async fn fixture() -> Result<Fixture> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let (gateway, gateway_dir) = node(|cfg| {
        cfg.public_url = origin.clone();
        cfg.forwarding.any = true;
    })
    .await?;
    let app = browser_router(gateway, vec![Site::parse(&origin)?], false);
    let server = Abort(tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    }));
    let (entry, entry_dir) = node(|cfg| cfg.network.gateway = Some(origin.clone())).await?;
    let admin = LocalIdentity::generate();
    let state = NetworkState::new(Genesis::create(
        &LocalIdentity::generate(),
        Member::client(&admin, "admin", true)?,
        Member::node(&entry.identity, "entry")?,
    )?)?;
    let network = state.genesis.network_id.clone();
    entry.install_membership(state).await?;
    start_net(&entry).await?;
    let attached = attach(&entry, &origin).await?;
    Ok(Fixture {
        origin,
        entry,
        admin,
        network,
        silent: std::net::UdpSocket::bind("127.0.0.1:0")?,
        _keep: (vec![gateway_dir, entry_dir], vec![server, attached]),
    })
}

impl Fixture {
    async fn joiner(&self) -> Result<(Arc<Runtime>, Dir)> {
        node(|cfg| cfg.network.gateway = Some(self.origin.clone())).await
    }

    fn ticket(&self, secret: [u8; 32]) -> Result<Ticket> {
        let entry = NodeLink::new(
            &self.entry.identity.device_id()?,
            vec![self.silent.local_addr()?.into()],
            None,
        )?;
        Ok(Ticket::new(entry, secret)?)
    }

    async fn invite(&self, secret: [u8; 32]) -> Result<(Ticket, String)> {
        let mut record = InviteRecord {
            network_id: self.network.clone(),
            invite_hash: invite_hash(&secret),
            issuer: self.admin.device_id()?,
            expires_at_ms: crate::clock::now_ms() + 60_000,
            signature: String::new(),
        };
        record.signature = self
            .admin
            .sign_payload(INVITE_DOMAIN, &record.signing_payload()?)?;
        let id = self
            .entry
            .store
            .call("test.invite", move |s| {
                s.register_invite(&record, &record.issuer)
            })
            .await?;
        Ok((self.ticket(secret)?, id))
    }

    async fn pending(&self, revealed: bool) -> Result<JoinRequest> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let admin = self.admin.device_id()?;
                let found = self
                    .entry
                    .store
                    .read("test.pending", move |s| s.pending_joins(&admin))
                    .await?;
                if let Some(request) = found.into_iter().next()
                    && (!revealed || request.joiner_nonce.is_some())
                {
                    return anyhow::Ok(request);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("no join request arrived")?
    }

    async fn ask(&self, from: &Runtime, alpn: &'static [u8], request: Value) -> Result<Value> {
        from.gateway_client
            .peer_request(
                &from.identity,
                &self.entry.identity.device_id()?,
                alpn,
                &request,
                Duration::from_secs(5),
            )
            .await
            .0
    }
}

#[tokio::test]
async fn a_node_without_udp_joins_over_the_gateway_only_once_approved() -> Result<()> {
    let f = fixture().await?;
    let (joiner, _dir) = f.joiner().await?;
    // A running Node, as `vibeface join` finds it after `vibeface serve`.
    start_net(&joiner).await?;
    let _attached = attach(&joiner, &f.origin).await?;
    let (ticket, join_id) = f.invite([7; 32]).await?;
    let device = joiner.identity.device_id()?;

    let (codes, mut shown) = mpsc::unbounded_channel();
    let joining = {
        let (joiner, link) = (joiner.clone(), ticket.link()?);
        tokio::spawn(async move {
            let report = |status| {
                if let NodeJoin::Confirming { code, .. } = status {
                    let _ = codes.send(code);
                }
            };
            join_as_node(
                &joiner,
                &link,
                "laptop",
                report,
                &tokio::sync::Notify::new(),
            )
            .await
        })
    };

    assert_eq!(f.pending(false).await?.device_id, device);
    assert!(!joiner.has_membership().await?);
    let hello = json!({"type":"hello","network_id":f.network,"vector":{}});
    assert!(f.ask(&joiner, net::SYNC, hello.clone()).await.is_err());
    let rpc = json!({"type":"capabilities","network_id":f.network});
    assert!(f.ask(&joiner, net::RPC, rpc).await.is_err());

    let admin = f.admin.device_id()?;
    let admin_nonce = random_hex(32);
    approve_join(
        &f.entry,
        &admin,
        &json!({"join_id":join_id,"admin_nonce":admin_nonce}),
    )
    .await?;
    let revealed = f.pending(true).await?.joiner_nonce.context("nonce")?;
    let code = short_code(
        &f.network,
        &invite_id(&ticket.invite_hash())?,
        &device,
        &admin,
        &admin_nonce,
        &revealed,
    )?;
    assert_eq!(shown.recv().await, Some(code));
    assert!(!joiner.has_membership().await?);

    let view = f.entry.membership_state().await?.project()?;
    let grant = GovernanceEvent::grant(&f.admin, &view, Member::node(&joiner.identity, "laptop")?)?;
    approve_join(&f.entry, &admin, &json!({"join_id":join_id,"event":grant})).await?;
    let state = tokio::time::timeout(Duration::from_secs(10), joining).await???;
    assert_eq!(state.genesis.network_id, f.network);
    assert_eq!(
        f.ask(&joiner, net::SYNC, hello).await?["network_id"],
        f.network
    );
    Ok(())
}

#[tokio::test]
async fn a_stopped_node_reaches_its_entry_over_the_gateway_and_rejection_holds() -> Result<()> {
    let f = fixture().await?;
    let (joiner, _dir) = f.joiner().await?;
    let (ticket, join_id) = f.invite([8; 32]).await?;
    let link = ticket.link()?;
    let cancel = tokio::sync::Notify::new();
    let reject = async {
        f.pending(false).await?;
        approve_join(
            &f.entry,
            &f.admin.device_id()?,
            &json!({"join_id":join_id,"reject":true}),
        )
        .await
    };
    let (joined, rejected) = tokio::join!(
        join_as_node(&joiner, &link, "laptop", |_| {}, &cancel),
        reject
    );
    rejected?;
    let error = joined.expect_err("a rejected join must fail");
    assert!(error.to_string().contains("Rejected"), "{error:#}");
    assert!(!joiner.has_membership().await?);
    Ok(())
}

#[tokio::test]
async fn join_over_the_gateway_keeps_the_join_boundary() -> Result<()> {
    let f = fixture().await?;
    let (joiner, _dir) = f.joiner().await?;
    let (other, _other_dir) = f.joiner().await?;
    let _a = attach(&joiner, &f.origin).await?;
    let _b = attach(&other, &f.origin).await?;
    let (ticket, join_id) = f.invite([9; 32]).await?;
    let device = joiner.identity.device_id()?;
    let call = |method: &str, params: Value| json!({"method":method,"params":params});
    let join = |secret: [u8; 32], key: &str| -> Result<Value> {
        Ok(call(
            "join",
            json!({"secret":hex::encode(secret),"public_key":key,"kind":IdentityKind::Node,
                "name":"laptop","commit":join_commit(key, &random_hex(32))?}),
        ))
    };

    let refused = f.ask(&joiner, net::JOIN, join([1; 32], &device)?).await;
    assert!(refused.unwrap_err().to_string().contains("unknown"));
    let refused = f
        .ask(&other, net::JOIN, join(ticket.secret, &device)?)
        .await;
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("join key differs")
    );
    f.ask(&joiner, net::JOIN, join(ticket.secret, &device)?)
        .await?;
    let status = call("join_status", json!({"join_id":join_id}));
    let refused = f.ask(&other, net::JOIN, status.clone()).await;
    assert!(refused.unwrap_err().to_string().contains("another device"));
    assert!(
        f.ask(&joiner, net::JOIN, call("join_status", json!({})))
            .await
            .is_err()
    );
    for method in ["approve", "info", "entrances"] {
        let refused = f.ask(&joiner, net::JOIN, call(method, json!({}))).await;
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("a join connection only joins")
        );
    }
    let oversized = call("join_status", json!({"join_id":"x".repeat(16 * 1024)}));
    assert!(f.ask(&joiner, net::JOIN, oversized).await.is_err());
    assert_eq!(
        f.ask(&joiner, net::JOIN, status).await?["status"],
        "pending"
    );
    Ok(())
}
