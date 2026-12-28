//! Local Node joins use the owner socket; enrollment withdrawal proves this client's own key.

use crate::{
    manage::{ClientAccess, operator},
    onboarding,
};
use anyhow::{Result, ensure};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::PathBuf;
use vibeface_client::Enrollment;
use zeroize::Zeroizing;

#[derive(Subcommand)]
pub enum LifecycleCommand {
    /// Read this local Node's terminal-started join without starting or resuming it.
    NodeJoinStatus {
        /// Write the confirmation short code atomically to a new owner-only file when confirming.
        #[arg(long)]
        code_output: Option<PathBuf>,
    },
    /// Check an invite from this local, uninitialized Node before joining it.
    NodeJoinCheck {
        /// Invite link; `-` reads it from standard input. The link is never printed.
        link: String,
    },
    /// Request cancellation of this local Node's terminal-started join.
    ///
    /// The reply reports its current status. Use node-join-status to observe completion;
    /// an approval that completed first remains joined. A webpage's join keeps its owner.
    NodeJoinCancel,
    /// Withdraw this client's saved enrollment using its original join ID and identity.
    ///
    /// No new join is submitted. If approval completed first, the reply reports joined;
    /// resume the original enrollment to verify and save membership.
    WithdrawEnrollment,
    /// Discard a never-submitted or conclusively ended saved enrollment.
    DiscardEnrollment,
}

pub async fn run(access: &ClientAccess, command: LifecycleCommand) -> Result<()> {
    match &command {
        LifecycleCommand::WithdrawEnrollment => {}
        LifecycleCommand::DiscardEnrollment => {
            ensure!(
                access.node.is_none() && access.url.is_none(),
                "saved enrollment retains its original target; omit --url and --node"
            );
        }
        LifecycleCommand::NodeJoinStatus { .. }
        | LifecycleCommand::NodeJoinCheck { .. }
        | LifecycleCommand::NodeJoinCancel => {
            ensure!(
                access.node.is_none() && access.url.is_none(),
                "local Node join commands use --data-dir, not --node or --url"
            );
        }
    }
    let result = match command {
        LifecycleCommand::NodeJoinStatus { code_output } => {
            if let Some(path) = code_output.as_deref() {
                onboarding::ensure_new_private_output_target(path, "code output file")?;
            }
            let mut result = operator(&access.data_dir, "node_join_status", json!({})).await?;
            if let Some(path) = code_output.as_deref()
                && result["status"] == "confirming"
                && let Some(code) = result["code"].as_str().map(str::to_owned)
            {
                let code = Zeroizing::new(code);
                onboarding::write_new_private_secret(path, &code, "code output file")?;
                if let Some(obj) = result.as_object_mut() {
                    obj.remove("code");
                    obj.insert("code_saved".to_owned(), Value::Bool(true));
                }
            }
            result
        }
        LifecycleCommand::NodeJoinCheck { link } => {
            let link = onboarding::read_bounded_invite(link, !access.json)?;
            operator(&access.data_dir, "node_join_check", check_params(&link)?).await?
        }
        LifecycleCommand::NodeJoinCancel => {
            operator(&access.data_dir, "node_join_cancel", json!({})).await?
        }
        LifecycleCommand::WithdrawEnrollment => {
            let key = access.unlock()?;
            ensure!(
                Enrollment::pending(&key),
                "no saved enrollment; there is no original join ID to withdraw"
            );
            Enrollment::withdraw_pending(&key).await?
        }
        LifecycleCommand::DiscardEnrollment => {
            let key = access.unlock()?;
            Enrollment::discard_finished(&key)?;
            json!({"discarded": true})
        }
    };
    onboarding::print_json(&result, access.json)
}

fn check_params(link: &str) -> Result<Value> {
    let link = onboarding::validate_bounded_invite(link)?;
    Ok(json!({"link": link.as_str()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Options {
        #[command(subcommand)]
        command: LifecycleCommand,
    }

    #[test]
    fn named_lifecycle_commands_parse_without_membership_options() -> Result<()> {
        assert!(matches!(
            Options::try_parse_from(["client", "node-join-status"])?.command,
            LifecycleCommand::NodeJoinStatus { code_output: None }
        ));
        assert!(matches!(
            Options::try_parse_from(["client", "node-join-status", "--code-output", "/tmp/code"])?
                .command,
            LifecycleCommand::NodeJoinStatus {
                code_output: Some(_)
            }
        ));
        assert!(matches!(
            Options::try_parse_from(["client", "node-join-cancel"])?.command,
            LifecycleCommand::NodeJoinCancel
        ));
        assert!(matches!(
            Options::try_parse_from(["client", "withdraw-enrollment"])?.command,
            LifecycleCommand::WithdrawEnrollment
        ));
        assert!(matches!(
            Options::try_parse_from(["client", "discard-enrollment"])?.command,
            LifecycleCommand::DiscardEnrollment
        ));
        let parsed = Options::try_parse_from(["client", "node-join-check", "-"])?;
        let LifecycleCommand::NodeJoinCheck { link } = parsed.command else {
            anyhow::bail!("expected the invite-check command")
        };
        assert_eq!(link, "-");
        assert!(Options::try_parse_from(["client", "node-join-check"]).is_err());
        assert!(Options::try_parse_from(["client", "withdraw-enrollment", "another-id"]).is_err());
        assert!(Options::try_parse_from(["client", "discard-enrollment", "another-id"]).is_err());
        Ok(())
    }

    #[test]
    fn invite_check_sends_only_the_link_to_the_owner_socket() -> Result<()> {
        assert_eq!(
            check_params("  vibeface1fixture\n")?,
            json!({"link":"vibeface1fixture"})
        );
        for invalid in [
            "".to_owned(),
            "\n".into(),
            "fixture\nsecond-line".into(),
            "x".repeat(4097),
        ] {
            assert!(check_params(&invalid).is_err());
        }
        let secret = "private-invite\0contents";
        assert!(
            !check_params(secret)
                .unwrap_err()
                .to_string()
                .contains("private-invite")
        );
        Ok(())
    }
}
