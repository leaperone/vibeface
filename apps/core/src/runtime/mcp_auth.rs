//! MCP Bearer token and OAuth 2.1 state persisted in owner-private JSON files.
//!
//! Plaintext tokens, authorization codes, refresh tokens, and operator approval codes are never
//! stored on disk or logged.
use crate::{clock::now_ms, config, crypto, net};
use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(crate) const MCP_TOKENS_FILE: &str = "mcp-tokens.json";
pub(crate) const MCP_OAUTH_CLIENTS_FILE: &str = "mcp-oauth.json";
pub(crate) const MAX_MCP_TOKENS: usize = 32;
pub(crate) const MAX_OAUTH_CLIENTS: usize = 64;
pub(crate) const AUTH_CODE_TTL_MS: i64 = 60_000;
pub(crate) const CSRF_TTL_MS: i64 = 10 * 60_000;
pub(crate) const APPROVAL_CODE_TTL_MS: i64 = 5 * 60_000;
pub(crate) const REFRESH_TOKEN_MAX_AGE_MS: i64 = 7 * OAUTH_TOKEN_TTL_MS;

#[derive(Debug)]
pub(crate) struct TokenCapacityExceeded;

impl std::fmt::Display for TokenCapacityExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "at most {MAX_MCP_TOKENS} active MCP tokens")
    }
}

impl std::error::Error for TokenCapacityExceeded {}

pub(crate) const OAUTH_TOKEN_TTL_MS: i64 = 24 * 60 * 60_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum McpTokenSource {
    Manual,
    OAuth {
        client_id: String,
        client_name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct McpTokenRecord {
    pub token_id: String,
    pub hash: String,
    pub label: String,
    pub source: McpTokenSource,
    pub created_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_hash: Option<String>,
}

impl McpTokenRecord {
    fn active(&self, now: i64) -> bool {
        self.expires_at_ms.is_none_or(|exp| exp > now)
    }

    pub(crate) fn public_view(&self, now: i64) -> Value {
        json!({
            "token_id": self.token_id,
            "label": self.label,
            "source": self.source,
            "created_ms": self.created_ms,
            "expires_at_ms": self.expires_at_ms,
            "expired": !self.active(now),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OAuthClientRecord {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingAuthCode {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub scope: Option<String>,
    pub expires_at_ms: i64,
}

#[derive(Default)]
struct EphemeralState {
    auth_codes: HashMap<String, PendingAuthCode>,
    csrf_tokens: HashMap<String, i64>,
    approval_codes: HashMap<String, i64>,
}

#[derive(Default)]
pub(crate) struct McpAuthState {
    ephemeral: Mutex<EphemeralState>,
}

fn read_json_vec<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn tokens_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MCP_TOKENS_FILE)
}

fn clients_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MCP_OAUTH_CLIENTS_FILE)
}

pub(crate) fn load_tokens(data_dir: &Path) -> Result<Vec<McpTokenRecord>> {
    read_json_vec(&tokens_path(data_dir))
}

fn save_tokens(data_dir: &Path, tokens: &[McpTokenRecord]) -> Result<()> {
    config::private_write(&tokens_path(data_dir), &serde_json::to_vec(tokens)?)
}

pub(crate) fn load_clients(data_dir: &Path) -> Result<Vec<OAuthClientRecord>> {
    read_json_vec(&clients_path(data_dir))
}

fn save_clients(data_dir: &Path, clients: &[OAuthClientRecord]) -> Result<()> {
    config::private_write(&clients_path(data_dir), &serde_json::to_vec(clients)?)
}

pub(crate) fn validate_redirect_uri(raw: &str) -> Result<String> {
    let url = reqwest::Url::parse(raw).context("invalid redirect_uri")?;
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "redirect_uri must not contain credentials or a fragment"
    );
    let scheme = url.scheme();
    let host = url.host_str().context("redirect_uri requires a host")?;
    let allowed = match scheme {
        "https" => true,
        "http" => matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1"),
        _ => false,
    };
    ensure!(
        allowed,
        "redirect_uri must use https:// or loopback http:// (localhost, 127.0.0.1, [::1])"
    );
    Ok(raw.to_owned())
}

pub(crate) fn verify_pkce_s256(verifier: &str, challenge: &str) -> bool {
    if verifier.len() < 43 || verifier.len() > 128 {
        return false;
    }
    if !verifier
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    {
        return false;
    }
    let digest = Sha256::digest(verifier.as_bytes());
    let computed = URL_SAFE_NO_PAD.encode(digest);
    net::same_token(&computed, challenge)
}

impl McpAuthState {
    pub(crate) fn issue_csrf(&self, now: i64) -> Result<String> {
        let token = crypto::random_hex(32);
        let hash = crypto::digest(token.as_bytes());
        let mut state = self
            .ephemeral
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp auth lock poisoned"))?;
        state.csrf_tokens.retain(|_, exp| *exp > now);
        if state.csrf_tokens.len() >= 256
            && let Some(oldest) = state
                .csrf_tokens
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
        {
            state.csrf_tokens.remove(&oldest);
        }
        state.csrf_tokens.insert(hash, now + CSRF_TTL_MS);
        Ok(token)
    }

    pub(crate) fn consume_csrf(&self, token: &str, now: i64) -> bool {
        let hash = crypto::digest(token.as_bytes());
        let Ok(mut state) = self.ephemeral.lock() else {
            return false;
        };
        state.csrf_tokens.retain(|_, exp| *exp > now);
        let matched = state
            .csrf_tokens
            .keys()
            .find(|existing| net::same_token(existing, &hash))
            .cloned();
        if let Some(key) = matched {
            state.csrf_tokens.remove(&key);
            true
        } else {
            false
        }
    }

    pub(crate) fn issue_approval_code(&self, now: i64) -> Result<(String, i64)> {
        let code = crypto::random_hex(16);
        let hash = crypto::digest(code.as_bytes());
        let expires_at_ms = now + APPROVAL_CODE_TTL_MS;
        let mut state = self
            .ephemeral
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp auth lock poisoned"))?;
        state.approval_codes.retain(|_, exp| *exp > now);
        ensure!(
            state.approval_codes.len() < 32,
            "too many pending approval codes"
        );
        state.approval_codes.insert(hash, expires_at_ms);
        Ok((code, expires_at_ms))
    }

    pub(crate) fn consume_approval_code(&self, code: &str, now: i64) -> bool {
        let hash = crypto::digest(code.as_bytes());
        let Ok(mut state) = self.ephemeral.lock() else {
            return false;
        };
        state.approval_codes.retain(|_, exp| *exp > now);
        let matched = state
            .approval_codes
            .keys()
            .find(|existing| net::same_token(existing, &hash))
            .cloned();
        if let Some(key) = matched {
            state.approval_codes.remove(&key);
            true
        } else {
            false
        }
    }

    pub(crate) fn issue_auth_code(&self, mut entry: PendingAuthCode, now: i64) -> Result<String> {
        let code = format!("vfac_{}", crypto::random_hex(24));
        let hash = crypto::digest(code.as_bytes());
        entry.expires_at_ms = now + AUTH_CODE_TTL_MS;
        let mut state = self
            .ephemeral
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp auth lock poisoned"))?;
        state.auth_codes.retain(|_, v| v.expires_at_ms > now);
        ensure!(state.auth_codes.len() < 128, "too many pending auth codes");
        state.auth_codes.insert(hash, entry);
        Ok(code)
    }

    pub(crate) fn consume_auth_code(&self, code: &str, now: i64) -> Option<PendingAuthCode> {
        let hash = crypto::digest(code.as_bytes());
        let mut state = self.ephemeral.lock().ok()?;
        state.auth_codes.retain(|_, v| v.expires_at_ms > now);
        let matched = state
            .auth_codes
            .keys()
            .find(|existing| net::same_token(existing, &hash))
            .cloned()?;
        state.auth_codes.remove(&matched)
    }
}

impl super::Runtime {
    pub(crate) fn mcp_tokens(&self) -> Result<Value> {
        let now = now_ms();
        let tokens: Vec<Value> = load_tokens(&self.data_dir)?
            .into_iter()
            .map(|t| t.public_view(now))
            .collect();
        Ok(json!({ "tokens": tokens }))
    }

    pub(crate) async fn create_mcp_token(&self, label: &str) -> Result<Value> {
        let _save = self.config_save.lock().await;
        let label = label.trim();
        ensure!(!label.is_empty() && label.len() <= 64, "invalid label");
        let now = now_ms();
        let mut tokens = load_tokens(&self.data_dir)?;
        let active_count = tokens.iter().filter(|t| t.active(now)).count();
        ensure!(
            active_count < MAX_MCP_TOKENS,
            "at most {MAX_MCP_TOKENS} active MCP tokens"
        );
        let token = format!("vfm_{}", crypto::random_hex(32));
        let entry = McpTokenRecord {
            token_id: crypto::random_hex(8),
            hash: crypto::digest(token.as_bytes()),
            label: label.to_owned(),
            source: McpTokenSource::Manual,
            created_ms: now,
            expires_at_ms: None,
            refresh_hash: None,
        };
        tokens.push(entry.clone());
        save_tokens(&self.data_dir, &tokens)?;
        Ok(json!({
            "token_id": entry.token_id,
            "token": token,
            "label": entry.label,
            "created_ms": entry.created_ms,
        }))
    }

    pub(crate) async fn revoke_mcp_token(&self, token_id: &str) -> Result<Value> {
        let _save = self.config_save.lock().await;
        let mut tokens = load_tokens(&self.data_dir)?;
        let before = tokens.len();
        tokens.retain(|t| t.token_id != token_id);
        save_tokens(&self.data_dir, &tokens)?;
        Ok(json!({ "revoked": tokens.len() != before }))
    }

    pub(crate) fn create_mcp_approval_code(&self) -> Result<Value> {
        let (code, expires_at_ms) = self.mcp_auth.issue_approval_code(now_ms())?;
        Ok(json!({
            "approval_code": code,
            "expires_at_ms": expires_at_ms,
        }))
    }

    pub(crate) fn mcp_token_valid(&self, token: &str) -> bool {
        let now = now_ms();
        let hash = crypto::digest(token.as_bytes());
        load_tokens(&self.data_dir)
            .unwrap_or_default()
            .iter()
            .fold(false, |found, t| {
                (t.active(now) && net::same_token(&t.hash, &hash)) | found
            })
    }

    pub(crate) async fn register_oauth_client(
        &self,
        client_name: &str,
        redirect_uris: Vec<String>,
    ) -> Result<OAuthClientRecord> {
        let _save = self.config_save.lock().await;
        ensure!(!redirect_uris.is_empty(), "redirect_uris is required");
        ensure!(redirect_uris.len() <= 8, "too many redirect_uris");
        let validated = redirect_uris
            .into_iter()
            .map(|uri| validate_redirect_uri(&uri))
            .collect::<Result<Vec<_>>>()?;
        let name = client_name.trim();
        let name = if name.is_empty() { "MCP Client" } else { name };
        ensure!(name.len() <= 128, "client_name too long");
        let mut clients = load_clients(&self.data_dir)?;
        if clients.len() >= MAX_OAUTH_CLIENTS {
            let now = now_ms();
            let active_client_ids: std::collections::BTreeSet<String> = load_tokens(&self.data_dir)
                .unwrap_or_default()
                .into_iter()
                .filter(|t| t.active(now))
                .filter_map(|t| match t.source {
                    McpTokenSource::OAuth { client_id, .. } => Some(client_id),
                    McpTokenSource::Manual => None,
                })
                .collect();
            clients.sort_by_key(|c| (active_client_ids.contains(&c.client_id), c.created_ms));
            let remove_count = clients.len() - MAX_OAUTH_CLIENTS + 1;
            clients.drain(..remove_count);
        }
        let record = OAuthClientRecord {
            client_id: format!("vfmc_{}", crypto::random_hex(12)),
            client_name: name.to_owned(),
            redirect_uris: validated,
            created_ms: now_ms(),
        };
        clients.push(record.clone());
        save_clients(&self.data_dir, &clients)?;
        Ok(record)
    }

    pub(crate) fn find_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        Ok(load_clients(&self.data_dir)?
            .into_iter()
            .find(|c| c.client_id == client_id))
    }

    pub(crate) async fn issue_oauth_token(
        &self,
        client: &OAuthClientRecord,
    ) -> Result<(String, String, i64)> {
        let _save = self.config_save.lock().await;
        let now = now_ms();
        let mut tokens = load_tokens(&self.data_dir)?;
        tokens.retain(|t| {
            t.active(now)
                || (t.refresh_hash.is_some()
                    && now.saturating_sub(t.expires_at_ms.unwrap_or(t.created_ms))
                        < REFRESH_TOKEN_MAX_AGE_MS)
        });
        let active_count = tokens.iter().filter(|t| t.active(now)).count();
        ensure!(active_count < MAX_MCP_TOKENS, TokenCapacityExceeded);
        let access_token = format!("vfmo_{}", crypto::random_hex(32));
        let refresh_token = format!("vfmr_{}", crypto::random_hex(32));
        let expires_at_ms = now + OAUTH_TOKEN_TTL_MS;
        let record = McpTokenRecord {
            token_id: crypto::random_hex(8),
            hash: crypto::digest(access_token.as_bytes()),
            label: client.client_name.clone(),
            source: McpTokenSource::OAuth {
                client_id: client.client_id.clone(),
                client_name: client.client_name.clone(),
            },
            created_ms: now,
            expires_at_ms: Some(expires_at_ms),
            refresh_hash: Some(crypto::digest(refresh_token.as_bytes())),
        };
        tokens.push(record);
        save_tokens(&self.data_dir, &tokens)?;
        Ok((access_token, refresh_token, OAUTH_TOKEN_TTL_MS / 1000))
    }

    pub(crate) async fn rotate_oauth_refresh_token(
        &self,
        refresh_token: &str,
        client_id: Option<&str>,
    ) -> Result<Option<(String, String, i64)>> {
        let _save = self.config_save.lock().await;
        let now = now_ms();
        let refresh_hash = crypto::digest(refresh_token.as_bytes());
        let mut tokens = load_tokens(&self.data_dir)?;
        let Some(index) = tokens.iter().position(|t| {
            t.refresh_hash
                .as_deref()
                .is_some_and(|h| net::same_token(h, &refresh_hash))
        }) else {
            return Ok(None);
        };
        if let Some(expected_client) = client_id {
            match &tokens[index].source {
                McpTokenSource::OAuth { client_id, .. } if client_id == expected_client => {}
                _ => return Ok(None),
            }
        }
        let access_token = format!("vfmo_{}", crypto::random_hex(32));
        let next_refresh = format!("vfmr_{}", crypto::random_hex(32));
        tokens[index].hash = crypto::digest(access_token.as_bytes());
        tokens[index].refresh_hash = Some(crypto::digest(next_refresh.as_bytes()));
        tokens[index].expires_at_ms = Some(now + OAUTH_TOKEN_TTL_MS);
        save_tokens(&self.data_dir, &tokens)?;
        Ok(Some((
            access_token,
            next_refresh,
            OAUTH_TOKEN_TTL_MS / 1000,
        )))
    }
}
