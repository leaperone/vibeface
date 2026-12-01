//! What a dispatched work does about itself through its own scoped access: a progress note, and
//! a question to the bot that dispatched it. Both are written on the work's progress stream by
//! the Node that runs it, in the same transaction as what they cause.
use super::{Store, event_about_from, scheduler, work};
use crate::{
    crypto::LocalIdentity,
    model::*,
    scheduling::AdmissionReceipt,
    work::{Signal, WorkState},
};
use anyhow::{Context as _, Result, ensure};
use rusqlite::{Connection, TransactionBehavior};

/// The progress event that carries question `question_id` in this conversation, and its work.
pub(crate) fn asked_work_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    question_id: &str,
) -> Result<Option<(HashedEvent, String)>> {
    let Some(event) = event_about_from(
        connection,
        network,
        conversation,
        "work_progress",
        question_id,
    )?
    else {
        return Ok(None);
    };
    let work_id = match &event.event.body {
        EventBody::WorkProgress {
            work_id,
            question: Some(question),
            ..
        } if question.question_id == question_id => work_id.clone(),
        _ => return Ok(None),
    };
    Ok(Some((event, work_id)))
}

/// The run of the work a scoped access names. It is an error unless this Node, still a member
/// of `network`, runs it for `conversation`.
fn access_run_from(
    connection: &Connection,
    network: &str,
    local: &str,
    conversation: &str,
    work_id: &str,
) -> Result<crate::work::WorkRecord> {
    super::authorize_node_from(connection, network, local)?;
    let record = work::load_run(connection, work_id)?.context("work not found on this device")?;
    let shared = super::reduce::work_from(connection, network, work_id)?
        .context("work not found in this network")?;
    ensure!(
        record.conversation == conversation
            && shared.conversation_id == conversation
            && shared.target_node == local
            && matches!(record.kind, WorkKind::Agent(_)),
        "work belongs to another conversation or device"
    );
    Ok(record)
}

impl Store {
    /// The work that asked question `question_id` in this conversation.
    pub(crate) fn asked_work(
        &self,
        network: &str,
        conversation: &str,
        question_id: &str,
    ) -> Result<Option<String>> {
        Ok(
            asked_work_from(&self.connection, network, conversation, question_id)?
                .map(|(_, work_id)| work_id),
        )
    }

    /// The state of the work a scoped access names; see `access_run_from`.
    pub(crate) fn work_access_state(
        &self,
        network: &str,
        local: &str,
        conversation: &str,
        work_id: &str,
    ) -> Result<WorkState> {
        Ok(access_run_from(&self.connection, network, local, conversation, work_id)?.state)
    }

    /// Writes `text` as the running work's progress. `false` when it already reads that.
    pub(crate) fn work_note(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        conversation: &str,
        work_id: &str,
        text: &str,
        at: i64,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = access_run_from(&tx, network, &identity.device_id()?, conversation, work_id)?;
        ensure!(
            matches!(before.state, WorkState::Running { .. }),
            "this work is no longer running"
        );
        let (after, _) = work::apply_signal_from(
            &tx,
            &self.blob_dir,
            identity,
            network,
            work_id,
            Signal::Note {
                summary: text.into(),
                at_ms: at,
            },
            at,
        )?;
        tx.commit()?;
        Ok(after.progress != before.progress)
    }

    /// Records the running work's question once and wakes the bot that dispatched it: a turn
    /// on this Node when it schedules the conversation, else a delivery to the Node that does.
    /// Asking the same text again writes nothing and returns the first question's receipt.
    /// Returns the question's ID, its receipt and whether it was written now.
    pub(crate) fn ask_dispatcher(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        conversation: &str,
        work_id: &str,
        text: &str,
        at: i64,
    ) -> Result<(String, AdmissionReceipt, bool)> {
        ensure!(
            !text.trim().is_empty() && text.len() <= MAX_WORK_QUESTION_BYTES,
            "a question to the dispatcher is 1-{MAX_WORK_QUESTION_BYTES} bytes"
        );
        let local = identity.device_id()?;
        let question_id = WorkQuestion::id(work_id, text);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = access_run_from(&tx, network, &local, conversation, work_id)?;
        let written = asked_work_from(&tx, network, conversation, &question_id)?.is_none();
        if written {
            ensure!(
                matches!(record.state, WorkState::Running { .. }),
                "this work is no longer running"
            );
            work::apply_signal_from(
                &tx,
                &self.blob_dir,
                identity,
                network,
                work_id,
                Signal::Asked(
                    WorkQuestion {
                        question_id: question_id.clone(),
                        text: text.into(),
                    },
                    at,
                ),
                at,
            )?;
        }
        let receipt =
            scheduler::admit_work_question_from(&tx, network, &local, conversation, &question_id)?;
        tx.commit()?;
        Ok((question_id, receipt, written))
    }
}
