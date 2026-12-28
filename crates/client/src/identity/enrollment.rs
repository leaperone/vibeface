use super::*;
const FILE: &str = "enrollment.json";

/// A verified terminal response. Transport failures must leave the original enrollment resumable.
#[derive(Debug)]
pub struct EnrollmentEnded {
    pub join_id: String,
    pub status: String,
}

impl std::fmt::Display for EnrollmentEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "enrollment already ended ({}); review it before running vibeface client discard-enrollment",
            self.status
        )
    }
}

impl std::error::Error for EnrollmentEnded {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    device_id: String,
    entry: Entry,
    link: Zeroizing<String>,
    name: String,
    join_id: String,
    nonce: Zeroizing<String>,
    admin: Option<(String, String, String)>,
    request: Vec<u8>,
    sent: bool,
    joined: Option<String>,
    terminal: bool,
}
fn endpoint_for(origin: &str, ticket: &Ticket) -> Result<Endpoint> {
    let addresses = ticket
        .entry
        .addrs
        .iter()
        .filter(|addr| matches!(&addr.host, vibeface_secure::link::Host::Ip(_)))
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let endpoint = if origin.is_empty() {
        ensure!(
            !addresses.is_empty(),
            "invitation needs a numeric direct address or a Gateway origin"
        );
        Endpoint::Lan {
            node_id: ticket.entry_id(),
            addresses,
        }
    } else {
        crate::connection::client_url(origin)?;
        let entry = Entry {
            origin: origin.to_owned(),
            node_id: ticket.entry_id(),
        };
        if addresses.is_empty() {
            Endpoint::Gateway(entry)
        } else {
            Endpoint::Preferred {
                gateway: entry,
                addresses,
            }
        }
    };
    endpoint.validate()?;
    Ok(endpoint)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InviteState {
    Open,
    Expired,
    Used,
}

impl InviteState {
    fn from_reply(reply: &Value) -> Result<Self> {
        match reply["invite"].as_str() {
            Some("open") => Ok(Self::Open),
            Some("expired") => Ok(Self::Expired),
            Some("used") => Ok(Self::Used),
            _ => bail!("invitation is not open"),
        }
    }

    fn ensure_open(self) -> Result<()> {
        match self {
            Self::Open => Ok(()),
            Self::Expired => bail!("invitation has expired"),
            Self::Used => bail!("invitation has already been used"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Initial,
    Resumed,
}

async fn ensure_can_enroll(session: &mut Session<'_>) -> Result<()> {
    let authenticated = session.call("authenticate", json!({})).await?;
    ensure!(
        authenticated["revoked"] != true && authenticated["node_revoked"] != true,
        "client was revoked; this enrollment cannot proceed"
    );
    ensure!(
        authenticated.get("principal").is_some_and(Value::is_null),
        "client is already a member"
    );
    Ok(())
}

async fn check_invite(session: &mut Session<'_>, ticket: &Ticket) -> Result<InviteState> {
    let reply = session
        .call("join_check", json!({"secret": hex::encode(ticket.secret)}))
        .await?;
    InviteState::from_reply(&reply)
}

async fn close_if_invite_ended(
    key: &ClientKey,
    session: &mut Session<'_>,
    journal: &mut Journal,
) -> Result<bool> {
    let ticket = Ticket::from_link(&journal.link)?;
    if ensure_can_enroll(session).await.is_err() {
        return Ok(false);
    }
    if matches!(
        check_invite(session, &ticket).await,
        Ok(InviteState::Expired | InviteState::Used)
    ) {
        journal.terminal = true;
        journal.save(key)?;
        return Ok(true);
    }
    Ok(false)
}

async fn admit_enrollment(
    key: &ClientKey,
    session: &mut Session<'_>,
    journal: &mut Journal,
    ticket: &Ticket,
    mode: Admission,
) -> Result<()> {
    ensure_can_enroll(session).await?;
    let state = check_invite(session, ticket).await?;
    match (mode, state) {
        (_, InviteState::Open) => {}
        (Admission::Initial, InviteState::Expired | InviteState::Used) => {
            return state.ensure_open();
        }
        (Admission::Resumed, InviteState::Expired | InviteState::Used) => {
            journal.terminal = true;
            journal.save(key)?;
            return state.ensure_open();
        }
    }
    journal.verify_request(key, ticket)?;
    match mode {
        Admission::Initial => {
            durable::publish_new(&key.dir.join(FILE), &journal.bytes(key)?)?;
        }
        Admission::Resumed => {
            if !journal.sent {
                journal.sent = true;
                journal.save(key)?;
            }
        }
    }
    let submitted = match session.connection.call_bytes(journal.request.clone()).await {
        Ok(reply) => reply,
        Err(error) => {
            if error.is::<crate::connection::Refused>() {
                match mode {
                    Admission::Initial => {
                        let _ = std::fs::remove_file(key.dir.join(FILE));
                        let _ = privatefs::sync_dir(&key.dir);
                    }
                    Admission::Resumed => {
                        if matches!(
                            check_invite(session, ticket).await,
                            Ok(InviteState::Expired | InviteState::Used)
                        ) {
                            journal.terminal = true;
                            let _ = journal.save(key);
                        }
                    }
                }
            }
            return Err(error);
        }
    };
    journal.verify_reply(key, &submitted, "Node returned another join request")?;
    Ok(())
}

impl Journal {
    fn ended(&self, status: &str) -> anyhow::Error {
        EnrollmentEnded {
            join_id: self.join_id.clone(),
            status: status.to_owned(),
        }
        .into()
    }

    fn endpoint(&self) -> Result<Endpoint> {
        let ticket = Ticket::from_link(&self.link)?;
        endpoint_for(&self.entry.origin, &ticket)
    }
    fn password(key: &ClientKey) -> Zeroizing<String> {
        Zeroizing::new(key.identity.secret_hex())
    }
    fn load(key: &ClientKey) -> Result<Self> {
        let encrypted =
            privatefs::read_private_bounded(&key.dir.join(FILE), MAX_FILE, "pending enrollment")?;
        let plain = Zeroizing::new(recovery_open(&encrypted, &Self::password(key))?);
        let journal: Self = serde_json::from_slice(&plain)?;
        ensure!(
            journal.device_id == key.device_id(),
            "enrollment belongs to another client"
        );
        let ticket = Ticket::from_link(&journal.link)?;
        ensure!(
            ticket.entry_id() == journal.entry.node_id
                && invite_id(&ticket.invite_hash())? == journal.join_id,
            "enrollment ticket identity mismatch"
        );
        Ok(journal)
    }
    fn bytes(&self, key: &ClientKey) -> Result<Vec<u8>> {
        let plain = Zeroizing::new(serde_json::to_vec(self)?);
        Ok(recovery_seal(&plain, &Self::password(key))?)
    }
    fn save(&self, key: &ClientKey) -> Result<()> {
        privatefs::write_atomic(&key.dir.join(FILE), &self.bytes(key)?)
    }

    fn verify_request(&self, key: &ClientKey, ticket: &Ticket) -> Result<()> {
        vibeface_secure::membership::validate_name(&self.name)?;
        let request: Value =
            serde_json::from_slice(&self.request).context("saved enrollment request is damaged")?;
        ensure!(
            request["id"] == format!("join-{}", self.join_id)
                && request["method"] == "join"
                && request["params"]["secret"] == hex::encode(ticket.secret)
                && request["params"]["public_key"] == key.device_id()
                && request["params"]["kind"] == "client"
                && request["params"]["name"] == self.name
                && request["params"]["commit"] == join_commit(key.device_id(), &self.nonce)?,
            "saved enrollment request does not match this client identity"
        );
        Ok(())
    }

    fn verify_reply(&self, key: &ClientKey, reply: &Value, context: &str) -> Result<()> {
        ensure!(
            reply["join_id"] == self.join_id
                && reply["invite_id"] == self.join_id
                && reply["device_id"] == key.device_id()
                && reply["commit"] == join_commit(key.device_id(), &self.nonce)?,
            "{context}"
        );
        Ok(())
    }

    fn withdrawal_receipt(&self, key: &ClientKey, reply: &Value) -> Result<Value> {
        self.verify_reply(
            key,
            reply,
            "withdrawal reply belongs to another enrollment; original request retained",
        )?;
        let status = text(reply, "status")?;
        ensure!(
            matches!(status, "withdrawn" | "expired" | "rejected" | "joined"),
            "withdrawal is not confirmed; original request retained"
        );
        // A joined response reports the approval race. It does not install membership or
        // expose the request's nonces; normal enrollment still verifies the signed state.
        Ok(json!({"join_id":self.join_id,"status":status}))
    }
}

/// Joining preserves the original nonce and confirming manager across process restarts.
pub struct Enrollment<'a> {
    session: Session<'a>,
    pub join_id: String,
    journal: Journal,
}
pub enum Progress {
    Waiting,
    Code(String),
    Joined,
}
impl<'a> Enrollment<'a> {
    pub fn pending(key: &ClientKey) -> bool {
        key.dir.join(FILE).exists()
    }
    /// Withdraws only the saved original request, proving this client's own identity.
    /// A lost reply retains the journal so the same withdrawal can be read back by retrying.
    /// If approval won the race, reports `joined` without accepting unverified membership.
    pub async fn withdraw_pending(key: &ClientKey) -> Result<Value> {
        ensure!(
            Self::pending(key),
            "no saved enrollment; there is no original join ID to withdraw"
        );
        let mut journal = Journal::load(key)?;
        ensure!(
            journal.sent,
            "the saved enrollment was never submitted; there is no remote join to withdraw"
        );
        let mut session = key.connect_endpoint(&journal.endpoint()?).await?;
        let reply = match session
            .call("join_withdraw", json!({"join_id":journal.join_id}))
            .await
        {
            Ok(reply) => {
                session.connection.close();
                reply
            }
            Err(error) => {
                if error.is::<crate::connection::Refused>() {
                    let _ = close_if_invite_ended(key, &mut session, &mut journal).await;
                }
                session.connection.close();
                return Err(error);
            }
        };
        let receipt = journal.withdrawal_receipt(key, &reply)?;
        if receipt["status"] != "joined" {
            journal.terminal = true;
            journal.save(key)?;
        }
        Ok(receipt)
    }
    /// Extracts the inviting Node's device ID and whether the ticket carries a direct numeric
    /// LAN address, without echoing the invitation link.
    pub fn invite_target(link: &str) -> Result<(String, bool)> {
        let ticket = Ticket::from_link(link)?;
        let has_lan_addr = ticket
            .entry
            .addrs
            .iter()
            .any(|addr| matches!(&addr.host, vibeface_secure::link::Host::Ip(_)));
        Ok((ticket.entry_id(), has_lan_addr))
    }

    /// Preflights connectivity, target identity, and invite status using an ephemeral in-memory
    /// identity before any client identity or enrollment journal is persisted on disk.
    pub async fn preflight_target(origin: &str, link: &str, name: &str) -> Result<()> {
        vibeface_secure::membership::validate_name(name)?;
        let ticket = Ticket::from_link(link)?;
        let endpoint = endpoint_for(origin, &ticket)?;
        let probe = Identity::generate()?;
        let connection = Connection::open_endpoint(&endpoint, &probe).await?;
        let check = connection
            .call("join_check", json!({"secret": hex::encode(ticket.secret)}))
            .await;
        connection.close();
        InviteState::from_reply(&check?)?.ensure_open()
    }

    pub async fn start(key: &'a ClientKey, origin: &str, link: &str, name: &str) -> Result<Self> {
        if Self::pending(key) {
            let pending = Journal::load(key)?;
            if pending.terminal {
                return Err(pending.ended("closed"));
            }
            if pending.entry.origin != origin
                || pending.link.as_str() != link
                || pending.name != name
            {
                if !pending.sent {
                    bail!(
                        "an unsent enrollment is saved; discard it with vibeface client discard-enrollment before starting a new one"
                    );
                }
                bail!(
                    "another enrollment is pending; resume it with vibeface client enroll --resume or withdraw it with vibeface client withdraw-enrollment"
                );
            }
            return Self::resume(key).await;
        }
        ensure!(
            key.network_id().is_none(),
            "client already belongs to a personal network"
        );
        vibeface_secure::membership::validate_name(name)?;
        let ticket = Ticket::from_link(link)?;
        let endpoint = endpoint_for(origin, &ticket)?;
        let nonce = Zeroizing::new(hex::encode(rand::random::<[u8; 32]>()));
        let join_id = invite_id(&ticket.invite_hash())?;
        let request = serde_json::to_vec(
            &json!({"id":format!("join-{join_id}"),"method":"join","params":{"secret":hex::encode(ticket.secret),"public_key":key.device_id(),"kind":"client","name":name,"commit":join_commit(key.device_id(),&nonce)?}}),
        )?;
        let mut session = key.connect_endpoint(&endpoint).await?;
        let mut journal = Journal {
            device_id: key.device_id().into(),
            entry: Entry {
                origin: origin.into(),
                node_id: ticket.entry_id(),
            },
            link: Zeroizing::new(link.into()),
            name: name.into(),
            join_id: join_id.clone(),
            nonce,
            admin: None,
            request,
            sent: true,
            joined: None,
            terminal: false,
        };
        admit_enrollment(key, &mut session, &mut journal, &ticket, Admission::Initial).await?;
        Ok(Self {
            join_id,
            session,
            journal,
        })
    }
    pub async fn resume(key: &'a ClientKey) -> Result<Self> {
        let mut journal = Journal::load(key)?;
        if journal.terminal {
            return Err(journal.ended("closed"));
        }
        let ticket = Ticket::from_link(&journal.link)?;
        let mut session = key.connect_endpoint(&journal.endpoint()?).await?;
        if !journal.sent {
            admit_enrollment(key, &mut session, &mut journal, &ticket, Admission::Resumed).await?;
        } else {
            match session
                .call("join_status", json!({"join_id": journal.join_id}))
                .await
            {
                Ok(status) => {
                    journal.verify_reply(key, &status, "join status belongs to another request")?;
                    match status["status"].as_str() {
                        Some("pending" | "confirming" | "joined") => {}
                        Some(reason @ ("expired" | "rejected" | "withdrawn")) => {
                            journal.terminal = true;
                            journal.save(key)?;
                            return Err(journal.ended(reason));
                        }
                        _ => {
                            bail!("enrollment has no recognized status; original request retained")
                        }
                    }
                }
                Err(error) if error.is::<crate::connection::Refused>() => {
                    admit_enrollment(key, &mut session, &mut journal, &ticket, Admission::Resumed)
                        .await?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            join_id: journal.join_id.clone(),
            session,
            journal,
        })
    }
    pub async fn poll(&mut self) -> Result<Progress> {
        let mut status = match self
            .session
            .call("join_status", json!({"join_id":self.join_id}))
            .await
        {
            Ok(status) => status,
            Err(error) => {
                if error.is::<crate::connection::Refused>() {
                    close_if_invite_ended(self.session.key, &mut self.session, &mut self.journal)
                        .await?;
                }
                return Err(error);
            }
        };
        self.journal.verify_reply(
            self.session.key,
            &status,
            "join status belongs to another request",
        )?;
        match status["status"].as_str() {
            Some("pending") => Ok(Progress::Waiting),
            Some("confirming") => {
                let admin = (
                    text(&status, "network_id")?.to_owned(),
                    text(&status, "admin_id")?.to_owned(),
                    text(&status, "admin_nonce")?.to_owned(),
                );
                let pinned = self.journal.admin.get_or_insert_with(|| admin.clone());
                ensure!(
                    *pinned == admin,
                    "the approving device changed; the original enrollment is retained"
                );
                self.journal.save(self.session.key)?;
                if status["joiner_nonce"].is_null() {
                    status = self
                        .session
                        .call(
                            "join_status",
                            json!({"join_id":self.join_id,"reveal":self.journal.nonce.as_str()}),
                        )
                        .await?;
                }
                ensure!(
                    status["invite_id"] == self.join_id
                        && status["admin_id"] == admin.1
                        && status["admin_nonce"] == admin.2
                        && status["joiner_nonce"] == self.journal.nonce.as_str(),
                    "revealed enrollment differs from the pinned commitment"
                );
                Ok(Progress::Code(short_code(
                    &admin.0,
                    text(&status, "invite_id")?,
                    self.session.key.device_id(),
                    &admin.1,
                    &admin.2,
                    &self.journal.nonce,
                )?))
            }
            Some("joined") => {
                let state: NetworkState = serde_json::from_value(status["state"].take())?;
                let network = text(&status, "network_id")?.to_owned();
                ensure!(
                    state.genesis.network_id == network
                        && self
                            .journal
                            .admin
                            .as_ref()
                            .is_some_and(|(pinned, ..)| *pinned == network),
                    "joined network differs from the confirmed enrollment"
                );
                state.project()?.client(self.session.key.device_id())?;
                self.journal.joined = Some(network);
                self.journal.save(self.session.key)?;
                Ok(Progress::Joined)
            }
            Some(reason @ ("expired" | "rejected" | "withdrawn")) => {
                self.journal.terminal = true;
                self.journal.save(self.session.key)?;
                Err(self.journal.ended(reason))
            }
            _ => bail!("enrollment has no recognized status; original request retained"),
        }
    }
    pub fn endpoint(&self) -> Endpoint {
        self.session.entry.clone()
    }
    pub fn node_link(&self) -> Result<String> {
        Ok(Ticket::from_link(&self.journal.link)?.entry.to_string())
    }
    pub fn finish(self) -> Result<(String, Entry)> {
        let network = self
            .journal
            .joined
            .context("enrollment has not been confirmed joined")?;
        Ok((network, self.journal.entry))
    }
    pub fn discard_finished(key: &ClientKey) -> Result<()> {
        ensure!(Self::pending(key), "no saved enrollment to discard");
        let journal = Journal::load(key)?;
        ensure!(
            !journal.sent || journal.terminal,
            "an uncertain or active enrollment cannot be discarded; resume it or run withdraw-enrollment first"
        );
        std::fs::remove_file(key.dir.join(FILE))?;
        privatefs::sync_dir(&key.dir)
    }
}
pub(super) fn clear_joined(key: &ClientKey, network: &str) -> Result<()> {
    if !Enrollment::pending(key) {
        return Ok(());
    }
    let journal = Journal::load(key)?;
    if journal.joined.as_deref() == Some(network) {
        std::fs::remove_file(key.dir.join(FILE))?;
        privatefs::sync_dir(&key.dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
