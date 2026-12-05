use crate::ui::{Job, Message, Question, SentBotMessage, Work};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default)]
pub struct RequestRun {
    pub message_id: String,
    pub text: String,
    pub files: bool,
    pub works: Vec<Work>,
    pub sent: Vec<SentBotMessage>,
    pub questions: Vec<Question>,
    pub active: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LooseActivity {
    pub works: Vec<Work>,
    pub sent: Vec<SentBotMessage>,
    pub questions: Vec<Question>,
}

fn request_for_trigger(
    trigger: &str,
    messages: &HashMap<String, &Message>,
    works: &HashMap<String, &Work>,
) -> Option<String> {
    let mut current = trigger.to_owned();
    let mut seen = HashSet::new();
    while seen.insert(current.clone()) {
        if let Some(id) = current.strip_prefix("message:") {
            return messages
                .get(id)
                .filter(|message| message.role == "user")
                .map(|message| message.message_id.clone());
        }
        if let Some(id) = current
            .strip_prefix("work:")
            .or_else(|| current.strip_prefix("task:"))
        {
            current = works.get(id)?.trigger.clone();
            continue;
        }
        let work = works.values().find(|work| work.trigger == current)?;
        current = work.trigger.clone();
    }
    None
}

pub fn request_runs(
    messages: &[Message],
    works: &[Work],
    sent: &[SentBotMessage],
    questions: &[Question],
    jobs: &[Job],
) -> (Vec<RequestRun>, LooseActivity) {
    let by_id = messages
        .iter()
        .map(|message| (message.message_id.clone(), message))
        .collect::<HashMap<_, _>>();
    let by_work = works
        .iter()
        .map(|work| (work.work_id.clone(), work))
        .collect::<HashMap<_, _>>();
    let mut runs = HashMap::<String, RequestRun>::new();
    let mut loose = LooseActivity::default();
    let ensure_run =
        |runs: &mut HashMap<String, RequestRun>, request: Option<String>| -> Option<String> {
            let id = request?;
            let message = by_id.get(&id)?;
            runs.entry(id.clone()).or_insert_with(|| RequestRun {
                message_id: id.clone(),
                text: if message.text.trim().is_empty() {
                    if message.attachments.is_empty() {
                        "消息".into()
                    } else {
                        "附件".into()
                    }
                } else {
                    message.text.clone()
                },
                files: message.text.trim().is_empty() && !message.attachments.is_empty(),
                ..Default::default()
            });
            Some(id)
        };
    for work in works.iter().rev() {
        let run = ensure_run(
            &mut runs,
            request_for_trigger(&work.trigger, &by_id, &by_work),
        );
        if let Some(id) = run {
            let run = runs.get_mut(&id).unwrap();
            run.active |= !matches!(
                work.state.as_str(),
                "finished" | "completed" | "failed" | "interrupted" | "rejected"
            );
            run.works.push(work.clone());
        } else {
            loose.works.push(work.clone());
        }
    }
    for item in sent.iter().rev() {
        if let Some(id) = ensure_run(
            &mut runs,
            item.trigger
                .as_deref()
                .and_then(|trigger| request_for_trigger(trigger, &by_id, &by_work)),
        ) {
            runs.get_mut(&id).unwrap().sent.push(item.clone());
        } else {
            loose.sent.push(item.clone());
        }
    }
    for question in questions.iter().rev() {
        let request = question.about.as_ref().and_then(|about| {
            works
                .iter()
                .filter(|work| {
                    work.target_node == about.node
                        && work.thread_id.as_deref() == Some(about.session_id.as_str())
                })
                .filter_map(|work| request_for_trigger(&work.trigger, &by_id, &by_work))
                .collect::<HashSet<_>>()
                .into_iter()
                .next()
        });
        if let Some(id) = ensure_run(&mut runs, request) {
            runs.get_mut(&id).unwrap().questions.push(question.clone());
        } else {
            loose.questions.push(question.clone());
        }
    }
    for job in jobs {
        if matches!(
            job.state.as_str(),
            "queued" | "claimed" | "running" | "steering" | "cancelling" | "reconciling"
        ) && let Some(id) = ensure_run(
            &mut runs,
            request_for_trigger(&job.trigger, &by_id, &by_work),
        ) {
            runs.get_mut(&id).unwrap().active = true;
        }
    }
    let mut runs = runs.into_values().collect::<Vec<_>>();
    let order = messages
        .iter()
        .enumerate()
        .map(|(index, message)| (message.message_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    runs.sort_by_key(|run| {
        std::cmp::Reverse(
            order
                .get(run.message_id.as_str())
                .copied()
                .unwrap_or_default(),
        )
    });
    (runs, loose)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_work_sent_and_questions_by_request_and_keeps_loose_rows() {
        let messages = vec![Message {
            message_id: "m1".into(),
            role: "user".into(),
            text: "请求".into(),
            ..Default::default()
        }];
        let works = vec![Work {
            work_id: "w1".into(),
            trigger: "message:m1".into(),
            state: "running".into(),
            ..Default::default()
        }];
        let sent = vec![
            SentBotMessage {
                message_id: "s1".into(),
                to: "bot-b".into(),
                trigger: Some("message:m1".into()),
                ..Default::default()
            },
            SentBotMessage {
                message_id: "s2".into(),
                ..Default::default()
            },
        ];
        let (runs, loose) = request_runs(&messages, &works, &sent, &[], &[]);
        assert_eq!(runs[0].message_id, "m1");
        assert!(runs[0].active);
        assert_eq!(runs[0].sent.len(), 1);
        assert_eq!(loose.sent.len(), 1);
    }
}
