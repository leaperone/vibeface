//! Node settings (`roots`) and execution provider configuration (`execution`, `execution_model`,
//! `bin`, write-only `env`, `connect_local`). Completely decoupled from legacy bots/managers.
use super::Runtime;
use crate::config::Config;
use crate::providers::{self, Provider};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NodeSettings {
    pub roots: Vec<PathBuf>,
}

/// One change to a provider; absent fields keep their value.
/// An env var set to a string is saved/replaced; `null` removes it. Values are never read back.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderChange {
    pub provider: Provider,
    #[serde(default)]
    pub execution: Option<bool>,
    #[serde(default)]
    pub execution_model: Option<Option<String>>,
    #[serde(default)]
    pub bin: Option<Option<PathBuf>>,
    #[serde(default)]
    pub connect_local: bool,
    #[serde(default)]
    pub env: BTreeMap<String, Option<String>>,
}

impl Runtime {
    pub(crate) fn settings_snapshot(&self) -> NodeSettings {
        self.settings.lock().expect("settings").clone()
    }

    pub(crate) async fn provider_status(
        &self,
        provider: Provider,
        local: &providers::Local,
        _settings: &NodeSettings,
    ) -> Value {
        let probe = self.provider_probe_snapshot(provider).await;
        let bin = local.bin(provider);
        let enabled = local.switches.execution.contains(&provider);
        let model = local.switches.execution_models.get(&provider).cloned();
        let env_keys: Vec<&str> = local.env.get(provider).keys().map(String::as_str).collect();
        let readiness = probe.readiness(model.as_deref().unwrap_or(""));
        json!({
            "provider": provider.name(),
            "label": provider.label(),
            "execution": enabled,
            "execution_model": model,
            "bin": bin,
            "env_keys": env_keys,
            "readiness": readiness,
            "probe": probe,
        })
    }

    pub(crate) async fn refresh_provider_status(&self, provider: Provider) -> Value {
        self.probe_provider(provider).await;
        let local = self.providers();
        let settings = self.settings_snapshot();
        self.provider_status(provider, &local, &settings).await
    }

    pub(crate) async fn node_settings(&self) -> Result<Value> {
        let settings = self.settings_snapshot();
        let local = self.providers();
        let mut providers_out = Vec::new();
        for provider in Provider::ALL {
            providers_out.push(self.provider_status(provider, &local, &settings).await);
        }
        let suggested: Vec<PathBuf> = self
            .host
            .project_folders()
            .into_iter()
            .filter(|folder| !settings.roots.contains(folder))
            .collect();
        let mut response = json!({
            "settings": settings,
            "providers": providers_out,
            "suggested_roots": suggested,
        });
        response["display_paths"] = json!(self.host.display_paths(&response));
        Ok(response)
    }

    async fn authorize_settings_write(
        &self,
        subject: &str,
        local_cookie: Option<&str>,
    ) -> Result<()> {
        let self_id = self.identity.device_id()?;
        if let Some(cookie) = local_cookie {
            let network_id = self.membership_state().await?.genesis.network_id;
            let session = self.local_access.session(cookie, &self_id, &network_id)?;
            ensure!(
                session.device_id == subject,
                "local session identity changed"
            );
        } else if subject != self_id {
            let view = self.membership_state().await?.project()?;
            ensure!(
                view.manager(subject).is_ok() || view.node(subject).is_ok(),
                "management client or member Node required to modify settings"
            );
        }
        Ok(())
    }

    pub(crate) async fn configure_node(
        &self,
        mut settings: NodeSettings,
        subject: &str,
        local_cookie: Option<&str>,
    ) -> Result<Value> {
        let _save = self.config_save.lock().await;
        let _work = self.maintenance.enter()?;
        self.authorize_settings_write(subject, local_cookie).await?;
        let previous = self.settings_snapshot();
        ensure!(
            settings.roots.len() <= 128,
            "at most 128 project roots are allowed"
        );
        for root in &mut settings.roots {
            *root = self.host.expand(root);
            ensure!(
                root.is_absolute(),
                "project root must be an existing absolute directory"
            );
            if !previous.roots.contains(root) {
                *root = root.canonicalize().context("project root does not exist")?;
                ensure!(root.is_dir(), "project root must be a directory");
            }
        }
        settings.roots.sort();
        settings.roots.dedup();
        let mut cfg = Config::load(&self.data_dir)?;
        cfg.roots = settings.roots.clone();
        cfg.validate()?;
        cfg.save(&self.data_dir)?;
        *self.settings.lock().expect("settings") = settings;
        drop(_work);
        drop(_save);
        self.node_settings().await
    }

    pub(crate) async fn configure_provider(
        &self,
        change: ProviderChange,
        subject: &str,
        local_cookie: Option<&str>,
    ) -> Result<Value> {
        let _save = self.config_save.lock().await;
        let _work = self.maintenance.enter()?;
        self.authorize_settings_write(subject, local_cookie).await?;
        let provider = change.provider;
        let mut cfg = Config::load(&self.data_dir)?;
        if let Some(enabled) = change.execution {
            if enabled {
                cfg.providers.execution.insert(provider);
            } else {
                cfg.providers.execution.remove(&provider);
            }
        }
        if let Some(model_opt) = change.execution_model {
            match model_opt
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
            {
                Some(model) => {
                    crate::model::validate_model(&model)?;
                    cfg.providers.execution_models.insert(provider, model);
                }
                None => {
                    cfg.providers.execution_models.remove(&provider);
                }
            }
        }
        if let Some(bin_opt) = change.bin {
            match bin_opt {
                Some(bin) => {
                    let expanded = self.host.expand(&bin);
                    providers::validate_bin(provider, &expanded)?;
                    cfg.bins.insert(provider, expanded);
                }
                None => {
                    cfg.bins.remove(&provider);
                }
            }
        }
        if !change.env.is_empty() {
            cfg.provider_env.apply(provider, change.env.clone())?;
        }
        if change.connect_local
            && !cfg.bins.contains_key(&provider)
            && let Some(found) = find_in_path(provider.default_bin())
        {
            cfg.bins.insert(provider, found);
        }
        cfg.validate()?;
        cfg.save(&self.data_dir)?;
        let refreshed = providers::Local {
            switches: cfg.providers.clone(),
            bins: cfg.bins.clone(),
            env: cfg.provider_env.clone(),
        };
        *self.providers.lock().expect("providers") = refreshed;
        drop(_work);
        drop(_save);
        self.probe_provider(provider).await;
        self.node_settings().await
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        for ext in [".exe", ".cmd", ".bat"] {
            let win = dir.join(format!("{name}{ext}"));
            if win.is_file() {
                return Some(win);
            }
        }
    }
    None
}
