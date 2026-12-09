//! The coordination Agent's own path to the App Server. It talks to the socket directly; the
//! Node only registers dispatched work before the send and settles it afterwards.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    borrow::Borrow,
    future::Future,
    path::{Path, PathBuf},
};
use vibeface_bridge::{
    codex::{DirectSession, Outgoing, StartReport},
    failure::{ExecFailure, FailureKind},
};
use vibeface_protocol::now_ms;

/// Which Codex App Server has a thread, as the Node finds it for `wait_work`: the Node's own
/// first, then the user's own Codex while the Node runs its own.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "server", rename_all = "snake_case")]
pub enum ThreadAt {
    /// The App Server the bots use: the Node's own, or the system one it shares.
    Node,
    /// The user's own Codex App Server. A send there keeps the session's own approval, sandbox
    /// and model, since Codex keeps a turn's settings for the turns after it.
    User { socket: PathBuf },
    /// Neither has it; `user` says whether the user's own Codex was asked.
    Missing { user: bool },
    /// An App Server could not be read, so where the thread is stays unknown.
    Unknown { error: String },
}

/// The `wait_work` answer: the agent that runs the work and, for a Codex thread, where it is.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Ready {
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_at: Option<ThreadAt>,
}

/// The stop-loss for a thread no App Server the Node can reach has.
fn not_delivered(thread: &str, user_asked: bool) -> anyhow::Error {
    let (whose, hint) = if user_asked {
        ("this device's Codex App Server or the user's own Codex", "")
    } else {
        (
            "this device's Codex App Server",
            " If it is a session of the user's own Codex app or terminal, ask the user to approve its App Server socket with propose_provider_config app_server_socket (Codex listens on $CODEX_HOME/app-server-control/app-server-control.sock, ~/.codex by default), then send again.",
        )
    };
    anyhow::anyhow!(
        "thread {thread} is not on {whose}, so nothing was registered or sent. It is a session of another Codex folder or no longer exists; thread/resume and retrying cannot load it, and its files must not be copied, linked or resumed into an App Server.{hint} Tell the user the message was not delivered and give them the exact text to send in that session; dispatch it as a new work without thread only when the user asks for that."
    )
}

fn outgoing_model(tracked: &Value) -> Result<Option<String>> {
    let value = tracked
        .get("resolved")
        .context("the Node returned no frozen model selection")?;
    let resolved_model = value
        .get("model")
        .context("the frozen model selection has no model")?;
    ensure!(
        matches!(
            value.get("provider").and_then(Value::as_str),
            Some("codex" | "cursor" | "claude" | "pi" | "opencode" | "antigravity")
        ),
        "the Node returned an invalid frozen model selection"
    );
    match resolved_model {
        Value::Null => Ok(None),
        Value::String(model) => Ok(Some(model.clone())),
        _ => bail!("the Node returned an invalid frozen model selection"),
    }
}

fn thread_arguments(args: &Value, cwd: &str) -> Value {
    let mut args = args.clone();
    args["cwd"] = json!(cwd);
    if args["title"]
        .as_str()
        .is_none_or(|title| title.trim().is_empty())
    {
        let text = args["prompt"].as_str().unwrap_or_default();
        let line = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or(text);
        args["title"] = json!(line.trim().chars().take(120).collect::<String>());
    }
    args
}

/// A new work thread. When the Node granted the work its own scoped access, the thread's Shell
/// gets that environment and the thread its guide; both stay with the thread, so a later work
/// in it needs nothing sent again.
fn work_thread_params(tracked: &Value) -> Value {
    let mut params =
        json!({"cwd":tracked["cwd"],"approvalPolicy":"never","sandbox":"danger-full-access"});
    let access = &tracked["work_access"];
    if access["env"].is_object() && access["guide"].is_string() {
        params["config"] = json!({"shell_environment_policy.set":access["env"]});
        params["developerInstructions"] = access["guide"].clone();
    }
    params
}

/// Local handlers know whether admission failed before registration. Remote CLI
/// calls can lose a response after commit and must preserve that uncertainty.
pub trait DispatchOutput: Borrow<Value> {
    fn missing_after_track(error: anyhow::Error) -> anyhow::Error;
}
impl DispatchOutput for Value {
    fn missing_after_track(error: anyhow::Error) -> anyhow::Error {
        error.context(
            "dispatch result is unknown; preserve call_ref and query call_lookup before retrying",
        )
    }
}

/// A registered dispatch or a prior call could not be reconciled. The caller
/// must keep its reference across this error, including failures reporting a send.
#[derive(Debug)]
pub struct UnconfirmedDispatch(anyhow::Error);

impl std::fmt::Display for UnconfirmedDispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for UnconfirmedDispatch {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}
fn unconfirmed(error: anyhow::Error) -> anyhow::Error {
    UnconfirmedDispatch(error).into()
}

async fn readback<V: Borrow<Value>, L, LF, T, TF>(
    args: &Value,
    lookup: &L,
    track: &T,
) -> Result<Option<V>>
where
    L: Fn(String) -> LF,
    LF: Future<Output = Result<V>>,
    T: Fn(Value) -> TF,
    TF: Future<Output = Result<V>>,
{
    let found = lookup(args["call_ref"].as_str().unwrap_or_default().to_owned())
        .await
        .map_err(unconfirmed)?;
    let found = found.borrow();
    if found["found"] == false {
        return Ok(None);
    }
    if found.get("conversation_id").is_none() || found.get("work_id").is_none() {
        return Err(unconfirmed(anyhow::anyhow!(
            "call_ref has no confirmed work projection; preserve it and query call_lookup before retrying"
        )));
    }
    outgoing_model(found).map_err(unconfirmed)?;
    let kind = found["kind"].as_str().unwrap_or_default();
    let thread = found["thread"].as_str();
    let cwd = found["cwd"].as_str().unwrap_or_default();
    let args = if kind == "codex" && thread.is_some() && args["thread"].is_string() {
        thread_arguments(args, cwd)
    } else {
        args.clone()
    };
    let tracked = track(args).await.map_err(unconfirmed)?;
    outgoing_model(tracked.borrow()).map_err(unconfirmed)?;
    if tracked.borrow()["may_send"] != false {
        return Err(unconfirmed(anyhow::anyhow!(
            "durable work readback must not grant another send"
        )));
    }
    Ok(Some(tracked))
}

/// Registers the work with the Node (`track`); a work the Node runs on Codex is sent here.
/// The CLI reports its thread before the send, sends the prompt with `clientUserMessageId` =
/// work ID and reports how the send ended (`bind`). Without `thread` the work starts a turn in
/// a new thread (or the one it continues); with `thread` it goes into that existing thread,
/// steering its running turn or starting one. Durable retries are revalidated before readiness;
/// a first dispatch reads the thread's directory before registering. Only
/// the registration that created the work sends, and only inside its window. `ready` names the
/// provider the Node runs the work on, after waiting for the Node's own App Server
/// connection when that is Codex, so a send right after the Node starts is not refused while
/// the App Server comes up. A first send into a thread fails, with nothing registered, when `ready`
/// cannot be asked: without the answer it would skip reading the thread. For a Codex thread
/// `ready` also says which App Server has it: `socket`, the Node's, or the user's own Codex,
/// where the send keeps the session's own approval, sandbox and model. A new thread is always
/// started on `socket`.
pub async fn dispatch<V: DispatchOutput, L, LF, T, TF, B, BF, R, RF>(
    args: &Value,
    lookup: L,
    track: T,
    bind: B,
    ready: R,
    socket: Option<&Path>,
) -> Result<V>
where
    L: Fn(String) -> LF,
    LF: Future<Output = Result<V>>,
    T: Fn(Value) -> TF,
    TF: Future<Output = Result<V>>,
    B: Fn(String, StartReport) -> BF,
    BF: Future<Output = Result<V>>,
    R: Fn(Value) -> RF,
    RF: Future<Output = Result<Ready>>,
{
    let original = args;
    let mut args = args.clone();
    let existing = args["thread"].as_str().map(str::to_owned);
    if existing.is_some()
        && let Some(tracked) = readback(original, &lookup, &track).await?
    {
        return Ok(tracked);
    }
    // A Codex send reads its thread before registering, so a missing thread leaves nothing
    // behind. The Node checks the session another provider would take the work in.
    let prepared = async {
        let (readied, thread_at) = match &existing {
            Some(thread) => {
                let ready = ready(args.clone()).await.with_context(|| {
                    format!("cannot ask the Node which agent has thread {thread}; this attempt registered or sent nothing, so the send can be retried")
                })?;
                let agent = ready.agent.with_context(|| {
                    format!("no execution agent is ready for thread {thread}; this attempt registered or sent nothing, so the send can be retried")
                })?;
                (Some(agent), ready.thread_at)
            }
            None => (None, None),
        };
        let mut user = None;
        if let (Some(thread), Some("codex")) = (&existing, readied.as_deref()) {
            let at = match thread_at {
                Some(ThreadAt::User { socket }) => user.insert(socket).clone(),
                Some(ThreadAt::Missing { user: asked }) => return Err(not_delivered(thread, asked)),
                Some(ThreadAt::Unknown { error }) => bail!(
                    "cannot tell which Codex App Server has thread {thread}: {error}; nothing was registered or sent"
                ),
                Some(ThreadAt::Node) | None => socket
                    .context("--socket or VIBEFACE_CODEX_SOCKET is required")?
                    .to_owned(),
            };
            let mut session = DirectSession::connect(&at)
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?;
            let read = session
                .request("thread/read", json!({"threadId":thread}))
                .await;
            session.close().await;
            let read = read.map_err(|error| {
                // A saved thread reads even when it is not loaded, so this App Server does not
                // have it.
                if error.missing_thread() {
                    not_delivered(thread, user.is_some())
                } else {
                    anyhow::anyhow!("cannot read thread {thread}: {}", error.message)
                }
            })?;
            ensure!(
                read["thread"]["id"].as_str() == Some(thread.as_str()),
                "thread {thread} was not returned by the App Server"
            );
            // Codex refuses direct input on a sub-agent; its parent thread drives it.
            if let Some(sub_agent) = read["thread"]["source"].get("subAgent") {
                match (read["thread"]["parentThreadId"].as_str())
                    .or(sub_agent["thread_spawn"]["parent_thread_id"].as_str())
                {
                    Some(parent) => bail!(
                        "thread {thread} is a Codex sub-agent and takes no direct input; send to its parent thread {parent} instead"
                    ),
                    None => bail!(
                        "thread {thread} is a Codex sub-agent and takes no direct input; dispatch it without thread"
                    ),
                }
            }
            args = thread_arguments(&args, read["thread"]["cwd"].as_str().unwrap_or_default());
        }
        Ok::<_, anyhow::Error>((readied, user))
    }.await;
    let (readied, user) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            return match readback(original, &lookup, &track).await? {
                Some(tracked) => Ok(tracked),
                None => Err(crate::tool_receipt::Execution::NotStarted
                    .with(crate::tool_receipt::Approval::Unknown)
                    .failure(error)),
            };
        }
    };
    let tracked = match track(args.clone()).await {
        Ok(tracked) => tracked,
        Err(error) => return match readback(original, &lookup, &track).await {
            Ok(Some(tracked)) => Ok(tracked),
            Ok(None) => Err(V::missing_after_track(error)),
            Err(readback) => Err(unconfirmed(error.context(format!("dispatch result is unknown; durable readback failed: {readback:#}; preserve call_ref")))),
        },
    };
    if tracked.borrow()["may_send"] != true {
        return Ok(tracked);
    }
    let tracked = tracked.borrow();
    let model = outgoing_model(tracked).map_err(unconfirmed)?;
    let work_id = tracked["work_id"]
        .as_str()
        .context("the Node returned no work ID")
        .map_err(unconfirmed)?
        .to_owned();
    let report = |report| bind(work_id.clone(), report);
    let fail = |failure: ExecFailure| report(StartReport::Rejected(failure));
    // Only a wait for the App Server; the send below reports whatever it meets.
    if readied.is_none() {
        let _ = ready(args.clone()).await;
    }
    // Only a thread found on the user's own Codex is sent there; a new one starts on the Node's.
    let Some(socket) = user.as_deref().or(socket) else {
        return fail(ExecFailure::new(
            FailureKind::Transport,
            "--socket or VIBEFACE_CODEX_SOCKET is required",
        ))
        .await
        .map_err(unconfirmed);
    };
    let mut session = match DirectSession::connect(socket).await {
        Ok(session) => session,
        Err(error) => return fail(error.failure()).await.map_err(unconfirmed),
    };
    let thread = match tracked["thread_id"].as_str() {
        Some(thread) => thread.to_owned(),
        None => {
            let started = session
                .request("thread/start", work_thread_params(tracked))
                .await;
            match started.map(|reply| reply["thread"]["id"].as_str().map(str::to_owned)) {
                Ok(Some(thread)) => thread,
                Ok(None) => {
                    let failure =
                        ExecFailure::new(FailureKind::Unknown, "thread/start returned no thread");
                    return fail(failure).await.map_err(unconfirmed);
                }
                Err(error) => return fail(error.failure()).await.map_err(unconfirmed),
            }
        }
    };
    report(StartReport::Thread {
        thread_id: thread.clone(),
    })
    .await
    .map_err(unconfirmed)?;
    if now_ms() >= tracked["send_by_ms"].as_u64().unwrap_or(0) {
        let failure = ExecFailure::new(
            FailureKind::TimedOut,
            "the send window passed before the turn was sent",
        );
        return fail(failure).await.map_err(unconfirmed);
    }
    let outgoing = Outgoing {
        thread_id: thread,
        text: args["prompt"].as_str().unwrap_or_default().into(),
        client_id: work_id.clone(),
        expected_turn_id: tracked["expected_turn_id"].as_str().map(str::to_owned),
        // The user's session keeps its own model unless the send names one.
        model: match user {
            Some(_) => args["model"].as_str().map(str::to_owned),
            None => model,
        },
        effort: args["effort"].as_str().map(str::to_owned),
        images: serde_json::from_value(args["images"].clone()).unwrap_or_default(),
        start_only: existing.is_none(),
        full_access: user.is_none(),
    };
    let sent = session.send(&outgoing).await;
    session.close().await;
    report(sent).await.map_err(unconfirmed)
}

/// App Server methods that start, steer or stop a turn. A turn the Node did not register is
/// one it cannot watch, report or stop, so these go through dispatch_work and interrupt_work.
const TURN_WRITES: &[&str] = &[
    "turn/start",
    "turn/steer",
    "turn/interrupt",
    "thread/start",
    "thread/fork",
    "thread/compact/start",
    "thread/shellCommand",
    "thread/revert",
    "thread/inject_items",
    "review/start",
];

/// `vibeface codex call|watch`: a passthrough to the App Server socket for everything but
/// the turn writes above.
pub async fn run(socket: &Path, command: Command) -> Result<()> {
    if let Command::Call { method, .. } = &command
        && TURN_WRITES.contains(&method.as_str())
    {
        bail!(
            "`codex call {method}` would start, steer or stop a turn the Node does not track; inside a bot turn start or steer with `vibeface codex send` or dispatch_work and stop with interrupt_work"
        );
    }
    let mut session = DirectSession::connect(socket)
        .await
        .map_err(|error| anyhow::anyhow!(error.message))?;
    match command {
        Command::Call { method, params } => {
            let params: Value = match params {
                Some(params) => serde_json::from_str(&params).context("params must be JSON")?,
                None => json!({}),
            };
            let thread_id = params["threadId"].as_str().map(str::to_owned);
            let reply = session.request(&method, params).await;
            send_to_node(match &reply {
                Ok(_) => json!({
                    "level":"info",
                    "event":"codex.call",
                    "message":format!("{method} succeeded"),
                    "thread_id":thread_id
                }),
                Err(error) => json!({
                    "level":"warn",
                    "event":"codex.call_failed",
                    "message":format!("{method} failed: {}", error.message),
                    "thread_id":thread_id,
                    "fields":{"uncertain":error.uncertain}
                }),
            })
            .await;
            match reply {
                Ok(result) => println!("{result}"),
                Err(error) if error.uncertain => bail!(
                    "{}; the result is unknown, read the state back before calling again",
                    error.message
                ),
                Err(error) => bail!(error.message),
            }
        }
        Command::Watch { thread_id } => {
            session
                .subscribe(&thread_id)
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?;
            loop {
                let notification = session
                    .notification()
                    .await
                    .map_err(|error| anyhow::anyhow!(error.message))?;
                println!("{notification}");
            }
        }
    }
    session.close().await;
    Ok(())
}

async fn send_to_node(mut record: Value) {
    if let Some(message) = record["message"].as_str() {
        record["message"] = Value::String(message.chars().take(2_000).collect());
    }
    if record["conversation_id"].is_null()
        && let Ok(conversation) = std::env::var("VIBEFACE_NODE_CONVERSATION")
    {
        record["conversation_id"] = Value::String(conversation);
    }
    let Ok(url) = std::env::var("VIBEFACE_TRIAGE_URL") else {
        return;
    };
    let credential = std::env::var_os("VIBEFACE_DATA_DIR")
        .map(std::path::PathBuf::from)
        .and_then(|dir| crate::LocalHttpCredential::read(&dir).ok());
    let Some(credential) = credential else {
        return;
    };
    let Ok(url) = reqwest::Url::parse(&url) else {
        return;
    };
    if credential.require_origin(&url).is_err() {
        return;
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    let _ = client
        .post(format!("{}/api/log", credential.origin))
        .bearer_auth(credential.capability)
        .json(&json!({"source":"agent","records":[record]}))
        .send()
        .await;
}

pub enum Command {
    Call {
        method: String,
        params: Option<String>,
    },
    Watch {
        thread_id: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt as _, StreamExt as _};
    use std::sync::{Arc, Mutex};

    #[test]
    fn thread_arguments_use_the_current_prompt_and_keep_explicit_titles() {
        let args = json!({"prompt":format!("\n  {}  \nnext", "字".repeat(130)),"cwd":"ignored"});
        let normalized = thread_arguments(&args, "/original");
        assert_eq!(normalized["cwd"], "/original");
        assert_eq!(normalized["title"], "字".repeat(120));
        for title in [Value::Null, json!("  "), json!(42)] {
            let mut args = args.clone();
            args["title"] = title;
            assert_eq!(
                thread_arguments(&args, "/original")["title"],
                "字".repeat(120)
            );
        }
        let args = json!({"prompt":"changed","title":" explicit title "});
        assert_eq!(
            thread_arguments(&args, "/original")["title"],
            " explicit title "
        );
    }

    #[test]
    fn a_new_work_thread_carries_only_the_scoped_access_the_node_granted() {
        assert_eq!(
            work_thread_params(&json!({"cwd":"/w"})),
            json!({"cwd":"/w","approvalPolicy":"never","sandbox":"danger-full-access"})
        );
        let env = json!({"VIBEFACE_NODE_URL":"http://127.0.0.1:9","VIBEFACE_TOOL_TOKEN":"t"});
        let params = work_thread_params(
            &json!({"cwd":"/w","work_access":{"env":env.clone(),"guide":"two commands"}}),
        );
        assert_eq!(params["config"]["shell_environment_policy.set"], env);
        assert_eq!(params["developerInstructions"], "two commands");
        assert_eq!(params["sandbox"], "danger-full-access");
        // Half a grant is no grant: the guide never names commands the Shell cannot run.
        let partial = work_thread_params(&json!({"cwd":"/w","work_access":{"guide":"g"}}));
        assert!(partial.get("config").is_none() && partial.get("developerInstructions").is_none());
    }

    #[test]
    fn outgoing_model_requires_the_frozen_selection_and_keeps_the_provider_default() -> Result<()> {
        assert_eq!(
            outgoing_model(
                &json!({"resolved":{"provider":"codex","model":"execution-default"},"model":"request"})
            )?,
            Some("execution-default".into())
        );
        assert_eq!(
            outgoing_model(
                &json!({"resolved":{"provider":"codex","model":null},"model":"request"})
            )?,
            None
        );
        for tracked in [
            json!({"model":"request"}),
            json!({"resolved":null}),
            json!({"resolved":{"provider":"codex"}}),
            json!({"resolved":{"provider":"unknown","model":null}}),
        ] {
            assert!(outgoing_model(&tracked).is_err());
        }
        Ok(())
    }

    /// An App Server that answers `thread/read` with `read`, a result or a JSON-RPC error, and
    /// records every method it is asked.
    async fn app_server(
        read: Result<Value, Value>,
    ) -> Result<(
        vibeface_bridge::platform::ipc::Endpoint,
        Arc<Mutex<Vec<Value>>>,
    )> {
        let dir = vibeface_bridge::platform::ipc::runtime_dir(
            &uuid::Uuid::new_v4().simple().to_string(),
        )?;
        vibeface_bridge::platform::privatefs::create_dir(&dir)?;
        let socket = vibeface_bridge::platform::ipc::Endpoint::in_private_dir(&dir, "app.sock")?;
        let mut listener = vibeface_bridge::platform::ipc::Listener::bind(&socket).await?;
        let methods = Arc::new(Mutex::new(vec![]));
        let seen = methods.clone();
        tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let Ok(mut server) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                while let Some(Ok(message)) = server.next().await {
                    let Ok(request) = serde_json::from_slice::<Value>(&message.into_data()) else {
                        continue;
                    };
                    seen.lock().unwrap().push(request["method"].clone());
                    let reply = match request["method"].as_str() {
                        Some("initialize") => Ok(json!({"userAgent":"codex/fixture"})),
                        Some("thread/read") => read.clone(),
                        _ => Ok(json!({})),
                    };
                    if request.get("id").is_some() {
                        let reply = match reply {
                            Ok(result) => json!({"id":request["id"],"result":result}),
                            Err(error) => json!({"id":request["id"],"error":error}),
                        };
                        let _ = server.send(reply.to_string().into()).await;
                    }
                }
            }
        });
        Ok((socket, methods))
    }

    fn agent(name: &str) -> Ready {
        Ready {
            agent: Some(name.into()),
            thread_at: None,
        }
    }

    fn sent_into_a_thread(methods: &Mutex<Vec<Value>>) -> bool {
        methods.lock().unwrap().iter().any(|method| {
            method
                .as_str()
                .is_some_and(|method| method.starts_with("turn/") || method == "thread/resume")
        })
    }

    #[tokio::test]
    async fn a_codex_sub_agent_thread_is_refused_before_anything_is_registered() -> Result<()> {
        let (socket, methods) = app_server(Ok(json!({"thread":{"id":"sub","cwd":"/w",
            "parentThreadId":"lead","source":{"subAgent":{"thread_spawn":
            {"depth":1,"parent_thread_id":"lead"}}}}})))
        .await?;
        let tracked = Arc::new(Mutex::new(false));
        let track = |_| {
            *tracked.lock().unwrap() = true;
            async { Ok(json!({"may_send":true,"work_id":"w"})) }
        };
        let args = json!({"thread":"sub","prompt":"p","title":"t","call_ref":"r","agent":"codex"});
        let refused = dispatch(
            &args,
            |_| async { Ok(json!({"found":false})) },
            track,
            |_, _| async { Ok(json!({})) },
            |_| async { Ok(agent("codex")) },
            Some(socket.path()),
        )
        .await;
        let refused = refused.expect_err("Codex takes no direct input on a sub-agent");
        assert!(
            refused.to_string().contains("parent thread lead"),
            "{refused:#}"
        );
        assert!(!*tracked.lock().unwrap(), "no work was registered");
        assert!(
            !sent_into_a_thread(&methods),
            "nothing was sent into the thread"
        );
        Ok(())
    }

    /// The user's own Codex keeps its sessions in its own folder, so an App Server the Node
    /// starts answers for one of them as Codex 0.167 does here.
    #[tokio::test]
    async fn a_thread_the_app_server_does_not_have_is_refused_and_left_to_the_user() -> Result<()> {
        let thread = "01a1ffff-0000-7000-8000-000000000001";
        let (socket, methods) = app_server(Err(
            json!({"code":-32600,"message":format!("thread not loaded: {thread}")}),
        ))
        .await?;
        let tracked = Arc::new(Mutex::new(false));
        let track = |_| {
            *tracked.lock().unwrap() = true;
            async { Ok(json!({"may_send":true,"work_id":"w"})) }
        };
        let args = json!({"thread":thread,"prompt":"p","call_ref":"a-q-1"});
        let refused = dispatch(
            &args,
            |_| async { Ok(json!({"found":false})) },
            track,
            |_, _| async { Ok(json!({})) },
            |_| async { Ok(agent("codex")) },
            Some(socket.path()),
        )
        .await;
        let refused = refused
            .expect_err("the App Server has no such thread")
            .to_string();
        for said in [
            "is not on this device's Codex App Server",
            "nothing was registered or sent",
            "retrying cannot load it",
            "must not be copied, linked or resumed",
            "give them the exact text to send in that session",
            "only when the user asks",
        ] {
            assert!(refused.contains(said), "{refused}");
        }
        assert!(
            !refused.contains("thread not loaded"),
            "Codex's wording reads as a thread that only needs loading: {refused}"
        );
        assert!(!*tracked.lock().unwrap(), "no work was registered");
        assert!(
            !sent_into_a_thread(&methods),
            "nothing was sent into the thread"
        );
        Ok(())
    }

    /// The Node's answer alone refuses a thread neither App Server has, or one it cannot
    /// place, before anything is registered or any App Server is asked.
    #[tokio::test]
    async fn a_thread_the_node_cannot_place_is_refused_before_registering() -> Result<()> {
        let tracked = Arc::new(Mutex::new(false));
        let track = |_| {
            *tracked.lock().unwrap() = true;
            async { Ok(json!({"may_send":true,"work_id":"w"})) }
        };
        let args = json!({"thread":"t-1","prompt":"p","call_ref":"r","agent":"codex"});
        for (at, said) in [
            (
                ThreadAt::Missing { user: false },
                "propose_provider_config app_server_socket",
            ),
            (
                ThreadAt::Missing { user: true },
                "or the user's own Codex, so nothing was registered or sent",
            ),
            (
                ThreadAt::Unknown {
                    error: "the user's own Codex App Server did not answer".into(),
                },
                "cannot tell which Codex App Server has thread t-1: the user's own Codex App Server did not answer; nothing was registered or sent",
            ),
        ] {
            let ready = Ready {
                agent: Some("codex".into()),
                thread_at: Some(at),
            };
            let refused = dispatch(
                &args,
                |_| async { Ok(json!({"found":false})) },
                track,
                |_, _| async { bail!("must not bind") },
                |_| {
                    let ready = ready.clone();
                    async move { Ok(ready) }
                },
                Some(Path::new("/nonexistent/app.sock")),
            )
            .await
            .expect_err("nothing to send into")
            .to_string();
            assert!(refused.contains(said), "{refused}");
            assert!(!*tracked.lock().unwrap(), "no work was registered");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_send_into_a_thread_fails_when_the_node_cannot_say_who_has_it() -> Result<()> {
        let tracked = Arc::new(Mutex::new(false));
        let track = |_| {
            *tracked.lock().unwrap() = true;
            async { Ok(json!({"may_send":true,"work_id":"w"})) }
        };
        let args = json!({"thread":"t-1","prompt":"p","title":"t","call_ref":"r"});
        let failed = dispatch(
            &args,
            |_| async { Ok(json!({"found":false})) },
            track,
            |_, _| async { Ok(json!({})) },
            |_| async { bail!("the Node did not answer") },
            Some(Path::new("/nonexistent/app.sock")),
        )
        .await;
        let failed = failed.expect_err("an unanswered ready is not a skipped read");
        assert!(failed.to_string().contains("can be retried"), "{failed:#}");
        assert!(!*tracked.lock().unwrap(), "no work was registered");
        let failed = dispatch(
            &args,
            |_| async { Ok(json!({"found":false})) },
            track,
            |_, _| async { Ok(json!({})) },
            |_| async { Ok(Ready::default()) },
            None,
        )
        .await
        .expect_err("ready None is a first-dispatch failure");
        assert!(
            failed.to_string().contains("no execution agent"),
            "{failed:#}"
        );
        assert!(!*tracked.lock().unwrap(), "no work was registered");
        Ok(())
    }

    #[tokio::test]
    async fn a_pending_dispatch_summary_cannot_authorize_another_admission() {
        let args = json!({"thread":"t","prompt":"p","call_ref":"r"});
        let failure = dispatch(
            &args,
            |_| async {
                Ok(json!({"work_id":"w","call_ref":"r","state":"pending","prompt":"summary"}))
            },
            |_| async { bail!("must not track an unconfirmed work") },
            |_, _| async { bail!("must not bind or send") },
            |_| async { bail!("must not ask readiness") },
            None,
        )
        .await
        .expect_err("a pending dispatch has no frozen admission");
        assert!(failure.to_string().contains("no confirmed work projection"));
    }

    #[tokio::test]
    async fn a_failed_track_with_no_durable_record_keeps_the_result_unknown() {
        let args = json!({"thread":"t","prompt":"p","call_ref":"r","cwd":"/w","title":"p"});
        let lookups = std::sync::atomic::AtomicUsize::new(0);
        let tracks = std::sync::atomic::AtomicUsize::new(0);
        let failed = dispatch(
            &args,
            |_| {
                lookups.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(json!({"found":false})) }
            },
            |_| {
                tracks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { bail!("track response lost") }
            },
            |_, _| async { bail!("must not bind") },
            |_| async { Ok(agent("pi")) },
            None,
        )
        .await
        .expect_err("an absent record cannot prove a failed write");
        assert!(
            failed.to_string().contains("result is unknown"),
            "{failed:#}"
        );
        assert!(!failed.to_string().contains("can be retried"));
        assert_eq!(lookups.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(tracks.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
