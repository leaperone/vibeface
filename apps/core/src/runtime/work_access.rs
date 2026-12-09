//! A dispatched work's own scoped access. It reuses the bot turns' token table and tool entry:
//! the token names one work of one conversation, authorizes `work_note` and `ask_dispatcher`
//! only, and stops with the work.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use super::*;
use crate::clock::now_ms;
use crate::model::{MAX_WORK_QUESTION_BYTES, WorkQuestion};
use crate::tools::{Approval, Execution, FailureStage, Tool, ToolOutcome};
use crate::work::{WorkSpec, WorkState};
use std::collections::{BTreeMap, HashMap};

/// Two notes of one work are at least this far apart.
const NOTE_INTERVAL_MS: i64 = crate::work::PROGRESS_INTERVAL_MS;
/// A work asks its dispatcher this many different questions at most, this far apart.
const MAX_QUESTIONS: usize = 5;
const QUESTION_INTERVAL_MS: i64 = 30_000;
/// A call that beats the Node's record of the turn's start waits this long for it.
const START_WAIT: Duration = Duration::from_secs(3);
/// Maximum remembered Codex work thread shells for follow-up token rebinding.
const MAX_WORK_SHELLS: usize = 512;

struct WorkGrant {
    token: String,
    /// Issued for this work's start, so the provider hands it over. A Codex thread's Shell
    /// already holds a reused one.
    fresh: bool,
    note_at_ms: i64,
    questions: Vec<(String, i64)>,
}

struct ShellBinding {
    token: String,
    touched: u64,
}

#[derive(Default)]
pub(super) struct WorkGrants {
    live: HashMap<String, WorkGrant>,
    /// The token each Codex work thread's Shell started with. Codex fixes a thread's Shell
    /// environment when it starts, so a later work in the thread is bound to the same token
    /// for as long as that work runs.
    shells: HashMap<String, ShellBinding>,
    next_shell_seq: u64,
}

impl WorkGrants {
    fn touch_seq(&mut self) -> u64 {
        self.next_shell_seq = self.next_shell_seq.wrapping_add(1);
        self.next_shell_seq
    }

    fn trim_shells(&mut self, max_shells: usize) {
        while self.shells.len() > max_shells {
            let live_tokens: std::collections::HashSet<&str> = self
                .live
                .values()
                .map(|grant| grant.token.as_str())
                .collect();
            let victim = self
                .shells
                .iter()
                .filter(|(_, binding)| !live_tokens.contains(binding.token.as_str()))
                .min_by_key(|(_, binding)| binding.touched)
                .map(|(thread, _)| thread.clone());
            let Some(victim) = victim else {
                break;
            };
            self.shells.remove(&victim);
        }
    }
}

/// What a provider gives the work it starts: its token's Shell environment and the guide.
pub(crate) struct WorkLaunch {
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) guide: String,
}

impl WorkLaunch {
    /// The work's prompt with the guide after it, for a provider whose sessions keep no
    /// instructions of their own between works.
    pub(crate) fn prompt(&self, prompt: &str) -> String {
        format!("{prompt}\n\n{}", self.guide)
    }
}

/// The one wording every provider's work reads.
pub(crate) fn work_guide(cli: &Path) -> String {
    let cli = crate::manager::tool_executable(cli);
    format!(
        "A Vibeface bot dispatched this work. Two optional commands in your shell reach it, with access to this work only:\n{cli} tool work_note --json '{{\"text\":\"SHORT_PROGRESS_NOTE\"}}'\nleaves a note the bot and the user see as this work's progress.\n{cli} tool ask_dispatcher --json '{{\"question\":\"YOUR_QUESTION\"}}'\nasks the bot that dispatched this work. It returns at once and the answer arrives later as a new message in this session, so go on with what you can or end your turn saying what you wait for.\nEvery other tool is refused. Do not read or print the credential variables these commands use."
    )
}

fn denied(reason: impl std::fmt::Display) -> anyhow::Error {
    Execution::NotStarted
        .with(Approval::Denied)
        .failure(anyhow::anyhow!("{reason}"))
}

impl Runtime {
    fn work_grants(&self) -> std::sync::MutexGuard<'_, WorkGrants> {
        self.work_grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Registers the access of a work about to start. Cursor gets none: its Shell environment
    /// belongs to a process several works share. A Codex work in an existing thread gets the
    /// token that thread's Shell started with, when this Node started it for a work and no
    /// running work holds it.
    pub(super) async fn grant_work_access(
        &self,
        network: &str,
        work: &WorkSpec,
        thread: Option<&str>,
    ) {
        let WorkKind::Agent(provider) = work.kind else {
            return;
        };
        if self.tool_url.get().is_none() {
            return;
        }
        // A question goes where the work's result goes. A work a delegated task's turn or a
        // workspace assignment dispatched reports to a session of its own, which a question
        // does not reach, so such a work gets no access.
        if matches!(
            crate::scheduling::Trigger::tag_of(&work.trigger),
            Some(crate::scheduling::TriggerTag::Task | crate::scheduling::TriggerTag::Assignment)
        ) {
            return;
        }
        let (token, fresh) = match (provider, thread) {
            (Provider::Cursor, _) => return,
            (Provider::Codex, Some(thread)) => {
                let mut grants = self.work_grants();
                let seq = grants.touch_seq();
                match grants.shells.get_mut(thread) {
                    Some(binding) => {
                        binding.touched = seq;
                        (binding.token.clone(), false)
                    }
                    None => return,
                }
            }
            _ => (uuid::Uuid::new_v4().to_string(), true),
        };
        {
            let mut tokens = self.agent_tokens.lock().await;
            if tokens.contains_key(&token) {
                return;
            }
            tokens.insert(
                token.clone(),
                AgentAccess::Work {
                    network_id: network.into(),
                    conversation_id: work.conversation.clone(),
                    work_id: work.work_id.clone(),
                },
            );
        }
        self.work_grants().live.insert(
            work.work_id.clone(),
            WorkGrant {
                token,
                fresh,
                note_at_ms: 0,
                questions: vec![],
            },
        );
    }

    /// What the provider starting `work_id` hands it; `None` when it has no access of its own
    /// to hand over.
    pub(crate) fn work_launch(&self, work_id: &str) -> Option<WorkLaunch> {
        let token = self
            .work_grants()
            .live
            .get(work_id)
            .filter(|grant| grant.fresh)
            .map(|grant| grant.token.clone())?;
        let url = self.tool_url.get()?.clone();
        let cli = crate::sibling_cli().ok()?;
        Some(WorkLaunch {
            env: BTreeMap::from([
                ("VIBEFACE_NODE_URL".into(), url),
                ("VIBEFACE_TOOL_TOKEN".into(), token),
            ]),
            guide: work_guide(&cli),
        })
    }

    /// The Codex thread started for `work_id` keeps that work's token in its Shell.
    pub(super) fn bind_work_shell(&self, work_id: &str, thread: &str) {
        let mut grants = self.work_grants();
        if let Some(token) = grants
            .live
            .get(work_id)
            .filter(|grant| grant.fresh)
            .map(|grant| grant.token.clone())
        {
            let touched = grants.touch_seq();
            grants
                .shells
                .insert(thread.into(), ShellBinding { token, touched });
            grants.trim_shells(MAX_WORK_SHELLS);
        }
    }

    /// Releases a remembered Codex work thread shell once the thread itself is closed/deleted
    /// and no work is actively using its token.
    pub(super) fn unbind_work_shell(&self, thread: &str) {
        let mut grants = self.work_grants();
        let in_use = grants.shells.get(thread).is_some_and(|binding| {
            grants
                .live
                .values()
                .any(|grant| grant.token == binding.token)
        });
        if !in_use {
            grants.shells.remove(thread);
        }
    }

    /// Ends the access of a work that ended or never started.
    pub(super) async fn revoke_work_access(&self, work_id: &str) {
        let Some(grant) = ({
            let mut grants = self.work_grants();
            let removed = grants.live.remove(work_id);
            grants.trim_shells(MAX_WORK_SHELLS);
            removed
        }) else {
            return;
        };
        let mut tokens = self.agent_tokens.lock().await;
        if tokens
            .get(&grant.token)
            .is_some_and(|access| access.work_id() == Some(work_id))
        {
            tokens.remove(&grant.token);
        }
    }

    /// Waits for the work to be recorded as running; anything else refuses the call.
    async fn work_access_running(
        &self,
        network: &str,
        conversation: &str,
        work_id: &str,
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + START_WAIT;
        loop {
            let state = {
                let (network, conversation, work_id) = (
                    network.to_owned(),
                    conversation.to_owned(),
                    work_id.to_owned(),
                );
                let local = self.identity.device_id()?;
                self.store
                    .call("work_access.state", move |store| {
                        store.work_access_state(&network, &local, &conversation, &work_id)
                    })
                    .await?
            };
            match state {
                WorkState::Running { .. } => return Ok(()),
                WorkState::Accepted | WorkState::Starting { .. }
                    if tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                WorkState::Accepted | WorkState::Starting { .. } => {
                    bail!("this work's turn is not recorded as started yet; try again shortly")
                }
                WorkState::Interrupting { .. } => bail!("this work is being stopped"),
                WorkState::Finished { .. } | WorkState::Unverified { .. } => {
                    bail!("this work has ended, and its access with it")
                }
            }
        }
    }

    /// The tool entry of a work's own access. Only its two tools pass, and only while the work
    /// it names runs here for the conversation it names.
    pub(super) async fn run_work_tool(
        self: &Arc<Self>,
        access: &AgentAccess,
        tool: Tool,
        args: &Value,
        stage: &mut FailureStage,
    ) -> Result<ToolOutcome> {
        let _work = self.maintenance.enter()?;
        let (network, conversation) = (access.network_id(), access.conversation_id());
        let work_id = access.work_id().context("not a work's access")?;
        if !tool.effect().offered_to_work() {
            return Err(denied(format_args!(
                "{} is not offered to a dispatched work; it has work_note and ask_dispatcher only",
                tool.name()
            )));
        }
        if !self.writable() {
            return Err(denied("Node execution authority is unavailable"));
        }
        if !self.work_grants().live.contains_key(work_id) {
            return Err(denied("this work has ended, and its access with it"));
        }
        self.work_access_running(network, conversation, work_id)
            .await
            .map_err(denied)?;
        *stage = FailureStage::Execution;
        let now = now_ms();
        let (identity, call_network, call_conversation, call_work) = (
            self.identity.clone(),
            network.to_owned(),
            conversation.to_owned(),
            work_id.to_owned(),
        );
        if tool == Tool::WorkNote {
            let text = field(args, "text")?.to_owned();
            let previous = {
                let mut grants = self.work_grants();
                let grant = grants.live.get_mut(work_id).context("work access ended")?;
                ensure!(
                    now >= grant.note_at_ms + NOTE_INTERVAL_MS,
                    "work_note takes one note every {} seconds; this one was not recorded",
                    NOTE_INTERVAL_MS / 1000
                );
                std::mem::replace(&mut grant.note_at_ms, now)
            };
            let written = self
                .store
                .tool_transaction("work_access.note", move |store| {
                    store.work_note(
                        &identity,
                        &call_network,
                        &call_conversation,
                        &call_work,
                        &text,
                        now,
                    )
                })
                .await;
            let written = match written {
                Ok(written) => written,
                Err(error) => {
                    if let Some(grant) = self.work_grants().live.get_mut(work_id) {
                        grant.note_at_ms = previous;
                    }
                    return Err(error);
                }
            };
            if written {
                self.publish_changed(network, conversation, Changed::Work(work_id));
            }
            return Ok(Execution::Applied.result(json!({"work_id":work_id,"recorded":true})));
        }
        let question = field(args, "question")?.to_owned();
        ensure!(
            question.len() <= MAX_WORK_QUESTION_BYTES,
            "a question to the dispatcher is 1-{MAX_WORK_QUESTION_BYTES} bytes"
        );
        let question_id = WorkQuestion::id(work_id, &question);
        // A question this access already asked is a retry: it reads back and costs nothing.
        let reserved = {
            let mut grants = self.work_grants();
            let grant = grants.live.get_mut(work_id).context("work access ended")?;
            if grant.questions.iter().any(|(id, _)| *id == question_id) {
                false
            } else {
                ensure!(
                    grant.questions.len() < MAX_QUESTIONS,
                    "this work already asked its dispatcher {MAX_QUESTIONS} questions; go on with what you know, or end your turn saying what you need"
                );
                ensure!(
                    grant
                        .questions
                        .last()
                        .is_none_or(|(_, at)| now >= at + QUESTION_INTERVAL_MS),
                    "ask_dispatcher takes one new question every {} seconds; this one was not asked",
                    QUESTION_INTERVAL_MS / 1000
                );
                grant.questions.push((question_id.clone(), now));
                true
            }
        };
        let asked = self
            .store
            .tool_transaction("work_access.ask", move |store| {
                store.ask_dispatcher(
                    &identity,
                    &call_network,
                    &call_conversation,
                    &call_work,
                    &question,
                    now,
                )
            })
            .await;
        let (question_id, receipt, written) = match asked {
            Ok(asked) => asked,
            Err(error) => {
                // A refusal frees the slot; an unknown commit keeps it for the retry.
                if reserved
                    && vibeface_control::tool_receipt::EffectReceipt::from_error(&error).is_none()
                    && let Some(grant) = self.work_grants().live.get_mut(work_id)
                {
                    grant.questions.retain(|(id, _)| *id != question_id);
                }
                return Err(error);
            }
        };
        if written {
            self.publish_changed(network, conversation, Changed::Work(work_id));
            self.schedule_wakeup.notify_one();
            self.outbox_wakeup.notify_one();
        }
        Ok(Execution::Applied.result(json!({"work_id":work_id,"question_id":question_id,
            "asked":true,"delivery":receipt,
            "next":"The bot that dispatched this work was asked. Its answer arrives later as a new message in this session. Go on with what you can, or end your turn saying what you wait for."})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_grants_trims_inactive_shells_without_evicting_live_ones() {
        let mut grants = WorkGrants::default();
        grants.live.insert(
            "w-live".into(),
            WorkGrant {
                token: "tok-live".into(),
                fresh: true,
                note_at_ms: 0,
                questions: vec![],
            },
        );
        let seq = grants.touch_seq();
        grants.shells.insert(
            "t-live".into(),
            ShellBinding {
                token: "tok-live".into(),
                touched: seq,
            },
        );
        for i in 0..10 {
            let seq = grants.touch_seq();
            grants.shells.insert(
                format!("t-{i:02}"),
                ShellBinding {
                    token: format!("tok-{i:02}"),
                    touched: seq,
                },
            );
        }
        grants.trim_shells(4);
        assert_eq!(grants.shells.len(), 4);
        assert!(grants.shells.contains_key("t-live"));
        assert!(grants.shells.contains_key("t-09"));
        assert!(!grants.shells.contains_key("t-00"));
    }
}
