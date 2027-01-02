//! Device Ed25519 identity, Noise handshakes, HMAC helpers, and linear ticket entry signing.
use crate::model::*;
use anyhow::{Context as _, Result, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const TICKET_ENTRY_DOMAIN: &[u8] = b"vibeface:ticket:v1:";
const TICKET_REQUEST_DOMAIN: &[u8] = b"vibeface:local-ticket-request:v1";
const PROVIDER_CONFIG_DOMAIN: &[u8] = b"vibeface:provider-runtime-key:v1";
const MCP_DCR_DOMAIN: &[u8] = b"vibeface:mcp-dcr:v1";

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct LocalIdentity {
    pub secret_key_hex: String,
}

impl std::fmt::Debug for LocalIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalIdentity([redacted])")
    }
}

impl LocalIdentity {
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(&mut seed[..]);
        Self {
            secret_key_hex: hex::encode(&seed[..]),
        }
    }

    pub(crate) fn seed(&self) -> Result<Zeroizing<[u8; 32]>> {
        let mut seed = Zeroizing::new([0; 32]);
        hex::decode_to_slice(&self.secret_key_hex, &mut seed[..]).context("invalid device key")?;
        Ok(seed)
    }

    fn key(&self) -> Result<SigningKey> {
        let seed = self.seed()?;
        Ok(SigningKey::from_bytes(&seed))
    }

    /// The device's Ed25519 public key, which is also its `DeviceId`.
    pub fn device_id(&self) -> Result<DeviceId> {
        Ok(hex::encode(self.key()?.verifying_key().as_bytes()))
    }

    /// A Noise handshake whose per-session static key this device signs.
    pub fn handshake(
        &self,
        initiator: bool,
        expected_device_id: Option<String>,
        context: &[u8],
    ) -> Result<vibeface_secure::Handshake> {
        let identity = vibeface_secure::Identity::from_secret_hex(&self.secret_key_hex)?;
        Ok(vibeface_secure::Handshake::signed(
            initiator,
            &identity,
            expected_device_id,
            context,
        )?)
    }

    pub fn sign_payload(&self, domain: &str, payload: &[u8]) -> Result<String> {
        Ok(
            vibeface_secure::Identity::from_secret_hex(&self.secret_key_hex)?
                .sign(domain, payload)?,
        )
    }

    pub(crate) fn ticket_request_fingerprint(&self, payload: &[u8]) -> Result<String> {
        let seed = Zeroizing::new(self.key()?.to_bytes());
        let key = Zeroizing::new(hmac_sha256(&seed[..], TICKET_REQUEST_DOMAIN));
        Ok(hex::encode(hmac_sha256(&key[..], payload)))
    }

    pub(crate) fn provider_fingerprint(&self, payload: &[u8]) -> Result<String> {
        let seed = Zeroizing::new(self.key()?.to_bytes());
        let key = Zeroizing::new(hmac_sha256(&seed[..], PROVIDER_CONFIG_DOMAIN));
        Ok(hex::encode(hmac_sha256(&key[..], payload)))
    }

    pub(crate) fn sign_mcp_client(&self, payload: &[u8]) -> Result<[u8; 32]> {
        let seed = Zeroizing::new(self.key()?.to_bytes());
        let key = Zeroizing::new(hmac_sha256(&seed[..], MCP_DCR_DOMAIN));
        Ok(hmac_sha256(&key[..], payload))
    }

    pub(crate) fn verify_mcp_client(&self, payload: &[u8], tag: &[u8]) -> bool {
        let Ok(expected) = self.sign_mcp_client(payload) else {
            return false;
        };
        if tag.len() != expected.len() {
            return false;
        }
        expected
            .iter()
            .zip(tag.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    }

    pub fn sign_entry(&self, mut entry: JournalEntry) -> Result<SignedEntry> {
        ensure!(
            entry.author == self.device_id()?,
            "ticket entry author does not match local identity"
        );
        entry.body = entry.body.without_credentials()?;
        validate_entry(&entry)?;
        let canonical_body = serde_json::to_string(&entry)?;
        ensure!(
            canonical_body.len() <= MAX_TICKET_ENTRY_BYTES,
            "ticket entry too large"
        );
        let hash = digest(canonical_body.as_bytes());
        let signature = hex::encode(
            self.key()?
                .sign(&domain_message(TICKET_ENTRY_DOMAIN, &hash))
                .to_bytes(),
        );
        Ok(SignedEntry {
            hash,
            canonical_body,
            signature,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture_root(&self) -> Self {
        Self {
            secret_key_hex: digest(
                format!("vibeface:network-fixture-root:v1:{}", self.secret_key_hex).as_bytes(),
            ),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_root_at(&self, epoch: u64) -> Self {
        match epoch {
            0 | 1 => self.fixture_root(),
            _ => Self {
                secret_key_hex: digest(
                    format!(
                        "vibeface:network-fixture-root:{epoch}:{}",
                        self.secret_key_hex
                    )
                    .as_bytes(),
                ),
            },
        }
    }

    #[cfg(test)]
    pub fn fixture_network_id(&self) -> Result<String> {
        self.fixture_root().device_id()
    }

    #[cfg(test)]
    pub fn fixture_admin(&self) -> Self {
        let mut admin_seed = b"vibeface:network-fixture-admin:v1:".to_vec();
        admin_seed.extend_from_slice(self.secret_key_hex.as_bytes());
        Self {
            secret_key_hex: hex::encode(Sha256::digest(admin_seed)),
        }
    }

    #[cfg(test)]
    pub fn sign_network_fixture(
        &self,
        revision: u64,
        nodes: Vec<DeviceId>,
    ) -> Result<crate::identity::NetworkState> {
        use crate::identity::{Genesis, IdentityKind, Member, NetworkState, RootCheckpoint};

        let admin = self.fixture_admin();
        let admin_member = Member::client(&admin, "fixture-admin", true)?;
        let root = self.fixture_root();
        let genesis = Genesis::create(
            &root,
            admin_member.clone(),
            Member::node(self, "fixture-node")?,
        )?;
        let mut members = vec![admin_member];
        for node in nodes {
            let name = format!("node-{}", &node[..8]);
            members.push(Member::new(&node, IdentityKind::Node, &name, false)?);
        }
        let mut state = NetworkState::new(genesis)?;
        for epoch in 2..=revision {
            let next = self.fixture_root_at(epoch).device_id()?;
            let signer = self.fixture_root_at(epoch - 1);
            state.recover(RootCheckpoint::rotation(&state, &signer, &next, 0)?)?;
        }
        let epoch = revision + 1;
        let next = self.fixture_root_at(epoch).device_id()?;
        let signer = self.fixture_root_at(epoch - 1);
        state.recover(RootCheckpoint::recovery(
            &state,
            &signer,
            &next,
            members,
            vec![],
            0,
        )?)?;
        Ok(state)
    }
}

impl vibeface_secure::membership::MembershipSigner for LocalIdentity {
    fn device_id(&self) -> Result<String> {
        LocalIdentity::device_id(self)
    }

    fn sign_payload(&self, domain: &str, payload: &[u8]) -> Result<String> {
        LocalIdentity::sign_payload(self, domain, payload)
    }
}

pub fn random_hex(bytes: usize) -> String {
    let mut data = vec![0_u8; bytes];
    OsRng.fill_bytes(&mut data);
    hex::encode(data)
}

pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

pub(crate) fn decode32(value: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(value).context("invalid hexadecimal key/hash")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected 32 bytes"))
}

fn domain_message(domain: &[u8], hash: &str) -> Vec<u8> {
    [domain, hash.as_bytes()].concat()
}

fn verify(public_key: &str, signature: &str, message: &[u8]) -> Result<()> {
    let key = VerifyingKey::from_bytes(&decode32(public_key)?)?;
    let signature = Signature::from_slice(&hex::decode(signature)?)?;
    key.verify_strict(message, &signature)
        .context("invalid signature")
}

pub fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn validate_entry(entry: &JournalEntry) -> Result<()> {
    ensure!(
        entry.version == TICKET_ENTRY_VERSION,
        "unsupported ticket entry version {}",
        entry.version
    );
    ensure!(is_hex64(&entry.network_id), "invalid network_id");
    ensure!(is_hex64(&entry.author), "invalid author");
    ensure!(entry.seq >= 1, "ticket entry seq must start at 1");
    match (entry.seq, &entry.prev) {
        (1, None) => {}
        (n, Some(prev)) if n > 1 && is_hex64(prev) => {}
        _ => anyhow::bail!("ticket entry prev must be None iff seq == 1 and 64-hex otherwise"),
    }
    match &entry.body {
        EntryBody::Bot(record) => record.validate(&entry.network_id)?,
        EntryBody::TicketCreated {
            ticket_id,
            call_ref,
            title,
            prompt,
            target_node,
            dispatcher,
            agent,
            model,
            effort,
            cwd,
            isolation,
        } => {
            validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
            ensure!(is_hex64(target_node), "invalid target_node");
            ensure!(is_hex64(dispatcher), "invalid dispatcher");
            vibeface_protocol::validate_id(call_ref).map_err(anyhow::Error::msg)?;
            ensure!(
                *ticket_id == ticket_id_for(target_node, call_ref),
                "ticket_id does not match target_node and call_ref"
            );
            ensure!(
                !title.trim().is_empty() && title.chars().count() <= MAX_TICKET_TITLE_CHARS,
                "invalid ticket title"
            );
            ensure!(
                !prompt.trim().is_empty() && prompt.len() <= MAX_TICKET_PROMPT_BYTES,
                "invalid ticket prompt"
            );
            ensure!(
                !agent.trim().is_empty() && agent.len() <= 64,
                "invalid ticket agent"
            );
            if let Some(m) = model {
                validate_model(m)?;
            }
            if let Some(e) = effort {
                ensure!(!e.trim().is_empty() && e.len() <= 32, "invalid effort");
            }
            ensure!(!cwd.trim().is_empty() && cwd.len() <= 4096, "invalid cwd");
            if let Some(iso) = isolation {
                ensure!(iso == "worktree", "isolation takes only 'worktree'");
            }
        }
        EntryBody::TicketFinished {
            ticket_id,
            result_text,
            failure_reason,
            ..
        } => {
            validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
            ensure!(
                result_text.len() <= MAX_TICKET_RESULT_BYTES,
                "ticket result_text exceeds maximum size"
            );
            if let Some(reason) = failure_reason {
                ensure!(
                    reason.len() <= MAX_TICKET_FAILURE_BYTES,
                    "failure_reason too large"
                );
            }
        }
        EntryBody::TicketCancelled {
            ticket_id,
            cancelled_by,
            reason,
            ..
        } => {
            validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
            ensure!(is_hex64(cancelled_by), "invalid cancelled_by");
            if let Some(r) = reason {
                ensure!(
                    r.len() <= MAX_TICKET_CANCEL_BYTES,
                    "cancel reason too large"
                );
            }
        }
    }
    Ok(())
}

pub fn verify_entry(expected_network_id: &str, signed: &SignedEntry) -> Result<JournalEntry> {
    ensure!(
        signed.canonical_body.len() <= MAX_TICKET_ENTRY_BYTES,
        "ticket entry too large"
    );
    ensure!(is_hex64(&signed.hash), "invalid ticket entry hash");
    let computed = digest(signed.canonical_body.as_bytes());
    ensure!(
        computed == signed.hash,
        "ticket entry hash does not match canonical body"
    );
    let entry: JournalEntry =
        serde_json::from_str(&signed.canonical_body).context("invalid ticket entry JSON")?;
    ensure!(
        entry.network_id == expected_network_id,
        "ticket entry belongs to another network"
    );
    validate_entry(&entry)?;
    verify(
        &entry.author,
        &signed.signature,
        &domain_message(TICKET_ENTRY_DOMAIN, &signed.hash),
    )?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_entry_sign_and_verify_roundtrip_and_tamper_rejection() -> Result<()> {
        let id = LocalIdentity::generate();
        let author = id.device_id()?;
        let network_id = digest(b"net-1");
        let ticket_id = ticket_id_for(&author, "ref-1");
        let entry = JournalEntry {
            version: TICKET_ENTRY_VERSION,
            network_id: network_id.clone(),
            author: author.clone(),
            seq: 1,
            prev: None,
            created_at_ms: 1000,
            body: EntryBody::TicketCreated {
                ticket_id,
                call_ref: "ref-1".into(),
                title: "Smoke".into(),
                prompt: "Say OK".into(),
                target_node: author.clone(),
                dispatcher: author,
                agent: "codex".into(),
                model: None,
                effort: None,
                cwd: "/tmp".into(),
                isolation: None,
            },
        };
        let signed = id.sign_entry(entry.clone())?;
        assert_eq!(verify_entry(&network_id, &signed)?, entry);
        let mut tampered = signed.clone();
        tampered.canonical_body = tampered.canonical_body.replace("Say OK", "Say NO");
        assert!(verify_entry(&network_id, &tampered).is_err());
        assert!(verify_entry(&digest(b"net-2"), &signed).is_err());
        Ok(())
    }
}
