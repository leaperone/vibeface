use crate::api::{InputDelivery, InputReceiptStage, InputRejectionCode, PendingInput};

struct InputStatusDescriptor {
    label: &'static str,
    #[allow(dead_code)]
    attention: bool,
    #[allow(dead_code)]
    active: bool,
}

fn delivery_descriptor(delivery: InputDelivery) -> InputStatusDescriptor {
    match delivery {
        InputDelivery::Saved => InputStatusDescriptor {
            label: "本地已保存",
            attention: false,
            active: false,
        },
        InputDelivery::Submitting => InputStatusDescriptor {
            label: "正在发送给连接的设备",
            attention: false,
            active: true,
        },
        InputDelivery::Accepted => InputStatusDescriptor {
            label: "连接的设备已接收",
            attention: false,
            active: false,
        },
        InputDelivery::Unknown => InputStatusDescriptor {
            label: "是否送达尚未确认",
            attention: true,
            active: false,
        },
    }
}

fn receipt_descriptor(stage: InputReceiptStage) -> InputStatusDescriptor {
    match stage {
        InputReceiptStage::EntryAccepted => InputStatusDescriptor {
            label: "连接的设备已接收",
            attention: false,
            active: false,
        },
        InputReceiptStage::OwnerAccepted => InputStatusDescriptor {
            label: "执行设备已接纳",
            attention: false,
            active: false,
        },
        InputReceiptStage::Submitting => InputStatusDescriptor {
            label: "提交已登记，等待执行服务确认",
            attention: false,
            active: true,
        },
        InputReceiptStage::ProviderAccepted => InputStatusDescriptor {
            label: "执行服务已接受输入",
            attention: false,
            active: true,
        },
        InputReceiptStage::Associated => InputStatusDescriptor {
            label: "已确认回合归属",
            attention: false,
            active: false,
        },
        InputReceiptStage::Refused => InputStatusDescriptor {
            label: "已拒绝",
            attention: true,
            active: false,
        },
        InputReceiptStage::Unknown => InputStatusDescriptor {
            label: "补充是否进入当前工作尚未确认",
            attention: true,
            active: false,
        },
    }
}

pub fn pending_input_label(pending: &PendingInput) -> String {
    if pending.rejection_code == Some(InputRejectionCode::InputMissing) {
        return "这条输入的送达结果仍未确认".into();
    }
    if let Some(rejected) = &pending.rejected {
        return format!("已拒绝 · {rejected}");
    }
    if pending.delivery == InputDelivery::Unknown
        && pending.receipt.as_ref().is_some_and(|receipt| {
            receipt.stage == InputReceiptStage::Refused && receipt.retry_safe
        })
    {
        return "重试请求待确认".into();
    }
    if let Some(receipt) = &pending.receipt {
        receipt_descriptor(receipt.stage).label.to_owned()
    } else {
        delivery_descriptor(pending.delivery).label.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::InputReceipt;
    use crate::wire::InputTarget;
    use serde_json::json;

    #[test]
    fn pending_input_label_matches_ts_cases() {
        let receipt = InputReceipt {
            message_id: "input".into(),
            target: InputTarget::BotMain {
                bot_id: "bot".into(),
            },
            stage: InputReceiptStage::Refused,
            actual_turn_id: None,
            reason: None,
            retry_safe: true,
            control_event: None,
        };
        let base = PendingInput {
            operation_id: "input".into(),
            conversation_id: "chat".into(),
            message_id: "input".into(),
            text: "原始输入".into(),
            target: json!({"kind": "bot_main", "bot_id": "bot"}),
            delivery: InputDelivery::Unknown,
            receipt: Some(receipt.clone()),
            rejection_code: None,
            rejected: None,
            entry_device_id: "node".into(),
            release_expected_event: None,
            release_command_id: None,
        };
        assert_eq!(pending_input_label(&base), "重试请求待确认");
        assert_eq!(
            pending_input_label(&PendingInput {
                delivery: InputDelivery::Accepted,
                ..base.clone()
            }),
            "已拒绝"
        );
        assert_eq!(
            pending_input_label(&PendingInput {
                rejected: Some("对话已改变".into()),
                ..base.clone()
            }),
            "已拒绝 · 对话已改变"
        );
        assert_eq!(
            pending_input_label(&PendingInput {
                rejection_code: Some(InputRejectionCode::InputMissing),
                rejected: Some("对话已改变".into()),
                ..base
            }),
            "这条输入的送达结果仍未确认"
        );
    }
}
