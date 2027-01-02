//! Moving to another member Node after the remembered one was removed from the network.
use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::time::Duration;

const STANDBY_FILE: &str = "entrances.json";
const ADDRESS_DOMAIN: &str = "address";
const ATTEMPT: Duration = Duration::from_secs(10);

/// Where the network's Nodes can be reached, kept beside the key for when the remembered one goes.
#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Standby {
    network_id: String,
    nodes: Vec<KnownNode>,
    /// The Node whose signed removal this client checked; `nodes` replace it.
    removed: Option<String>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct KnownNode {
    node_id: String,
    gateway: Option<String>,
    addresses: Vec<String>,
}

#[derive(Deserialize)]
struct AddressRecord {
    version: u8,
    network_id: String,
    device_id: String,
    endpoint: Value,
    gateway_url: Option<String>,
}

fn member_nodes(view: &AuthorizationView) -> Vec<String> {
    view.members
        .iter()
        .filter(|member| view.node(&member.device_id).is_ok())
        .map(|member| member.device_id.clone())
        .collect()
}

fn signed_address(signed: &Value, network_id: &str) -> Option<KnownNode> {
    let payload = signed["payload"].as_str().filter(|p| p.len() <= 8192)?;
    let record: AddressRecord = serde_json::from_str(payload).ok()?;
    if record.version != 1 || record.network_id != network_id {
        return None;
    }
    vibeface_secure::verify(
        &record.device_id,
        ADDRESS_DOMAIN,
        payload.as_bytes(),
        signed["signature"].as_str()?,
    )
    .ok()?;
    let addresses = record.endpoint["addrs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|addr| addr["Ip"].as_str())
        .filter(|addr| {
            Endpoint::Lan {
                node_id: record.device_id.clone(),
                addresses: vec![(*addr).to_owned()],
            }
            .validate()
            .is_ok()
        })
        .take(vibeface_secure::link::MAX_ADDRS)
        .map(str::to_owned)
        .collect();
    Some(KnownNode {
        gateway: record
            .gateway_url
            .filter(|url| crate::connection::client_url(url).is_ok()),
        node_id: record.device_id,
        addresses,
    })
}

fn public_gateway() -> Result<String> {
    let anchor: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/public-bootstrap.json"
    )))?;
    Ok(anchor["gateway_url"]
        .as_str()
        .context("invalid config/public-bootstrap.json")?
        .to_owned())
}

fn same_origin(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// Ways to each remaining Node, in the order they are tried: its own addresses together with
/// the Gateway that forwarded to the removed Node, then the public Gateway.
fn ways(standby: &Standby, previous: Option<&str>, fallback: &str) -> [Vec<Endpoint>; 2] {
    let own = standby
        .nodes
        .iter()
        .find(|node| Some(&node.node_id) == standby.removed.as_ref())
        .and_then(|node| node.gateway.as_deref());
    let forwarder = previous.filter(|origin| !own.is_some_and(|own| same_origin(own, origin)));
    let (mut first, mut last) = (Vec::new(), Vec::new());
    for node in &standby.nodes {
        if Some(&node.node_id) == standby.removed.as_ref() {
            continue;
        }
        let entry = |origin: &str| Entry {
            origin: origin.to_owned(),
            node_id: node.node_id.clone(),
        };
        let mut tried: Vec<&str> = Vec::new();
        if let Some(origin) = forwarder {
            tried.push(origin);
            first.push(Endpoint::Gateway(entry(origin)));
        }
        let gateway = node
            .gateway
            .as_deref()
            .filter(|url| !tried.iter().any(|seen| same_origin(seen, url)));
        match gateway {
            Some(url) => {
                tried.push(url);
                first.push(Endpoint::Preferred {
                    gateway: entry(url),
                    addresses: node.addresses.clone(),
                });
            }
            None if !node.addresses.is_empty() => first.push(Endpoint::Lan {
                node_id: node.node_id.clone(),
                addresses: node.addresses.clone(),
            }),
            None => {}
        }
        for origin in previous.into_iter().chain([fallback]) {
            if !tried.iter().any(|seen| same_origin(seen, origin)) {
                tried.push(origin);
                last.push(Endpoint::Gateway(entry(origin)));
            }
        }
    }
    [first, last]
}

/// Whether a phone can reach `origin`: anything but this computer's own loopback.
fn reachable(origin: &str) -> Option<String> {
    let url = reqwest::Url::parse(origin).ok()?;
    let host = url.host_str()?;
    let local = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    (!local).then(|| url.origin().ascii_serialization())
}

/// The link a phone pastes to recover through one Node; it only says where to go.
fn recovery_link(standby: &Standby, endpoint: &Endpoint, fallback: &str) -> Option<String> {
    let current = match endpoint {
        Endpoint::Gateway(entry) | Endpoint::Preferred { gateway: entry, .. } => {
            reachable(&entry.origin)
        }
        _ => None,
    };
    let mut nodes: Vec<&KnownNode> = standby.nodes.iter().collect();
    nodes.sort_by_key(|node| node.node_id != endpoint.node_id());
    let mut link = reqwest::Url::parse("vibeface://join").ok()?;
    let web = current
        .map(|origin| (endpoint.node_id(), origin))
        .or_else(|| {
            nodes.iter().find_map(|node| {
                Some((node.node_id.as_str(), reachable(node.gateway.as_deref()?)?))
            })
        });
    let lan = nodes.iter().find(|node| !node.addresses.is_empty());
    let mut query = link.query_pairs_mut();
    match (web, lan) {
        (Some((node, origin)), _) => {
            query
                .append_pair("recover", node)
                .append_pair("address", &origin);
        }
        (None, Some(node)) => {
            query.append_pair("recover", &node.node_id);
            for address in &node.addresses {
                query.append_pair("lan", address);
            }
        }
        (None, None) => {
            query
                .append_pair("recover", endpoint.node_id())
                .append_pair("address", fallback);
        }
    }
    drop(query);
    Some(link.into())
}

impl ClientKey {
    /// Where a phone can reach this network to recover with the recovery file.
    pub fn recovery_link(&self) -> Option<String> {
        recovery_link(
            &self.standby(self.network_id()?),
            &self.remembered_endpoint().ok()?,
            &public_gateway().ok()?,
        )
    }

    fn standby(&self, network_id: &str) -> Standby {
        read_bounded(&self.dir.join(STANDBY_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Standby>(&bytes).ok())
            .filter(|standby| standby.network_id == network_id)
            .unwrap_or_else(|| Standby {
                network_id: network_id.to_owned(),
                ..Standby::default()
            })
    }

    fn save_standby(&self, standby: &Standby) -> Result<()> {
        privatefs::write_atomic(&self.dir.join(STANDBY_FILE), &serde_json::to_vec(standby)?)
    }

    /// Keeps where the Nodes of `directory` can be reached. Asks the Node only when `refresh`
    /// is set or the set of Nodes changed.
    pub async fn remember_entrances(
        &self,
        connection: &Connection,
        directory: &Directory,
        refresh: bool,
    ) -> Result<()> {
        let view = &directory.view;
        let mut standby = self.standby(&view.network_id);
        let members = member_nodes(view);
        if !refresh && standby.nodes.iter().map(|n| &n.node_id).eq(members.iter()) {
            return Ok(());
        }
        let reply = connection.call("entrances", json!({})).await?;
        let fresh: Vec<KnownNode> = reply["entrances"]
            .as_array()
            .into_iter()
            .flatten()
            .take(256)
            .filter_map(|signed| signed_address(signed, &view.network_id))
            .collect();
        standby.nodes = members
            .into_iter()
            .map(|id| {
                fresh
                    .iter()
                    .chain(&standby.nodes)
                    .find(|node| node.node_id == id)
                    .cloned()
                    .unwrap_or(KnownNode {
                        node_id: id,
                        ..KnownNode::default()
                    })
            })
            .collect();
        standby.removed = None;
        self.save_standby(&standby)
    }

    /// Whether `auth` proves that `node_id` was removed while this client and another Node
    /// remain. The proof is recorded, so later attempts skip that Node even once it stopped.
    fn note_removal(&self, auth: Value, node_id: &str, network_id: &str) -> Result<bool> {
        if auth["node_revoked"] != true {
            return Ok(false);
        }
        let view = Directory::read(auth, network_id)?.view;
        ensure!(
            view.revocation(node_id).is_some(),
            "the Node says it was removed, but its records do not show that"
        );
        let members = member_nodes(&view);
        if view.client(self.device_id()).is_err() || members.is_empty() {
            return Ok(false);
        }
        let mut standby = self.standby(network_id);
        let known = |id: &str| {
            standby
                .nodes
                .iter()
                .find(|node| node.node_id == id)
                .cloned()
                .unwrap_or_else(|| KnownNode {
                    node_id: id.to_owned(),
                    ..KnownNode::default()
                })
        };
        let nodes = members
            .iter()
            .map(String::as_str)
            .chain([node_id])
            .map(known)
            .collect();
        standby.nodes = nodes;
        standby.removed = Some(node_id.to_owned());
        self.save_standby(&standby)?;
        Ok(true)
    }

    /// Whether the remembered Node was removed and no other one has answered yet.
    pub fn is_moving(&self) -> bool {
        match (self.network_id(), self.remembered_endpoint()) {
            (Some(network), Ok(endpoint)) => {
                self.standby(network).removed.as_deref() == Some(endpoint.node_id())
            }
            _ => false,
        }
    }

    /// Asks the remembered Node, after its channel dropped, whether this client has to move on.
    pub async fn must_move(&self) -> bool {
        if self.is_moving() {
            return true;
        }
        let (Some(network), Ok(endpoint)) = (self.network_id(), self.remembered_endpoint()) else {
            return false;
        };
        let asked = tokio::time::timeout(ATTEMPT, async {
            let connection = Connection::open_endpoint(&endpoint, &self.identity).await?;
            let auth = connection.call("authenticate", json!({})).await;
            connection.close();
            self.note_removal(auth?, endpoint.node_id(), network)
        })
        .await;
        matches!(asked, Ok(Ok(true)))
    }

    /// Opens the remembered Node. When that Node was removed and this client is still a member,
    /// opens another member Node and remembers it instead.
    pub async fn resume(&mut self) -> Result<(Connection, Endpoint)> {
        self.resume_through(&public_gateway()?).await
    }

    async fn resume_through(&mut self, fallback: &str) -> Result<(Connection, Endpoint)> {
        let endpoint = self.remembered_endpoint()?;
        let Some(network) = self.network_id().map(str::to_owned) else {
            let connection = Connection::open_endpoint(&endpoint, &self.identity).await?;
            return Ok((connection, endpoint));
        };
        if !self.is_moving() {
            let connection = Connection::open_endpoint(&endpoint, &self.identity).await?;
            let auth = connection.call("authenticate", json!({})).await?;
            if !self.note_removal(auth, endpoint.node_id(), &network)? {
                return Ok((connection, endpoint));
            }
            connection.close();
        }
        let mut standby = self.standby(&network);
        let previous = self.entry().map(|entry| entry.origin.clone());
        for tier in ways(&standby, previous.as_deref(), fallback) {
            let mut attempts: FuturesUnordered<_> = tier
                .into_iter()
                .map(|way| async {
                    tokio::time::timeout(ATTEMPT, self.reach(way, &network))
                        .await
                        .ok()?
                        .ok()
                })
                .collect();
            while let Some(reached) = attempts.next().await {
                if let Some((connection, way)) = reached {
                    drop(attempts);
                    self.remember_endpoint(&network, way.clone())?;
                    standby.removed = None;
                    standby
                        .nodes
                        .retain(|node| node.node_id != endpoint.node_id());
                    self.save_standby(&standby)?;
                    return Ok((connection, way));
                }
            }
        }
        bail!("the connected Node was removed and no other Node of this network answers")
    }

    async fn reach(&self, way: Endpoint, network: &str) -> Result<(Connection, Endpoint)> {
        let connection = Connection::open_endpoint(&way, &self.identity).await?;
        let auth = connection.call("authenticate", json!({})).await?;
        ensure!(
            auth["principal"]["device_id"] == self.device_id(),
            "this Node does not know this client yet"
        );
        let view = Directory::read(auth, network)?.view;
        view.client(self.device_id())?;
        view.node(way.node_id())?;
        Ok((connection, way))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{receive, send, server};
    use std::sync::{Arc, Mutex};
    use vibeface_secure::membership::Genesis;

    struct Node {
        identity: Arc<Identity>,
        entry: Entry,
        replies: Arc<Mutex<BTreeMap<String, Value>>>,
    }

    impl Node {
        async fn start(identity: Identity) -> Result<Self> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let entry = Entry {
                origin: format!("http://{}", listener.local_addr()?),
                node_id: identity.device_id(),
            };
            let identity = Arc::new(identity);
            let replies = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
            let (server_id, answers) = (identity.clone(), replies.clone());
            tokio::spawn(async move {
                while let Ok((mut socket, mut channel)) = server(&listener, &server_id).await {
                    let answers = answers.clone();
                    tokio::spawn(async move {
                        while let Ok(request) = receive(&mut socket, &mut channel).await {
                            let method = request["method"].as_str().unwrap_or_default();
                            let result = answers.lock().unwrap().get(method).cloned();
                            let reply =
                                json!({"id":request["id"],"result":result.unwrap_or(json!({}))});
                            if send(&mut socket, &mut channel, reply).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            Ok(Self {
                identity,
                entry,
                replies,
            })
        }
        fn answer(&self, method: &str, value: Value) {
            self.replies.lock().unwrap().insert(method.into(), value);
        }
        fn address(&self, network: &str, signer: &Identity) -> Result<Value> {
            let payload = json!({"version":1,"network_id":network,"device_id":self.entry.node_id,"seq":1,"endpoint":{"id":self.entry.node_id,"addrs":[]},"gateway_url":self.entry.origin}).to_string();
            Ok(
                json!({"signature":signer.sign(ADDRESS_DOMAIN, payload.as_bytes())?,"payload":payload}),
            )
        }
    }

    fn govern(state: &mut NetworkState, key: &ClientKey, action: GovernanceAction) -> Result<()> {
        let event = GovernanceEvent::unsigned(&state.project()?, key.device_id(), action)?
            .sign(&key.identity)?;
        state.append(event)?;
        Ok(())
    }

    fn member(state: &NetworkState, key: &ClientKey) -> Value {
        json!({"principal":{"device_id":key.device_id()},"network_id":state.genesis.network_id,"state":state,"now_ms":now_ms()})
    }

    fn removed(state: &NetworkState) -> Value {
        json!({"principal":null,"initialized":true,"network_id":state.genesis.network_id,"node_revoked":true,"state":state,"now_ms":now_ms()})
    }

    #[tokio::test]
    async fn a_member_moves_from_a_removed_node_to_another_member_node() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-failover-{}", uuid::Uuid::new_v4()));
        let mut key = ClientKey::create(&dir, "client password")?;
        let first = Node::start(Identity::generate()?).await?;
        let second = Node::start(Identity::generate()?).await?;
        let mut state = NetworkState::new(Genesis::create(
            &Identity::generate()?,
            Member::client(&key.identity, "desktop", true)?,
            Member::node(&*first.identity, "first")?,
        )?)?;
        let network = state.genesis.network_id.clone();
        key.remember(&network, first.entry.clone())?;
        let nowhere = "http://127.0.0.1:9";

        first.answer("authenticate", member(&state, &key));
        let (connection, way) = key.resume_through(nowhere).await?;
        assert_eq!(way.node_id(), first.entry.node_id);
        assert!(!key.must_move().await);

        // A removal the signed records do not show is refused.
        first.answer("authenticate", removed(&state));
        assert!(key.resume_through(nowhere).await.is_err());

        govern(
            &mut state,
            &key,
            GovernanceAction::Grant {
                member: Member::node(&*second.identity, "second")?,
            },
        )?;
        first.answer(
            "entrances",
            json!({"entrances":[first.address(&network, &first.identity)?, second.address(&network, &first.identity)?]}),
        );
        let directory = Directory::read(member(&state, &key), &network)?;
        key.remember_entrances(&connection, &directory, false)
            .await?;
        assert!(
            key.standby(&network)
                .nodes
                .iter()
                .any(|n| n.node_id == second.entry.node_id && n.gateway.is_none()),
            "an address another Node signed is ignored"
        );
        first.answer(
            "entrances",
            json!({"entrances":[first.address(&network, &first.identity)?, second.address(&network, &second.identity)?]}),
        );
        key.remember_entrances(&connection, &directory, true)
            .await?;

        govern(
            &mut state,
            &key,
            GovernanceAction::Revoke(Revocation::new(&first.entry.node_id, None)?),
        )?;
        first.answer("authenticate", removed(&state));
        assert!(key.must_move().await);

        // The other Node has not synced yet: the client waits and keeps what it learned.
        second.answer("authenticate", json!({"principal":null,"revoked":false}));
        assert!(key.resume_through(nowhere).await.is_err());
        first.answer("authenticate", json!({}));
        let mut key = ClientKey::open(&dir, "client password")?;
        assert!(key.must_move().await);

        second.answer("authenticate", member(&state, &key));
        let (_, way) = key.resume_through(nowhere).await?;
        assert_eq!(way.node_id(), second.entry.node_id);
        assert_eq!(
            ClientKey::open(&dir, "client password")?.entry(),
            Some(&second.entry)
        );
        assert!(!key.is_moving());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn a_recovery_link_names_an_address_a_phone_can_reach() {
        let node = "a".repeat(64);
        let at = |origin: &str| {
            Endpoint::Gateway(Entry {
                origin: origin.into(),
                node_id: node.clone(),
            })
        };
        let mut standby = Standby::default();
        let fallback = "https://public.example";
        assert_eq!(
            recovery_link(&standby, &at("https://home.example.com/"), fallback),
            Some(format!(
                "vibeface://join?recover={node}&address=https%3A%2F%2Fhome.example.com"
            ))
        );
        assert_eq!(
            recovery_link(&standby, &at("http://127.0.0.1:4790"), fallback),
            Some(format!(
                "vibeface://join?recover={node}&address=https%3A%2F%2Fpublic.example"
            ))
        );
        standby.nodes.push(KnownNode {
            node_id: node.clone(),
            gateway: None,
            addresses: vec!["192.168.1.4:7001".into()],
        });
        assert_eq!(
            recovery_link(&standby, &at("http://localhost:4790"), fallback),
            Some(format!(
                "vibeface://join?recover={node}&lan=192.168.1.4%3A7001"
            ))
        );
    }

    #[test]
    fn a_node_without_a_saved_address_is_reached_through_gateways() -> Result<()> {
        let (gone, left) = ("a".repeat(64), "b".repeat(64));
        let standby = Standby {
            network_id: String::new(),
            nodes: vec![
                KnownNode {
                    node_id: left.clone(),
                    ..KnownNode::default()
                },
                KnownNode {
                    node_id: gone.clone(),
                    ..KnownNode::default()
                },
            ],
            removed: Some(gone),
        };
        let origins = |tier: &[Endpoint]| -> Vec<String> {
            tier.iter()
                .map(|way| match way {
                    Endpoint::Gateway(entry) if entry.node_id == left => entry.origin.clone(),
                    other => panic!("unexpected way {other:?}"),
                })
                .collect()
        };
        let [first, last] = ways(
            &standby,
            Some("https://via.example"),
            "https://public.example",
        );
        assert_eq!(origins(&first), ["https://via.example"]);
        assert_eq!(origins(&last), ["https://public.example"]);
        let [first, last] = ways(&standby, None, &public_gateway()?);
        assert!(first.is_empty());
        assert_eq!(origins(&last).len(), 1);
        Ok(())
    }
}
