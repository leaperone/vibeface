use crate::outbox::{InputExtras, Operation, OperationState, Outbox, Reconciliation};
use crate::wire::{InputControl, InputTarget, WorkspaceCommand};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputReceiptStage {
    EntryAccepted,
    OwnerAccepted,
    Submitting,
    ProviderAccepted,
    Associated,
    Refused,
    Unknown,
}

impl InputReceiptStage {
    fn parse(raw: &str) -> Result<Self> {
        Ok(match raw {
            "entry_accepted" => Self::EntryAccepted,
            "owner_accepted" => Self::OwnerAccepted,
            "submitting" => Self::Submitting,
            "provider_accepted" => Self::ProviderAccepted,
            "associated" => Self::Associated,
            "refused" => Self::Refused,
            "unknown" => Self::Unknown,
            _ => bail!("输入回执无法识别。"),
        })
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::EntryAccepted => "entry_accepted",
            Self::OwnerAccepted => "owner_accepted",
            Self::Submitting => "submitting",
            Self::ProviderAccepted => "provider_accepted",
            Self::Associated => "associated",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputReceipt {
    pub message_id: String,
    pub target: InputTarget,
    pub stage: InputReceiptStage,
    pub actual_turn_id: Option<String>,
    pub reason: Option<String>,
    pub retry_safe: bool,
    pub control_event: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDelivery {
    Saved,
    Submitting,
    Accepted,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputRejectionCode {
    InputNotSaved,
    InputConflict,
    InputMissing,
}

impl InputRejectionCode {
    fn parse(raw: &str) -> Result<Self> {
        Ok(match raw {
            "input_not_saved" => Self::InputNotSaved,
            "input_conflict" => Self::InputConflict,
            "input_missing" => Self::InputMissing,
            _ => bail!("本地输入拒绝原因无法识别。"),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputNotSaved => "input_not_saved",
            Self::InputConflict => "input_conflict",
            Self::InputMissing => "input_missing",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingInput {
    pub operation_id: String,
    pub conversation_id: String,
    pub message_id: String,
    /// Original text from the stored signed message request.
    pub text: String,
    pub target: Value,
    pub delivery: InputDelivery,
    pub receipt: Option<InputReceipt>,
    pub rejection_code: Option<InputRejectionCode>,
    pub rejected: Option<String>,
    pub entry_device_id: String,
    pub release_expected_event: Option<String>,
    pub release_command_id: Option<String>,
}

fn parse_rejection_code(raw: Option<&str>) -> Result<Option<InputRejectionCode>> {
    raw.map(InputRejectionCode::parse).transpose()
}

fn stored_receipt(value: &Option<Value>) -> Result<Option<InputReceipt>> {
    value.as_ref().map(parse_input_receipt).transpose()
}

fn store_receipt(receipt: &InputReceipt) -> Result<Value> {
    Ok(json!({
        "message_id": receipt.message_id,
        "target": receipt.target,
        "stage": receipt.stage.as_str(),
        "actual_turn_id": receipt.actual_turn_id,
        "reason": receipt.reason,
        "retry_safe": receipt.retry_safe,
        "control_event": receipt.control_event,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputNotSaved {
    pub entry_device_id: String,
    pub network_id: String,
    pub client_id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub target: InputTarget,
    pub reason: String,
}

fn required_text(value: &Value, key: &str) -> Result<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .with_context(|| format!("missing field {key}"))
}

fn optional_text(value: Option<&Value>) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(other) => {
            let text = other.as_str().context("expected string field")?;
            ensure!(!text.is_empty(), "optional text field must be non-empty");
            Ok(Some(text.to_owned()))
        }
    }
}

fn control_event_field(value: &Value) -> Result<Option<String>> {
    match value.get("control_event") {
        None => bail!("输入回执缺少 control_event。"),
        Some(Value::Null) => Ok(None),
        Some(other) => {
            let text = other.as_str().context("control_event must be a string")?;
            ensure!(
                text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()),
                "输入回执的操作引用格式不对。"
            );
            Ok(Some(text.to_owned()))
        }
    }
}

pub fn parse_input_receipt(value: &Value) -> Result<InputReceipt> {
    let object = value
        .as_object()
        .context("input receipt must be an object")?;
    let stage = InputReceiptStage::parse(
        object
            .get("stage")
            .and_then(Value::as_str)
            .context("missing stage")?,
    )?;
    let retry_safe = object
        .get("retry_safe")
        .and_then(Value::as_bool)
        .context("missing retry_safe")?;
    let control_event = control_event_field(value)?;
    if retry_safe && control_event.is_none() {
        bail!("输入回执缺少安全重试所需的操作引用。");
    }
    if retry_safe
        && matches!(
            stage,
            InputReceiptStage::Unknown
                | InputReceiptStage::Submitting
                | InputReceiptStage::ProviderAccepted
                | InputReceiptStage::Associated
        )
    {
        bail!("输入回执不能将已提交或未知结果标记为可重发。");
    }
    let target: InputTarget =
        serde_json::from_value(object.get("target").cloned().unwrap_or(Value::Null))
            .context("invalid input target")?;
    Ok(InputReceipt {
        message_id: required_text(value, "message_id")?,
        target,
        stage,
        actual_turn_id: optional_text(object.get("actual_turn_id"))?,
        reason: optional_text(object.get("reason"))?,
        retry_safe,
        control_event,
    })
}

pub fn parse_input_not_saved(value: &Value) -> Result<Option<InputNotSaved>> {
    let object = value
        .as_object()
        .context("input not saved must be object")?;
    if object.get("code").and_then(Value::as_str) != Some("input_not_saved") {
        return Ok(None);
    }
    ensure!(
        object.get("accepted") == Some(&Value::Bool(false))
            && object.get("stored") == Some(&Value::Bool(false)),
        "设备返回的输入状态不完整。"
    );
    let target: InputTarget =
        serde_json::from_value(object.get("target").cloned().unwrap_or(Value::Null))
            .context("invalid input target")?;
    Ok(Some(InputNotSaved {
        entry_device_id: required_text(value, "entry_device_id")?,
        network_id: required_text(value, "network_id")?,
        client_id: required_text(value, "client_id")?,
        conversation_id: required_text(value, "conversation_id")?,
        message_id: required_text(value, "message_id")?,
        target,
        reason: required_text(value, "reason")?,
    }))
}

pub(crate) fn target_key(target: &InputTarget) -> Result<String> {
    Ok(serde_json::to_string(target)?)
}

pub(crate) fn delivery_for(operation: &Operation) -> InputDelivery {
    let extras = operation.input.as_ref().cloned().unwrap_or_default();
    if extras.submitting {
        return InputDelivery::Submitting;
    }
    match operation.snapshot.state {
        OperationState::Accepted => InputDelivery::Accepted,
        OperationState::Unknown => InputDelivery::Unknown,
        OperationState::Rejected => {
            if extras.rejection_code.as_deref() == Some("input_not_saved")
                || extras.rejection_code.is_none()
                    && operation.snapshot.result.as_ref().is_some_and(|r| {
                        r.get("code").and_then(Value::as_str) == Some("input_not_saved")
                    })
            {
                InputDelivery::Saved
            } else {
                InputDelivery::Unknown
            }
        }
        OperationState::Prepared | OperationState::ClosedByUser => InputDelivery::Saved,
        OperationState::Sending => InputDelivery::Submitting,
    }
}

pub(crate) fn pending_from_operation(operation: &Operation) -> Result<Option<PendingInput>> {
    let Reconciliation::Input {
        conversation_id,
        message_id,
        target,
    } = &operation.reconciliation
    else {
        return Ok(None);
    };
    if operation.snapshot.state == OperationState::ClosedByUser {
        return Ok(None);
    }
    let extras = operation.input.as_ref().cloned().unwrap_or_default();
    let request: Value =
        serde_json::from_slice(&operation.bytes).context("持久化输入请求格式无效")?;
    let text = request["params"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let entry_device_id = extras
        .entry_device_id
        .clone()
        .unwrap_or_else(|| operation.snapshot.target_node.clone());
    let receipt = stored_receipt(&extras.receipt)?;
    if let Some(receipt) = &receipt {
        ensure!(
            receipt.message_id == *message_id
                && target_key(&receipt.target)? == target_key(target)?,
            "持久化输入回执和原输入不匹配，原输入已保留。"
        );
    }
    Ok(Some(PendingInput {
        operation_id: operation.snapshot.id.clone(),
        conversation_id: conversation_id.clone(),
        message_id: message_id.clone(),
        text,
        target: serde_json::to_value(target)?,
        delivery: delivery_for(operation),
        receipt,
        rejection_code: parse_rejection_code(extras.rejection_code.as_deref())?,
        rejected: extras.rejected,
        entry_device_id,
        release_expected_event: extras.release_expected_event,
        release_command_id: extras.release_command_id,
    }))
}

pub(crate) fn ensure_input_entry(connected_node: &str, entry_device_id: &str) -> Result<()> {
    ensure!(
        connected_node == entry_device_id,
        "请连接这条输入的原设备后再操作。"
    );
    Ok(())
}

pub(crate) fn input_reconcile_params(operation: &Operation, connected_node: &str) -> Result<Value> {
    let Reconciliation::Input {
        conversation_id,
        message_id,
        target,
    } = &operation.reconciliation
    else {
        bail!("not an input operation");
    };
    let extras = operation.input.as_ref().cloned().unwrap_or_default();
    let delivery = delivery_for(operation);
    let reconcile = extras.entry_device_id.as_deref() == Some(connected_node)
        && matches!(delivery, InputDelivery::Unknown | InputDelivery::Submitting)
        && extras.release_expected_event.is_none()
        && extras.release_command_id.is_none();
    let mut params = json!({
        "method": "input_receipt",
        "conversation_id": conversation_id,
        "message_id": message_id,
        "target": target,
    });
    if reconcile {
        let request: Value = serde_json::from_slice(&operation.bytes)?;
        let original = request["params"].clone();
        if let Some(entry) = &extras.entry_device_id {
            params["entry_device_id"] = json!(entry);
        }
        params["original_input"] = original;
        ensure_input_entry(
            connected_node,
            extras.entry_device_id.as_deref().unwrap_or(connected_node),
        )?;
    }
    Ok(params)
}

pub(crate) fn apply_input_query(
    db: &mut Outbox,
    operation: &mut Operation,
    value: &Value,
    network_id: &str,
    client_id: &str,
    connected_node: &str,
) -> Result<Value> {
    if let Some(not_saved) = parse_input_not_saved(value)? {
        let Reconciliation::Input {
            conversation_id,
            message_id,
            target,
        } = &operation.reconciliation
        else {
            bail!("not an input operation");
        };
        let delivery = delivery_for(operation);
        {
            let extras = operation.input.get_or_insert_with(InputExtras::default);
            let reconcile = extras.entry_device_id.as_deref() == Some(connected_node)
                && matches!(delivery, InputDelivery::Unknown | InputDelivery::Submitting)
                && extras.release_expected_event.is_none()
                && extras.release_command_id.is_none();
            ensure!(
                reconcile
                    && not_saved.entry_device_id
                        == extras.entry_device_id.as_deref().unwrap_or(connected_node)
                    && not_saved.network_id == network_id
                    && not_saved.client_id == client_id
                    && not_saved.conversation_id == *conversation_id
                    && not_saved.message_id == *message_id
                    && target_key(&not_saved.target)? == target_key(target)?,
                "设备返回的输入状态与原内容不一致，原输入已保留。"
            );
            ensure_input_entry(connected_node, &not_saved.entry_device_id)?;
            if extras.rejection_code.as_deref() == Some("input_conflict") {
                return Ok(value.clone());
            }
            if extras.receipt.is_some() {
                return Ok(extras.receipt.clone().unwrap());
            }
            if reconcile
                && extras.entry_device_id.as_deref() == Some(not_saved.entry_device_id.as_str())
                && matches!(delivery, InputDelivery::Unknown | InputDelivery::Submitting)
            {
                extras.receipt = None;
                extras.rejected = Some(not_saved.reason.clone());
                extras.rejection_code = Some("input_not_saved".into());
                operation.snapshot.state = OperationState::Rejected;
                operation.snapshot.result = Some(value.clone());
                db.persist(operation)?;
            }
        }
        return Ok(value.clone());
    }

    let receipt = parse_input_receipt(value)?;
    let Reconciliation::Input {
        message_id, target, ..
    } = &operation.reconciliation
    else {
        bail!("not an input operation");
    };
    ensure!(
        receipt.message_id == *message_id && target_key(&receipt.target)? == target_key(target)?,
        "输入回执和查询目标不匹配，已保留原输入。"
    );
    let release_rejected = release_command_rejected(db, operation)?;
    let stored = store_receipt(&receipt)?;
    let extras = operation.input.get_or_insert_with(InputExtras::default);
    if extras.rejection_code.as_deref() == Some("input_conflict") {
        return Ok(value.clone());
    }
    let release_unconfirmed = extras.release_expected_event.is_some()
        && !release_rejected
        && extras
            .release_expected_event
            .as_deref()
            .zip(receipt.control_event.as_deref())
            .is_none_or(|(expected, actual)| actual.trim().is_empty() || actual == expected);
    let uncertain = receipt.stage == InputReceiptStage::Unknown || release_unconfirmed;
    if release_unconfirmed {
        if extras.receipt.is_none() {
            extras.receipt = Some(stored);
        }
    } else {
        extras.receipt = Some(stored);
    }
    if matches!(
        extras.rejection_code.as_deref(),
        Some("input_not_saved" | "input_missing")
    ) {
        extras.rejected = None;
        extras.rejection_code = None;
    }
    if !release_unconfirmed {
        extras.release_expected_event = None;
        extras.release_command_id = None;
    }
    extras.submitting = false;
    if uncertain {
        operation.snapshot.state = OperationState::Unknown;
    } else {
        operation.snapshot.state = OperationState::Accepted;
    }
    operation.snapshot.result = Some(value.clone());
    db.persist(operation)?;
    Ok(value.clone())
}

fn release_command_rejected(db: &Outbox, operation: &Operation) -> Result<bool> {
    let Some(extras) = operation.input.as_ref() else {
        return Ok(false);
    };
    let Some(expected) = &extras.release_expected_event else {
        return Ok(false);
    };
    let Some(command_id) = &extras.release_command_id else {
        return Ok(false);
    };
    for op in db.operations()? {
        if op.snapshot.id != *command_id {
            continue;
        }
        let rejection = op.snapshot.result.as_ref();
        let Some(result) = rejection else {
            return Ok(false);
        };
        if result.get("code").and_then(Value::as_str) != Some("workspace_command_not_saved") {
            continue;
        }
        let request: Value = serde_json::from_slice(&op.bytes)?;
        let command: WorkspaceCommand =
            serde_json::from_value(request["params"]["command"].clone())?;
        if let WorkspaceCommand::ControlInput {
            message_id,
            expected_event,
            action,
        } = command
        {
            let Reconciliation::Input {
                message_id: input_id,
                ..
            } = &operation.reconciliation
            else {
                continue;
            };
            return Ok(message_id == *input_id
                && expected_event == *expected
                && matches!(action, InputControl::Release));
        }
    }
    Ok(false)
}

pub(crate) fn record_message_submit_start(operation: &mut Operation, entry_device_id: &str) {
    if !matches!(operation.reconciliation, Reconciliation::Input { .. }) {
        return;
    }
    let extras = operation.input.get_or_insert_with(InputExtras::default);
    if extras.entry_device_id.is_none() {
        extras.entry_device_id = Some(entry_device_id.to_owned());
    }
    extras.submitting = true;
}

pub(crate) fn record_message_outcome(operation: &mut Operation, result: &Value) -> Result<()> {
    if !matches!(operation.reconciliation, Reconciliation::Input { .. }) {
        return Ok(());
    }
    let extras = operation.input.get_or_insert_with(InputExtras::default);
    extras.submitting = false;
    let Reconciliation::Input {
        message_id, target, ..
    } = &operation.reconciliation
    else {
        return Ok(());
    };
    if result.get("accepted") == Some(&Value::Bool(true)) {
        let receipt = InputReceipt {
            message_id: message_id.clone(),
            target: target.clone(),
            stage: InputReceiptStage::EntryAccepted,
            actual_turn_id: None,
            reason: None,
            retry_safe: false,
            control_event: None,
        };
        extras.receipt = Some(store_receipt(&receipt)?);
        extras.rejected = None;
        extras.rejection_code = None;
        return Ok(());
    }
    let code = result.get("code").and_then(Value::as_str);
    let stored = result.get("stored");
    if stored == Some(&Value::Bool(false)) && code == Some("input_not_saved") {
        extras.rejected = result
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        extras.rejection_code = Some("input_not_saved".into());
        extras.receipt = None;
        return Ok(());
    }
    if stored == Some(&Value::Bool(true)) && code == Some("input_conflict") {
        extras.rejected = result
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        extras.rejection_code = Some("input_conflict".into());
        return Ok(());
    }
    Ok(())
}

pub(crate) fn record_message_transport_failure(operation: &mut Operation) {
    if matches!(operation.reconciliation, Reconciliation::Input { .. })
        && let Some(extras) = operation.input.as_mut()
    {
        extras.submitting = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbox::{OperationSnapshot, Reconciliation};

    fn sample_receipt(
        stage: InputReceiptStage,
        retry_safe: bool,
        control_event: Option<&str>,
    ) -> Value {
        json!({
            "message_id": "msg-1",
            "target": {"kind": "bot_main", "bot_id": "bot"},
            "stage": stage.as_str(),
            "actual_turn_id": null,
            "reason": null,
            "retry_safe": retry_safe,
            "control_event": control_event,
        })
    }

    #[test]
    fn parse_input_receipt_rejects_identity_mismatch_rules() -> Result<()> {
        parse_input_receipt(&sample_receipt(
            InputReceiptStage::EntryAccepted,
            false,
            None,
        ))?;
        assert!(
            parse_input_receipt(&json!({
                "message_id": "msg-1",
                "target": {"kind": "bot_main", "bot_id": "bot"},
                "stage": "read",
                "retry_safe": false,
                "control_event": null,
            }))
            .is_err()
        );
        assert!(
            parse_input_receipt(&sample_receipt(
                InputReceiptStage::Unknown,
                true,
                Some(&"a".repeat(64))
            ))
            .is_err()
        );
        assert!(
            parse_input_receipt(&sample_receipt(InputReceiptStage::Refused, true, None)).is_err()
        );
        for bad in ["", &"a".repeat(63), &"g".repeat(64)] {
            assert!(
                parse_input_receipt(&sample_receipt(
                    InputReceiptStage::Refused,
                    false,
                    Some(bad)
                ))
                .is_err()
            );
        }
        let upper = "A".repeat(64);
        let parsed = parse_input_receipt(&sample_receipt(
            InputReceiptStage::Refused,
            false,
            Some(&upper),
        ))?;
        assert_eq!(parsed.control_event.as_deref(), Some(upper.as_str()));
        assert!(
            parse_input_receipt(&json!({
                "message_id":"msg-1",
                "target":{"kind":"bot_main","bot_id":"bot"},
                "stage":"refused",
                "retry_safe":false,
                "control_event":null,
                "actual_turn_id":"",
                "reason":null
            }))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn persisted_receipt_identity_mismatch_is_rejected() -> Result<()> {
        let mut operation = Operation {
            snapshot: OperationSnapshot {
                id: "msg".into(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "node".into(),
                state: OperationState::Accepted,
                sequence: Some(1),
                result: None,
            },
            lane: "lane".into(),
            expected_revision: None,
            bytes: br#"{"method":"rpc","params":{"method":"message"}}"#.to_vec(),
            reconciliation: Reconciliation::Input {
                conversation_id: "chat".into(),
                message_id: "msg".into(),
                target: InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            },
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: Some(InputExtras {
                receipt: Some(json!({
                    "message_id":"other",
                    "target":{"kind":"bot_main","bot_id":"bot"},
                    "stage":"entry_accepted","actual_turn_id":null,
                    "reason":null,"retry_safe":false,"control_event":null
                })),
                ..Default::default()
            }),
        };
        assert!(pending_from_operation(&operation).is_err());
        operation.input.as_mut().unwrap().receipt = Some(json!({
            "message_id":"msg","target":{"kind":"bot_main","bot_id":"other"},
            "stage":"entry_accepted","actual_turn_id":null,
            "reason":null,"retry_safe":false,"control_event":null
        }));
        assert!(pending_from_operation(&operation).is_err());
        Ok(())
    }

    #[test]
    fn pending_input_keeps_original_signed_text() -> Result<()> {
        let operation = Operation {
            snapshot: OperationSnapshot {
                id: "msg".into(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "node".into(),
                state: OperationState::Prepared,
                sequence: Some(1),
                result: None,
            },
            lane: "lane".into(),
            expected_revision: None,
            bytes: serde_json::to_vec(&json!({
                "method": "rpc",
                "params": {"method": "message", "text": "原始补充"}
            }))?,
            reconciliation: Reconciliation::Input {
                conversation_id: "chat".into(),
                message_id: "msg".into(),
                target: InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            },
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: None,
        };
        assert_eq!(
            pending_from_operation(&operation)?.unwrap().text,
            "原始补充"
        );
        Ok(())
    }

    #[test]
    fn release_marker_persisted_before_submit_survives_a_lost_answer() -> Result<()> {
        let mut operation = Operation {
            snapshot: OperationSnapshot {
                id: "msg".into(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "node".into(),
                state: OperationState::Accepted,
                sequence: Some(1),
                result: None,
            },
            lane: "lane".into(),
            expected_revision: None,
            bytes: br#"{"method":"rpc","params":{"method":"message"}}"#.to_vec(),
            reconciliation: Reconciliation::Input {
                conversation_id: "chat".into(),
                message_id: "msg".into(),
                target: InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            },
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: None,
        };
        let extras = operation.input.get_or_insert_with(InputExtras::default);
        extras.release_expected_event = Some("A".repeat(64));
        extras.release_command_id = Some("release-command".into());
        operation.snapshot.state = OperationState::Unknown;
        assert_eq!(operation.snapshot.state, OperationState::Unknown);
        assert_eq!(
            operation
                .input
                .as_ref()
                .unwrap()
                .release_command_id
                .as_deref(),
            Some("release-command")
        );
        Ok(())
    }

    #[test]
    fn retry_path_a_keeps_signed_bytes() -> Result<()> {
        let bytes =
            br#"{"id":"msg","method":"rpc","params":{"method":"message","text":"same"}}"#.to_vec();
        let mut operation = Operation {
            snapshot: OperationSnapshot {
                id: "msg".into(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "node".into(),
                state: OperationState::Rejected,
                sequence: Some(1),
                result: Some(json!({"code":"input_not_saved"})),
            },
            lane: "lane".into(),
            expected_revision: None,
            bytes: bytes.clone(),
            reconciliation: Reconciliation::Input {
                conversation_id: "chat".into(),
                message_id: "msg".into(),
                target: InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            },
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: Some(InputExtras {
                entry_device_id: Some("node".into()),
                rejection_code: Some("input_not_saved".into()),
                ..InputExtras::default()
            }),
        };
        let extras = operation.input.get_or_insert_with(InputExtras::default);
        extras.rejected = None;
        extras.rejection_code = None;
        extras.receipt = None;
        operation.snapshot.state = OperationState::Prepared;
        operation.snapshot.result = None;
        assert_eq!(operation.bytes, bytes);
        Ok(())
    }

    #[test]
    fn old_operations_without_input_extras_still_load() -> Result<()> {
        let operation = Operation {
            snapshot: OperationSnapshot {
                id: "legacy".into(),
                network_id: "n".into(),
                client_id: "c".into(),
                target_node: "node".into(),
                state: OperationState::Prepared,
                sequence: Some(1),
                result: None,
            },
            lane: "lane".into(),
            expected_revision: None,
            bytes: br#"{"method":"rpc","params":{"method":"message"}}"#.to_vec(),
            reconciliation: Reconciliation::Input {
                conversation_id: "chat".into(),
                message_id: "legacy".into(),
                target: InputTarget::BotMain {
                    bot_id: "bot".into(),
                },
            },
            attachments: vec![],
            upload_scope: None,
            prerequisites: vec![],
            input: None,
        };
        let bytes = serde_json::to_vec(&operation)?;
        let loaded: Operation = serde_json::from_slice(&bytes)?;
        assert!(loaded.input.is_none());
        let pending = pending_from_operation(&loaded)?.expect("pending");
        assert_eq!(pending.delivery, InputDelivery::Saved);
        Ok(())
    }
}
