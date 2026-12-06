use super::{Local, Provider, ProviderRoots};
use crate::discovery::{Host, LocalSourceError};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io::Read, path::Path};
use vibeface_bridge::platform::privatefs;
use zeroize::Zeroizing;

const LOGIN_LIMIT: u64 = 64 * 1024;
const IMPORT_MARKER: &str = "local-login.json";
const ACCESS_SNAPSHOT: &str = "local-login-access.json";

#[derive(Clone, PartialEq)]
pub struct ExternalCodexLogin {
    pub access_token: String,
    pub account_id: String,
    pub plan_type: Option<String>,
}

impl ExternalCodexLogin {
    pub(crate) fn fingerprint(&self) -> String {
        crate::crypto::digest(
            format!(
                "{}\0{}\0{}",
                self.access_token,
                self.account_id,
                self.plan_type.as_deref().unwrap_or_default()
            )
            .as_bytes(),
        )
    }
}

pub(super) fn external_codex_login(local: &Local) -> Option<ExternalCodexLogin> {
    if environment_authentication(Provider::Codex, local) {
        return None;
    }
    let root = Path::new(local.env.get(Provider::Codex).get("CODEX_HOME")?);
    owned_import(root, &root.join("auth.json"))?;
    let bytes = login_cache(&root.join(ACCESS_SNAPSHOT)).ok()??;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let tokens = &value["tokens"];
    let access = tokens["access_token"].as_str().filter(|v| !v.is_empty())?;
    let claims = tokens["id_token"].as_str().and_then(jwt_claims);
    let auth = claims
        .as_ref()
        .map(|claims| &claims["https://api.openai.com/auth"]);
    let account = tokens["account_id"]
        .as_str()
        .or_else(|| auth.and_then(|auth| auth["chatgpt_account_id"].as_str()))?;
    if account.is_empty() || account.len() > 256 || account.chars().any(char::is_control) {
        return None;
    }
    Some(ExternalCodexLogin {
        access_token: access.into(),
        account_id: account.into(),
        plan_type: auth
            .and_then(|auth| auth["chatgpt_plan_type"].as_str())
            .map(str::to_owned),
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ImportedLogin {
    credential_digest: String,
}

fn owned_import(root: &Path, target: &Path) -> Option<ImportedLogin> {
    let marker = login_cache(&root.join(IMPORT_MARKER)).ok()??;
    let marker: ImportedLogin = serde_json::from_slice(&marker).ok()?;
    let credential = login_cache(target).ok()??;
    (crate::crypto::digest(&credential) == marker.credential_digest).then_some(marker)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthenticationSource {
    Environment,
    ImportedCliLogin,
    PrivateLogin,
    LocalCliLogin,
    SystemServer,
    ProviderDefault,
}

fn environment_authentication(provider: Provider, local: &Local) -> bool {
    let names: &[&str] = match provider {
        Provider::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
        Provider::Claude => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ],
        Provider::Cursor | Provider::Pi | Provider::Opencode => &[],
        Provider::Antigravity => &["GEMINI_API_KEY", "AGY_LLM_GATEWAY_URL"],
    };
    names.iter().any(|name| {
        local.env.get(provider).contains_key(*name)
            || !cfg!(test) && std::env::var_os(name).is_some_and(|value| !value.is_empty())
    }) || provider == Provider::Codex
        && provider
            .key_variables(local.env.get(provider))
            .is_ok_and(|keys| !keys.is_empty())
}

impl ProviderRoots {
    pub fn authentication_source(&self, provider: Provider, local: &Local) -> AuthenticationSource {
        if provider == Provider::Codex && !local.launches(provider) {
            return AuthenticationSource::SystemServer;
        }
        if environment_authentication(provider, local) {
            return AuthenticationSource::Environment;
        }
        let root = match provider {
            Provider::Codex => &self.codex_home,
            Provider::Claude | Provider::Cursor | Provider::Antigravity => {
                return AuthenticationSource::LocalCliLogin;
            }
            Provider::Pi | Provider::Opencode => return AuthenticationSource::ProviderDefault,
        };
        if owned_import(root, &root.join("auth.json")).is_some() {
            AuthenticationSource::ImportedCliLogin
        } else {
            AuthenticationSource::PrivateLogin
        }
    }

    /// Imported logins are access-token snapshots. The personal CLI alone keeps refresh
    /// ownership; explicit private logins are never overwritten.
    pub(crate) fn prepare_login(
        &self,
        provider: Provider,
        local: &Local,
        host: &Host,
    ) -> Result<bool> {
        if !local.launches(provider)
            || environment_authentication(provider, local)
            || !host.installed(&local.bin(provider))
        {
            return Ok(false);
        }
        let (source_root, target_root, name) = match provider {
            Provider::Codex => (
                host.codex_home
                    .clone()
                    .or_else(|| host.home.as_ref().map(|p| p.join(".codex"))),
                &self.codex_home,
                "auth.json",
            ),
            Provider::Claude
            | Provider::Cursor
            | Provider::Pi
            | Provider::Opencode
            | Provider::Antigravity => {
                return Ok(false);
            }
        };
        let target = target_root.join(name);
        let existing = match std::fs::symlink_metadata(&target) {
            Ok(_) => match owned_import(target_root, &target) {
                Some(marker) => Some(marker),
                None => return Ok(false),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(LocalSourceError.into()),
        };
        let Some(source) =
            source_root.filter(|source| source.is_absolute() && source != target_root)
        else {
            return Ok(false);
        };
        let Some(bytes) = login_cache(&source.join(name))? else {
            return Ok(false);
        };
        let source: Value = serde_json::from_slice(&bytes).map_err(|_| LocalSourceError)?;
        let Some(tokens) = source.get("tokens").filter(|tokens| tokens.is_object()) else {
            return Ok(false);
        };
        if !token(tokens.get("access_token")) {
            return Ok(false);
        }
        let mut tokens = tokens.as_object().ok_or(LocalSourceError)?.clone();
        tokens.insert("refresh_token".into(), json!(""));
        // The official external-auth loader requires this mode and a String field;
        // an empty refresh token in managed ChatGPT mode would be unsafe.
        let mut credential = json!({"auth_mode":"chatgptAuthTokens","tokens":tokens});
        if let Some(value) = source.get("last_refresh") {
            credential["last_refresh"] = value.clone();
        }
        let bytes = Zeroizing::new(serde_json::to_vec(&credential).map_err(|_| LocalSourceError)?);
        for value in credential
            .get("tokens")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(serde_json::Map::values)
            .filter_map(Value::as_str)
        {
            crate::logging::add_credential(value);
        }
        if existing.is_some()
            && login_cache(&target_root.join(ACCESS_SNAPSHOT))?
                .is_some_and(|current| *current == *bytes)
        {
            return Ok(false);
        }
        let marker = existing.unwrap_or_else(|| ImportedLogin {
            credential_digest: crate::crypto::digest(&bytes),
        });
        let published = if owned_import(target_root, &target).is_some() {
            true
        } else {
            publish_login(&target, &bytes)?
        };
        if published {
            // Only this Node writes this snapshot. An existing CLI credential is never
            // replaced, including when a person signs in concurrently from their terminal.
            privatefs::write_atomic(&target_root.join(ACCESS_SNAPSHOT), &bytes)
                .map_err(|_| LocalSourceError)?;
            privatefs::write_atomic(
                &target_root.join(IMPORT_MARKER),
                &serde_json::to_vec(&marker).map_err(|_| LocalSourceError)?,
            )
            .map_err(|_| LocalSourceError)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(crate) fn imported_login_expired(&self, provider: Provider, local: &Local) -> bool {
        if provider != Provider::Codex {
            return false;
        }
        let imported = owned_import(&self.codex_home, &self.codex_home.join("auth.json")).is_some();
        if environment_authentication(provider, local) || !imported {
            return false;
        }
        let Some(bytes) = login_cache(&self.codex_home.join(ACCESS_SNAPSHOT))
            .ok()
            .flatten()
        else {
            return true;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return true;
        };
        let expires = value["tokens"]["access_token"]
            .as_str()
            .and_then(jwt_claims)
            .and_then(|payload| payload["exp"].as_u64())
            .and_then(|seconds| seconds.checked_mul(1000));
        expires.is_some_and(|expires| expires <= vibeface_protocol::now_ms())
    }
}

fn jwt_claims(token: &str) -> Option<Value> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn token(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|token| {
        !token.is_empty() && token.len() <= 16_384 && !token.chars().any(char::is_control)
    })
}

fn login_cache(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let file = match privatefs::open_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(LocalSourceError.into()),
    };
    let metadata = file.metadata().map_err(|_| LocalSourceError)?;
    if !metadata.is_file()
        || metadata.len() > LOGIN_LIMIT
        || privatefs::owner_of(path).map_err(|_| LocalSourceError)?
            != privatefs::current_account().map_err(|_| LocalSourceError)?
    {
        return Err(LocalSourceError.into());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(LOGIN_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LocalSourceError)?;
    if bytes.len() as u64 > LOGIN_LIMIT {
        return Err(LocalSourceError.into());
    }
    Ok(Some(bytes))
}

fn publish_login(target: &Path, bytes: &[u8]) -> Result<bool> {
    let root = target.parent().ok_or(LocalSourceError)?;
    privatefs::create_dir(root).map_err(|_| LocalSourceError)?;
    let staging = root.join(format!(".login-{}", uuid::Uuid::new_v4()));
    privatefs::write_atomic(&staging, bytes).map_err(|_| LocalSourceError)?;
    let published = match std::fs::hard_link(&staging, target) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(LocalSourceError),
    };
    let removed = std::fs::remove_file(&staging).map_err(|_| LocalSourceError);
    let published = published?;
    removed?;
    #[cfg(unix)]
    std::fs::File::open(root)
        .and_then(|file| file.sync_all())
        .map_err(|_| LocalSourceError)?;
    Ok(published)
}
