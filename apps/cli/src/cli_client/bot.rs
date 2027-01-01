//! CLI commands for persistent named bots (`vibeface bot <list|create|get|update|send|decide|import-turn|import-status>`).
use crate::{cli_client::session::Profile, manage::ClientAccess};
use anyhow::{Context as _, Result, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use vibeface_client::{
    BotCreateRequest, BotDecideRequest, BotDecision, BotImportTurnRequest, BotIntent,
    BotSendRequest, BotUpdateRequest, DEFAULT_BOT_AGENT, TicketDraft,
};

#[derive(Args)]
pub struct BotOptions {
    #[command(flatten)]
    pub client: ClientAccess,
    #[command(subcommand)]
    pub command: BotCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliBotIntent {
    Chat,
    Ticket,
}

impl From<CliBotIntent> for BotIntent {
    fn from(value: CliBotIntent) -> Self {
        match value {
            CliBotIntent::Chat => Self::Chat,
            CliBotIntent::Ticket => Self::Ticket,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliBotDecision {
    Dispatch,
    Dismiss,
}

impl From<CliBotDecision> for BotDecision {
    fn from(value: CliBotDecision) -> Self {
        match value {
            CliBotDecision::Dispatch => Self::Dispatch,
            CliBotDecision::Dismiss => Self::Dismiss,
        }
    }
}

#[derive(Subcommand)]
pub enum BotCommand {
    /// Sync one completed exchange from JSON on stdin without triggering inference.
    ImportTurn,
    /// Check the original import receipt using the same JSON on stdin.
    ImportStatus,
    /// List persistent named bots sorted by activity.
    List,
    /// Create a persistent named bot.
    Create {
        /// Display name for the bot.
        #[arg(long)]
        name: String,
        /// Persistent system instructions.
        #[arg(long, default_value = "")]
        instructions: String,
        /// Persistent non-secret memory.
        #[arg(long, default_value = "")]
        memory: String,
        /// Descriptive project context.
        #[arg(long, default_value = "")]
        project: String,
        /// One-shot chat provider and default task agent (`codex`, `claude`, `antigravity`).
        #[arg(long, default_value = DEFAULT_BOT_AGENT)]
        agent: String,
        /// Optional default model (omit when unset).
        #[arg(long)]
        model: Option<String>,
        /// Optional default target Node device ID (omit when unset).
        #[arg(long)]
        target_node: Option<String>,
        /// Default working directory for draft tickets.
        #[arg(long, default_value = "")]
        cwd: String,
        /// Stable caller-generated protocol ID for idempotency (defaults to a fresh UUID).
        #[arg(long)]
        call_ref: Option<String>,
    },
    /// Read a bot profile and paginated thread messages without starting work.
    Get {
        bot_id: String,
        /// Opaque pagination token to load earlier messages.
        #[arg(long)]
        before: Option<String>,
        /// Maximum number of messages to return.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Replace all editable fields of a bot profile using compare-and-replace revision matching.
    Update {
        bot_id: String,
        /// Expected current revision of the bot profile.
        #[arg(long)]
        revision: String,
        /// Display name for the bot.
        #[arg(long)]
        name: String,
        /// Persistent system instructions.
        #[arg(long, default_value = "")]
        instructions: String,
        /// Persistent non-secret memory.
        #[arg(long, default_value = "")]
        memory: String,
        /// Descriptive project context.
        #[arg(long, default_value = "")]
        project: String,
        /// Explicit one-shot chat provider (`codex`, `claude`, `antigravity`).
        #[arg(long)]
        agent: String,
        /// Optional default model (omit to clear).
        #[arg(long)]
        model: Option<String>,
        /// Optional default target Node device ID (omit to clear).
        #[arg(long)]
        target_node: Option<String>,
        /// Default working directory for draft tickets.
        #[arg(long, default_value = "")]
        cwd: String,
        /// Stable caller-generated protocol ID for idempotency (defaults to a fresh UUID).
        #[arg(long)]
        call_ref: Option<String>,
    },
    /// Append a user message to a bot thread (never dispatches tickets directly).
    Send {
        bot_id: String,
        /// Message text to send to the bot.
        #[arg(long)]
        content: String,
        /// Intent: `chat` (default) or `ticket` (guarantees a reviewable draft).
        #[arg(long, value_enum, default_value_t = CliBotIntent::Chat)]
        intent: CliBotIntent,
        /// Stable caller-generated protocol ID for idempotency (defaults to a fresh UUID).
        #[arg(long)]
        call_ref: Option<String>,
    },
    /// Decide a pending ticket proposal (`dispatch` with reviewed draft, or `dismiss` without draft).
    Decide {
        bot_id: String,
        /// Proposal ID to decide.
        #[arg(long)]
        proposal_id: String,
        /// Decision to apply (`dispatch` or `dismiss`).
        #[arg(long, value_enum)]
        decision: CliBotDecision,
        /// Reviewed ticket title (required for `dispatch`, forbidden for `dismiss`).
        #[arg(long)]
        title: Option<String>,
        /// Reviewed ticket prompt (required for `dispatch`, forbidden for `dismiss`).
        #[arg(long)]
        prompt: Option<String>,
        /// Reviewed ticket working directory (required for `dispatch`, forbidden for `dismiss`).
        #[arg(long)]
        cwd: Option<String>,
        /// Reviewed ticket agent (`codex`, `claude`, `antigravity`; required for `dispatch`).
        #[arg(long)]
        agent: Option<String>,
        /// Reviewed target Node device ID (required for `dispatch`, forbidden for `dismiss`).
        #[arg(long)]
        target_node: Option<String>,
        /// Reviewed model override (optional for `dispatch`, forbidden for `dismiss`).
        #[arg(long)]
        model: Option<String>,
        /// Stable caller-generated protocol ID for idempotency (defaults to a fresh UUID).
        #[arg(long)]
        call_ref: Option<String>,
    },
}

fn resolve_call_ref(call_ref: Option<String>) -> Result<String> {
    let resolved = call_ref.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    vibeface_protocol::validate_id(&resolved).map_err(anyhow::Error::msg)?;
    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
fn build_create_request(
    name: String,
    instructions: String,
    memory: String,
    project: String,
    agent: String,
    model: Option<String>,
    target_node: Option<String>,
    cwd: String,
    call_ref: Option<String>,
) -> Result<BotCreateRequest> {
    let req = BotCreateRequest {
        call_ref: resolve_call_ref(call_ref)?,
        name,
        instructions,
        memory,
        project,
        agent,
        model,
        target_node,
        cwd,
    };
    req.validate().map_err(anyhow::Error::msg)?;
    Ok(req)
}

#[allow(clippy::too_many_arguments)]
fn build_update_request(
    bot_id: String,
    revision: String,
    name: String,
    instructions: String,
    memory: String,
    project: String,
    agent: String,
    model: Option<String>,
    target_node: Option<String>,
    cwd: String,
    call_ref: Option<String>,
) -> Result<BotUpdateRequest> {
    let req = BotUpdateRequest {
        bot_id,
        revision,
        call_ref: resolve_call_ref(call_ref)?,
        name,
        instructions,
        memory,
        project,
        agent,
        model,
        target_node,
        cwd,
    };
    req.validate().map_err(anyhow::Error::msg)?;
    Ok(req)
}

fn build_send_request(
    bot_id: String,
    content: String,
    intent: CliBotIntent,
    call_ref: Option<String>,
) -> Result<BotSendRequest> {
    let req = BotSendRequest {
        work: None,
        bot_id,
        content,
        call_ref: resolve_call_ref(call_ref)?,
        intent: intent.into(),
    };
    req.validate().map_err(anyhow::Error::msg)?;
    Ok(req)
}

#[allow(clippy::too_many_arguments)]
fn build_decide_request(
    bot_id: String,
    proposal_id: String,
    decision: CliBotDecision,
    title: Option<String>,
    prompt: Option<String>,
    cwd: Option<String>,
    agent: Option<String>,
    target_node: Option<String>,
    model: Option<String>,
    call_ref: Option<String>,
) -> Result<BotDecideRequest> {
    let decision: BotDecision = decision.into();
    let draft = match decision {
        BotDecision::Dispatch => {
            let title = title.context("--title is required when --decision dispatch")?;
            let prompt = prompt.context("--prompt is required when --decision dispatch")?;
            let cwd = cwd.context("--cwd is required when --decision dispatch")?;
            let agent = agent.context("--agent is required when --decision dispatch")?;
            let target_node =
                Some(target_node.context("--target-node is required when --decision dispatch")?);
            Some(TicketDraft {
                depends_on: Vec::new(),
                title,
                prompt,
                cwd,
                target_node,
                agent,
                model,
            })
        }
        BotDecision::Dismiss => {
            ensure!(
                title.is_none()
                    && prompt.is_none()
                    && cwd.is_none()
                    && agent.is_none()
                    && target_node.is_none()
                    && model.is_none(),
                "--decision dismiss must omit draft flags (--title, --prompt, --cwd, --agent, --target-node, --model)"
            );
            None
        }
    };
    let req = BotDecideRequest {
        bot_id,
        proposal_id,
        call_ref: resolve_call_ref(call_ref)?,
        decision,
        draft,
    };
    req.validate().map_err(anyhow::Error::msg)?;
    Ok(req)
}

pub async fn run(options: BotOptions) -> Result<()> {
    let profile = Profile::open(&options.client)?;
    let client = profile.client().await?;
    match options.command {
        action @ (BotCommand::ImportTurn | BotCommand::ImportStatus) => {
            let req: BotImportTurnRequest = serde_json::from_reader(std::io::stdin().lock())?;
            let ack = match action {
                BotCommand::ImportTurn => {
                    client.bot_import_turn(&req).await.with_context(|| {
                        crate::onboarding::WriteRequest {
                            method: "bot_import_turn",
                            call_ref: req.call_ref.clone(),
                            target_node: profile.endpoint.node_id().to_owned(),
                        }
                    })?
                }
                _ => client.bot_import_status(&req).await?,
            };
            profile.print(&ack)
        }
        BotCommand::List => {
            let bots = client.bot_list().await?;
            profile.print(&json!({ "bots": bots }))
        }
        BotCommand::Create {
            name,
            instructions,
            memory,
            project,
            agent,
            model,
            target_node,
            cwd,
            call_ref,
        } => {
            let req = build_create_request(
                name,
                instructions,
                memory,
                project,
                agent,
                model,
                target_node,
                cwd,
                call_ref,
            )?;
            let call_ref = req.call_ref.clone();
            let bot =
                client
                    .bot_create(req)
                    .await
                    .with_context(|| crate::onboarding::WriteRequest {
                        method: "bot_create",
                        call_ref,
                        target_node: profile.endpoint.node_id().to_owned(),
                    })?;
            profile.print(&bot)
        }
        BotCommand::Get {
            bot_id,
            before,
            limit,
        } => {
            let thread = client.bot_get(&bot_id, before.as_deref(), limit).await?;
            profile.print(&thread)
        }
        BotCommand::Update {
            bot_id,
            revision,
            name,
            instructions,
            memory,
            project,
            agent,
            model,
            target_node,
            cwd,
            call_ref,
        } => {
            let req = build_update_request(
                bot_id,
                revision,
                name,
                instructions,
                memory,
                project,
                agent,
                model,
                target_node,
                cwd,
                call_ref,
            )?;
            let call_ref = req.call_ref.clone();
            let bot =
                client
                    .bot_update(req)
                    .await
                    .with_context(|| crate::onboarding::WriteRequest {
                        method: "bot_update",
                        call_ref,
                        target_node: profile.endpoint.node_id().to_owned(),
                    })?;
            profile.print(&bot)
        }
        BotCommand::Send {
            bot_id,
            content,
            intent,
            call_ref,
        } => {
            let req = build_send_request(bot_id, content, intent, call_ref)?;
            let call_ref = req.call_ref.clone();
            let thread =
                client
                    .bot_send(req)
                    .await
                    .with_context(|| crate::onboarding::WriteRequest {
                        method: "bot_send",
                        call_ref,
                        target_node: profile.endpoint.node_id().to_owned(),
                    })?;
            profile.print(&thread)
        }
        BotCommand::Decide {
            bot_id,
            proposal_id,
            decision,
            title,
            prompt,
            cwd,
            agent,
            target_node,
            model,
            call_ref,
        } => {
            let req = build_decide_request(
                bot_id,
                proposal_id,
                decision,
                title,
                prompt,
                cwd,
                agent,
                target_node,
                model,
                call_ref,
            )?;
            let call_ref = req.call_ref.clone();
            let thread =
                client
                    .bot_decide(req)
                    .await
                    .with_context(|| crate::onboarding::WriteRequest {
                        method: "bot_decide",
                        call_ref,
                        target_node: profile.endpoint.node_id().to_owned(),
                    })?;
            profile.print(&thread)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        bot: BotOptions,
    }

    #[test]
    fn parses_all_six_bot_subcommands_with_shared_client_access() {
        let list = TestCli::try_parse_from(["bot", "--json", "list"]).unwrap();
        assert!(list.bot.client.json);
        assert!(matches!(list.bot.command, BotCommand::List));

        let create = TestCli::try_parse_from([
            "bot",
            "create",
            "--name",
            "Ops",
            "--project",
            "vibeface",
            "--cwd",
            "/repo",
            "--call-ref",
            "ref-create-1",
        ])
        .unwrap();
        let BotCommand::Create {
            name,
            instructions,
            memory,
            project,
            agent,
            model,
            target_node,
            cwd,
            call_ref,
        } = create.bot.command
        else {
            panic!("expected create");
        };
        let req = build_create_request(
            name,
            instructions,
            memory,
            project,
            agent,
            model,
            target_node,
            cwd,
            call_ref,
        )
        .unwrap();
        assert_eq!(req.call_ref, "ref-create-1");
        assert_eq!(req.agent, "codex");
        assert_eq!(req.model, None);
        assert_eq!(req.target_node, None);

        let get =
            TestCli::try_parse_from(["bot", "get", "bot-1", "--before", "cur-1", "--limit", "20"])
                .unwrap();
        assert!(matches!(
            get.bot.command,
            BotCommand::Get {
                ref bot_id,
                before: Some(ref before),
                limit: Some(20)
            } if bot_id == "bot-1" && before == "cur-1"
        ));

        let update = TestCli::try_parse_from([
            "bot",
            "update",
            "bot-1",
            "--revision",
            "rev-1",
            "--name",
            "Ops 2",
            "--agent",
            "claude",
            "--call-ref",
            "ref-update-1",
        ])
        .unwrap();
        let BotCommand::Update {
            bot_id,
            revision,
            name,
            instructions,
            memory,
            project,
            agent,
            model,
            target_node,
            cwd,
            call_ref,
        } = update.bot.command
        else {
            panic!("expected update");
        };
        let req = build_update_request(
            bot_id,
            revision,
            name,
            instructions,
            memory,
            project,
            agent,
            model,
            target_node,
            cwd,
            call_ref,
        )
        .unwrap();
        assert_eq!(req.bot_id, "bot-1");
        assert_eq!(req.revision, "rev-1");
        assert_eq!(req.agent, "claude");
        assert_eq!(req.model, None);

        let send = TestCli::try_parse_from([
            "bot",
            "send",
            "bot-1",
            "--content",
            "Draft a fix",
            "--intent",
            "ticket",
            "--call-ref",
            "ref-send-1",
        ])
        .unwrap();
        let BotCommand::Send {
            bot_id,
            content,
            intent,
            call_ref,
        } = send.bot.command
        else {
            panic!("expected send");
        };
        let req = build_send_request(bot_id, content, intent, call_ref).unwrap();
        assert_eq!(req.intent, BotIntent::Ticket);
        assert_eq!(req.call_ref, "ref-send-1");

        let decide = TestCli::try_parse_from([
            "bot",
            "decide",
            "bot-1",
            "--proposal-id",
            "prop-1",
            "--decision",
            "dispatch",
            "--title",
            "Fix bug",
            "--prompt",
            "Run tests",
            "--cwd",
            "/repo",
            "--agent",
            "codex",
            "--target-node",
            "node-1",
            "--call-ref",
            "ref-decide-1",
        ])
        .unwrap();
        let BotCommand::Decide {
            bot_id,
            proposal_id,
            decision,
            title,
            prompt,
            cwd,
            agent,
            target_node,
            model,
            call_ref,
        } = decide.bot.command
        else {
            panic!("expected decide");
        };
        let req = build_decide_request(
            bot_id,
            proposal_id,
            decision,
            title,
            prompt,
            cwd,
            agent,
            target_node,
            model,
            call_ref,
        )
        .unwrap();
        assert_eq!(req.decision, BotDecision::Dispatch);
        assert_eq!(req.draft.unwrap().target_node.as_deref(), Some("node-1"));
    }

    #[test]
    fn write_builders_enforce_call_ref_and_decide_guards() {
        // Omitting --call-ref still yields a valid non-empty UUID protocol ID.
        let generated = build_create_request(
            "Ops".into(),
            String::new(),
            String::new(),
            String::new(),
            "codex".into(),
            None,
            None,
            String::new(),
            None,
        )
        .unwrap();
        assert!(vibeface_protocol::validate_id(&generated.call_ref).is_ok());

        // Invalid call_ref is rejected.
        assert!(
            build_send_request(
                "bot-1".into(),
                "hi".into(),
                CliBotIntent::Chat,
                Some("bad/ref".into())
            )
            .is_err()
        );

        // Dismiss with any draft flag fails fast.
        assert!(
            build_decide_request(
                "bot-1".into(),
                "prop-1".into(),
                CliBotDecision::Dismiss,
                Some("Unexpected".into()),
                None,
                None,
                None,
                None,
                None,
                Some("ref-1".into()),
            )
            .is_err()
        );

        // Dispatch missing required draft fields fails fast without prompting.
        assert!(
            build_decide_request(
                "bot-1".into(),
                "prop-1".into(),
                CliBotDecision::Dispatch,
                Some("Only title".into()),
                None,
                None,
                None,
                None,
                None,
                Some("ref-2".into()),
            )
            .is_err()
        );

        // Secret flags are never accepted by clap.
        assert!(
            TestCli::try_parse_from(["bot", "create", "--name", "Ops", "--api-key", "sk-1"])
                .is_err()
        );
    }
}
