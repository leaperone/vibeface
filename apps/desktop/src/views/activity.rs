use crate::ui::{Job, Message, Question, SentBotMessage, Work};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default)]
pub struct RequestRun {
    pub message_id: String,
    pub text: String,
    pub files: bool,
    pub created_at_ms: i64,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Follow {
    Request,
    Unknown,
    AnswerLoop,
}

fn task_message(
    trigger: &str,
    messages: &HashMap<String, &Message>,
    works: &HashMap<String, &Work>,
    jobs: &[Job],
) -> Option<String> {
    let mut trigger = trigger.to_owned();
    let mut seen = HashSet::new();
    while !trigger.is_empty() && seen.insert(trigger.clone()) {
        let message_id = jobs
            .iter()
            .find(|job| job.trigger == trigger)
            .and_then(|job| job.message_id.clone())
            .or_else(|| {
                ["message:", "bot_message:"]
                    .iter()
                    .find_map(|prefix| trigger.strip_prefix(prefix).map(str::to_owned))
            });
        if let Some(id) = message_id
            && let Some(message) = messages
                .get(&id)
                .filter(|message| message.role != "assistant")
        {
            return Some(message.message_id.clone());
        }
        if trigger.starts_with("schedule:")
            && trigger["schedule:".len()..]
                .rfind(':')
                .is_some_and(|index| index > 0)
        {
            return messages.values().find_map(|message| {
                (message.role == "assistant" && message.in_reply_to.as_deref() == Some(&trigger))
                    .then_some(message.message_id.clone())
            });
        }
        let work_id = trigger
            .strip_prefix("work:")
            .or_else(|| trigger.strip_prefix("task:"));
        trigger = work_id
            .and_then(|id| works.get(id).map(|work| work.trigger.clone()))
            .unwrap_or_default();
    }
    None
}

fn follow(
    trigger: &str,
    asking: &[String],
    messages: &HashMap<String, &Message>,
    works: &HashMap<String, &Work>,
    jobs: &[Job],
    questions: &HashMap<String, &Question>,
) -> (Follow, Option<String>) {
    let Some(message_id) = task_message(trigger, messages, works, jobs) else {
        return (Follow::Unknown, None);
    };
    let Some(source) = messages.get(&message_id) else {
        return (Follow::Unknown, None);
    };
    if source.role != "user" {
        return (Follow::Unknown, None);
    }
    let Some(answer_id) = source.answers.as_deref() else {
        return (Follow::Request, Some(source.message_id.clone()));
    };
    if asking.iter().any(|id| id == answer_id) {
        return (Follow::AnswerLoop, None);
    }
    let Some(question) = questions.get(answer_id).copied() else {
        return (Follow::Unknown, None);
    };
    asked(question, asking, messages, works, jobs, questions)
}

fn asked(
    question: &Question,
    asking: &[String],
    messages: &HashMap<String, &Message>,
    works: &HashMap<String, &Work>,
    jobs: &[Job],
    questions: &HashMap<String, &Question>,
) -> (Follow, Option<String>) {
    let Some(about) = question.about.as_ref() else {
        return (Follow::Unknown, None);
    };
    let mut requests = HashSet::<Option<String>>::new();
    let mut asking = asking.to_vec();
    asking.push(question.question_id.clone());
    for work in works.values().filter(|work| {
        work.target_node == about.node
            && (work.thread_id.as_deref() == Some(about.session_id.as_str())
                || work.thread.as_deref() == Some(about.session_id.as_str()))
    }) {
        let (kind, request) = follow(&work.trigger, &asking, messages, works, jobs, questions);
        if kind != Follow::AnswerLoop {
            requests.insert((kind == Follow::Request).then_some(request).flatten());
        }
    }
    if requests.len() == 1
        && let Some(request) = requests.into_iter().next().flatten()
    {
        return (Follow::Request, Some(request));
    }
    (Follow::Unknown, None)
}

fn task_active(state: &str) -> bool {
    matches!(
        state,
        "accepted"
            | "running"
            | "interrupting"
            | "dispatch_waiting"
            | "stop_waiting"
            | "stop_timed_out"
    )
}
fn in_unfinished_job_group(state: &str) -> bool {
    matches!(
        state,
        "pending_delivery" | "queued" | "steering" | "claimed" | "running" | "cancelling"
    )
}

fn run_of(
    request: Option<String>,
    by_id: &HashMap<String, &Message>,
    runs: &mut HashMap<String, RequestRun>,
) -> Option<String> {
    let id = request?;
    let message = by_id.get(&id)?;
    let text = message.text.trim();
    let names = message
        .attachments
        .iter()
        .map(|file| file.name.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let run = runs.entry(id.clone()).or_insert_with(|| RequestRun {
        message_id: id.clone(),
        text: if !text.is_empty() {
            message.text.clone()
        } else if !names.is_empty() {
            names.clone()
        } else {
            "消息".into()
        },
        files: text.is_empty() && !names.is_empty(),
        created_at_ms: message.created_at_ms,
        ..Default::default()
    });
    Some(run.message_id.clone())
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
    let by_question = questions
        .iter()
        .map(|question| (question.question_id.clone(), question))
        .collect::<HashMap<_, _>>();
    let mut known = HashMap::<String, Option<String>>::new();
    let mut request_of = |trigger: &str| {
        if let Some(request) = known.get(trigger) {
            return request.clone();
        }
        let (kind, request) = follow(trigger, &[], &by_id, &by_work, jobs, &by_question);
        let request = (kind == Follow::Request).then_some(request).flatten();
        known.insert(trigger.to_owned(), request.clone());
        request
    };
    let mut runs = HashMap::<String, RequestRun>::new();
    let mut loose = LooseActivity::default();
    for work in works.iter().rev() {
        if let Some(id) = run_of(request_of(&work.trigger), &by_id, &mut runs) {
            let run = runs.get_mut(&id).unwrap();
            run.works.push(work.clone());
            run.active |= task_active(&work.state);
        } else {
            loose.works.push(work.clone());
        }
    }
    for item in sent.iter().rev() {
        if let Some(id) = item
            .trigger
            .as_deref()
            .and_then(|trigger| run_of(request_of(trigger), &by_id, &mut runs))
        {
            runs.get_mut(&id).unwrap().sent.push(item.clone());
        } else {
            loose.sent.push(item.clone());
        }
    }
    for question in questions.iter().rev() {
        let (kind, request) = asked(question, &[], &by_id, &by_work, jobs, &by_question);
        if let Some(id) = run_of(
            (kind == Follow::Request).then_some(request).flatten(),
            &by_id,
            &mut runs,
        ) {
            runs.get_mut(&id).unwrap().questions.push(question.clone());
        } else {
            loose.questions.push(question.clone());
        }
    }
    for job in jobs {
        if in_unfinished_job_group(&job.state)
            && let Some(id) = run_of(request_of(&job.trigger), &by_id, &mut runs)
        {
            runs.get_mut(&id).unwrap().active = true;
        }
    }
    let order = messages
        .iter()
        .enumerate()
        .map(|(index, message)| (message.message_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut runs = runs.into_values().collect::<Vec<_>>();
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
    use vibeface_protocol::workspace::Attachment;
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
    #[test]
    fn uses_job_message_id_and_attachment_names() {
        let messages = vec![Message {
            message_id: "m1".into(),
            role: "user".into(),
            attachments: vec![
                Attachment {
                    hash: "a".into(),
                    size: 1,
                    name: "a.txt".into(),
                },
                Attachment {
                    hash: "b".into(),
                    size: 2,
                    name: "b.png".into(),
                },
            ],
            ..Default::default()
        }];
        let jobs = vec![Job {
            trigger: "opaque".into(),
            message_id: Some("m1".into()),
            state: "pending_delivery".into(),
            ..Default::default()
        }];
        let (runs, _) = request_runs(&messages, &[], &[], &[], &jobs);
        assert_eq!(runs[0].text, "a.txt、b.png");
        assert!(runs[0].files);
        assert!(runs[0].active);
    }
    #[test]
    fn follows_answer_chain_and_rejects_ambiguous_question_sessions() {
        let messages = vec![
            Message {
                message_id: "m1".into(),
                role: "user".into(),
                ..Default::default()
            },
            Message {
                message_id: "a1".into(),
                role: "user".into(),
                answers: Some("q1".into()),
                ..Default::default()
            },
            Message {
                message_id: "m2".into(),
                role: "user".into(),
                ..Default::default()
            },
        ];
        let works = vec![
            Work {
                work_id: "root".into(),
                trigger: "message:m1".into(),
                target_node: "n".into(),
                thread_id: Some("t".into()),
                ..Default::default()
            },
            Work {
                work_id: "answer".into(),
                trigger: "message:a1".into(),
                target_node: "n".into(),
                thread: Some("t".into()),
                ..Default::default()
            },
            Work {
                work_id: "other".into(),
                trigger: "message:m2".into(),
                target_node: "n".into(),
                thread_id: Some("t".into()),
                ..Default::default()
            },
        ];
        let questions = vec![Question {
            question_id: "q1".into(),
            about: Some(crate::ui::QuestionAbout {
                node: "n".into(),
                session_id: "t".into(),
                ..Default::default()
            }),
            ..Default::default()
        }];
        let (runs, _) = request_runs(&messages, &works[..2], &[], &questions, &[]);
        assert_eq!(runs[0].message_id, "m1");
        assert_eq!(runs[0].questions.len(), 1);
        let (_, loose) = request_runs(&messages, &works, &[], &questions, &[]);
        assert_eq!(loose.questions.len(), 1);
    }
}
