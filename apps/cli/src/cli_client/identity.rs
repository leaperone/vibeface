use crate::{manage::ClientAccess, onboarding};
use anyhow::{Result, bail, ensure};
use clap::{Args, Subcommand};
use serde_json::json;
use std::path::PathBuf;
use vibeface_client::{IdentityOperationState, IdentityPlan};

#[derive(Args)]
pub struct IdentityOptions {
    /// Protected channel holding the password for the recovery file belonging to this saved
    /// identity operation.
    #[arg(long, global = true)]
    recovery_password_fd: Option<i64>,
    /// Owner-private file holding the password for the recovery file belonging to this saved
    /// identity operation on one line.
    #[arg(long, global = true, conflicts_with = "recovery_password_fd")]
    recovery_password_file: Option<PathBuf>,
    #[command(subcommand)]
    command: IdentityCommand,
}

#[derive(Subcommand)]
enum IdentityCommand {
    /// Inspect saved public metadata without repairing files or contacting a Node.
    Status,
    /// Continue the exact saved operation, or query its receipt if already sent.
    Resume,
    /// Remove a never-sent or conclusively settled journal; keep the recovery backup.
    Discard,
}

pub async fn run(access: &ClientAccess, options: IdentityOptions) -> Result<()> {
    ensure!(
        access.url.is_none() && access.node.is_none(),
        "saved identity operations retain their original target; omit --url and --node"
    );
    let mut key = access.unlock()?;
    if !IdentityPlan::exists(&key) {
        if matches!(options.command, IdentityCommand::Status) {
            return onboarding::print_json(&json!({"plan":null}), access.json);
        }
        bail!("there is no saved identity operation");
    }
    let password = onboarding::read_recovery_password(
        options.recovery_password_file.as_deref(),
        options.recovery_password_fd,
        "saved recovery password",
        false,
        !access.json,
    )?;
    match options.command {
        IdentityCommand::Status => onboarding::print_json(
            &json!({"plan":IdentityPlan::inspect(&key, password.as_str())?}),
            access.json,
        ),
        IdentityCommand::Discard => {
            IdentityPlan::discard_saved(&key, password.as_str())?;
            onboarding::print_json(
                &json!({"discarded":true,"backup_preserved":true}),
                access.json,
            )
        }
        IdentityCommand::Resume => {
            let mut plan = IdentityPlan::load(&key, password.as_str())?;
            let submitted = plan.submit(&mut key).await?;
            let state = plan.state();
            let info = IdentityPlan::inspect(&key, password.as_str())?;
            if state == IdentityOperationState::Applied {
                plan.discard()?;
            }
            ensure!(
                state != IdentityOperationState::Stopped,
                "the saved recovery was stopped; no new request was sent"
            );
            onboarding::print_json(
                &json!({"plan":info,"state":state,"result":submitted}),
                access.json,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        options: IdentityOptions,
    }

    #[test]
    fn identity_plan_parses_recovery_password_file_and_rejects_conflict() -> Result<()> {
        let parsed = Wrapper::try_parse_from([
            "identity-plan",
            "resume",
            "--recovery-password-file",
            "/tmp/recovery.pass",
        ])?;
        assert!(matches!(parsed.options.command, IdentityCommand::Resume));
        assert_eq!(
            parsed.options.recovery_password_file.as_deref(),
            Some(std::path::Path::new("/tmp/recovery.pass"))
        );
        assert!(parsed.options.recovery_password_fd.is_none());

        let global = Wrapper::try_parse_from([
            "identity-plan",
            "--recovery-password-file",
            "/tmp/recovery.pass",
            "status",
        ])?;
        assert!(matches!(global.options.command, IdentityCommand::Status));
        assert_eq!(
            global.options.recovery_password_file.as_deref(),
            Some(std::path::Path::new("/tmp/recovery.pass"))
        );

        assert!(
            Wrapper::try_parse_from([
                "identity-plan",
                "resume",
                "--recovery-password-file",
                "/tmp/recovery.pass",
                "--recovery-password-fd",
                "3",
            ])
            .is_err()
        );
        Ok(())
    }
}
