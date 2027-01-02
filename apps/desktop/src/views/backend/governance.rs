//! Governance commands of the background worker. Each write is sent once, on the person's
//! confirmation; `vibeface_client` settles lost replies from the signed directory.
use super::{Backend, Event};
use crate::views::governance::{
    CONFIRM_DONE, Governance, GovernanceCommand, REPLACED, Reminders, STOP_DONE, failure_text,
    now_ms,
};
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, path::Path};
use vibeface_bridge::platform::privatefs;
use vibeface_client::{
    ClientKey, IdentityOperationState, IdentityPlan, IdentityPlanKind, Refused,
    prepare_key_rotation,
};

const REMINDERS_FILE: &str = "recovery-reminders.json";
const UNKNOWN: &str = "还不确定换密码是否生效。新恢复文件先留着，连上后在这里继续。";

fn read_reminders(dir: &Path) -> BTreeMap<String, Reminders> {
    std::fs::read(dir.join(REMINDERS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_reminders(dir: &Path, scope: String, reminders: Reminders) -> Result<()> {
    let mut all = read_reminders(dir);
    all.insert(scope, reminders);
    privatefs::create_dir(dir)?;
    privatefs::write_atomic(&dir.join(REMINDERS_FILE), &serde_json::to_vec(&all)?)
}

async fn rotate(
    key: &mut ClientKey,
    file: &Path,
    old_password: &str,
    new_file: &Path,
    new_password: &str,
) -> Result<String> {
    let prepared = prepare_key_rotation(key, file, old_password, new_file, new_password).await;
    let plan = match prepared {
        Ok(plan) => plan,
        Err(error) => {
            // Nothing was sent; a journal whose backup could not be written would only block.
            if IdentityPlan::exists(key) {
                let _ = IdentityPlan::discard_saved(key, new_password);
            }
            return Err(error);
        }
    };
    finish(key, plan).await
}

async fn resume(key: &mut ClientKey, password: &str) -> Result<String> {
    let info = IdentityPlan::inspect(key, password)?.context("没有未完成的换密码操作。")?;
    if info.kind != IdentityPlanKind::KeyRotation {
        ensure!(
            info.state == IdentityOperationState::Applied,
            "这台电脑还有未完成的找回操作，先在命令行处理。"
        );
        IdentityPlan::discard_applied(key, password)?;
        return Ok("已清理上次的记录，现在可以换恢复密码。".into());
    }
    if info.state == IdentityOperationState::Prepared
        && let Err(error) = IdentityPlan::load(key, password)
    {
        IdentityPlan::discard_saved(key, password)?;
        return Err(error);
    }
    let plan = IdentityPlan::load(key, password)?;
    finish(key, plan).await
}

async fn finish(key: &mut ClientKey, mut plan: IdentityPlan) -> Result<String> {
    let path = plan.backup_path().display().to_string();
    match plan.finish_rotation(key).await {
        Ok(IdentityOperationState::Applied) => {
            plan.discard()?;
            Ok(format!("{REPLACED}。新恢复文件：{path}"))
        }
        Ok(IdentityOperationState::Stopped) => {
            plan.discard()?;
            bail!("这次换密码没有生效，新恢复文件用不了：{path}")
        }
        _ => bail!(UNKNOWN),
    }
}

impl Backend {
    /// Reads the directory over the open channel. A failed read keeps what was shown.
    pub(super) async fn refresh_governance(&mut self) {
        self.read_governance(false).await;
    }

    pub(super) async fn read_governance(&mut self, entrances: bool) {
        let (Some(client), Some(key)) = (&self.client, &self.identity) else {
            return;
        };
        let Ok(endpoint) = key.remembered_endpoint() else {
            return;
        };
        let entry = endpoint.node_id().to_owned();
        let mut session = key.session(client.connection().clone(), endpoint);
        let Ok(directory) = session.directory().await else {
            return;
        };
        let _ = key
            .remember_entrances(client.connection(), &directory, entrances)
            .await;
        let scope = self.state.network_scope_key();
        let mut reminders = read_reminders(&self.profile_dir)
            .remove(&scope)
            .unwrap_or_default();
        reminders.hidden = self.hidden_recoveries.get(&scope).cloned();
        let recovery_link = key.recovery_link();
        self.state.governance = Governance::from_directory(
            directory,
            key.device_id(),
            &entry,
            now_ms(),
            reminders,
            IdentityPlan::exists(key),
        )
        .map(|view| Governance {
            recovery_link,
            ..view
        });
    }

    fn save_reminders(&self, change: impl FnOnce(&mut Reminders)) -> Result<()> {
        let scope = self.state.network_scope_key();
        let mut reminders = read_reminders(&self.profile_dir)
            .remove(&scope)
            .unwrap_or_default();
        change(&mut reminders);
        write_reminders(&self.profile_dir, scope, reminders)
    }

    pub(super) async fn govern(&mut self, generation: u64, command: GovernanceCommand) {
        let result = self.run_governance(generation, command).await;
        // An approval or a rotation can close the open channel.
        if generation == self.state.network_generation
            && let Ok(client) = self.ensure_client().await
        {
            self.refresh_governance().await;
            if let Ok(nodes) = client.nodes().await {
                self.state.nodes = nodes;
            }
        }
        self.publish();
        let (text, error) = match result {
            Ok(text) => (text, false),
            Err(error) => (Some(failure_text(&format!("{error:#}"))), true),
        };
        let _ = self.events.send(Event::GovernanceDone {
            generation,
            text,
            error,
        });
    }

    async fn run_governance(
        &mut self,
        generation: u64,
        command: GovernanceCommand,
    ) -> Result<Option<String>> {
        ensure!(
            generation == self.state.network_generation,
            "个人网络已切换，操作未发出。"
        );
        let shown = self.state.governance.clone().context("请先连接管理设备")?;
        self.ensure_client().await?;
        ensure!(
            generation == self.state.network_generation,
            "个人网络已切换，操作未发出。"
        );
        let key = self.identity.as_mut().context("请先连接管理设备")?;
        let write_error = |error: anyhow::Error| {
            if error.is::<Refused>() {
                error
            } else {
                let text = format!("{error:#}");
                if failure_text(&text) == text {
                    anyhow::anyhow!("结果未确认，先看最新状态再决定是否重试。（{text}）")
                } else {
                    error
                }
            }
        };
        match command {
            GovernanceCommand::Remove { device_id, name } => {
                ensure!(
                    shown.removable(&device_id),
                    "不能移除这台电脑或当前连接的节点。"
                );
                let mut session = key.connect(None).await?;
                session.revoke(&device_id).await.map_err(write_error)?;
                Ok(Some(format!("已移除「{name}」")))
            }
            GovernanceCommand::Decide {
                checkpoint,
                approve,
            } => {
                let mut session = key.connect(None).await?;
                session
                    .decide_recovery(&checkpoint, approve)
                    .await
                    .map_err(write_error)?;
                if approve {
                    return Ok(Some(CONFIRM_DONE.into()));
                }
                // Whoever started it still holds the file: remind until the key changes.
                let _ = self.save_reminders(|r| r.leaked_key = Some(shown.recovery_key));
                Ok(Some(STOP_DONE.into()))
            }
            GovernanceCommand::HideRecovery(checkpoint) => {
                let scope = self.state.network_scope_key();
                self.hidden_recoveries.insert(scope, checkpoint);
                Ok(None)
            }
            GovernanceCommand::DismissRotateHint => {
                self.save_reminders(|r| r.leaked_key = None)?;
                Ok(None)
            }
            GovernanceCommand::Rotate {
                file,
                old_password,
                new_file,
                new_password,
            } => {
                ensure!(
                    !IdentityPlan::exists(key),
                    "还有一次换密码没完成，先继续那一次。"
                );
                rotate(key, &file, &old_password, &new_file, &new_password)
                    .await
                    .map(Some)
            }
            GovernanceCommand::FinishRotation(password) => resume(key, &password).await.map(Some),
        }
    }
}
