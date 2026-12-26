//! One-shot Codex CLI executor (`codex exec --json` / `codex exec resume <session_id> --json`).
//! Each bot turn or dispatched work spawns a single managed subprocess in its own process tree,
//! writes the prompt to stdin and closes stdin immediately, parses JSONL events for `thread_id`,
//! final assistant message and errors, and exits cleanly without spawning `codex app-server`.
use super::executor::{Executor, SteerAck, SteerInput, SteerTrace};
use super::*;
use crate::manager::{ManagerFailure, TurnExecutionContext};
use crate::scheduling::SteerTarget;
use crate::work::{Probe, Signal, WorkRecord, WorkSpec, WorkState};
use futures_util::future::BoxFuture;
use std::collections::BTreeSet;
use std::sync::Weak;
use tokio::io::AsyncWriteExt as _;
use vibeface_bridge::{
    agent::{self, AgentResult},
    failure::{ExecFailure, FailureKind, ProviderStage},
    platform::tree,
    transport,
    turn::TurnStatus,
};

pub(super) const PIDFILE: &str = "codex-exec.pid";
const TREE_KEY: &str = "codex-exec";
const STOP_WAIT: Duration = Duration::from_secs(6);

struct LiveExec {
    turn_id: String,
    cancel: tokio::sync::watch::Sender<bool>,
}

/// Manages one-shot `codex exec` subprocess trees and active cancellations.
pub struct CodexExec {
    dir: PathBuf,
    roots: ProviderRoots,
    pidfile: PathBuf,
    tracked_tokens: std::sync::Mutex<BTreeSet<String>>,
    live: std::sync::Mutex<HashMap<String, LiveExec>>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedOutput {
    pub thread_id: Option<String>,
    pub text: String,
    pub error: Option<String>,
    pub failed: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ExecCommandArgs {
    pub cwd: PathBuf,
    pub resume: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub images: Vec<PathBuf>,
    pub restricted: bool,
}

pub(crate) fn build_args(spec: &ExecCommandArgs) -> Vec<String> {
    let mut args = Vec::new();
    args.push("exec".into());
    if let Some(session_id) = &spec.resume {
        args.push("resume".into());
        args.push(session_id.clone());
    }
    args.push("--json".into());
    args.push("--skip-git-repo-check".into());
    if spec.resume.is_none() {
        args.push("-C".into());
        args.push(spec.cwd.display().to_string());
    }
    if let Some(model) = spec
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        args.push("-m".into());
        args.push(model.into());
    }
    for image in &spec.images {
        args.push("-i".into());
        args.push(image.display().to_string());
    }
    if let Some(effort) = spec
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort={effort}"));
    }
    if spec.restricted {
        // `codex exec resume` does not accept `-s`; restricted health turns run fresh.
        if spec.resume.is_none() {
            args.push("-s".into());
            args.push("read-only".into());
        }
    } else {
        args.push("--dangerously-bypass-approvals-and-sandbox".into());
    }
    args.push("-".into());
    args
}

pub(crate) fn parse_jsonl_line(line: &str, out: &mut ParsedOutput) {
    let Ok(event) = serde_json::from_str::<Value>(line.trim()) else {
        return;
    };
    if out.thread_id.is_none()
        && let Some(id) = event["thread_id"]
            .as_str()
            .or_else(|| event["session_id"].as_str())
            .filter(|id| !id.is_empty())
    {
        out.thread_id = Some(id.to_owned());
    }
    let kind = event["type"].as_str().unwrap_or_default();
    match kind {
        "item.completed" => {
            let item = &event["item"];
            let item_type = item["type"].as_str().unwrap_or_default();
            if matches!(item_type, "agent_message" | "agentMessage")
                && let Some(text) = item["text"].as_str()
                && !text.is_empty()
            {
                out.text = text.to_owned();
            }
        }
        "result" => {
            if let Some(text) = event["result"]
                .as_str()
                .or_else(|| event["text"].as_str())
                .filter(|t| !t.is_empty())
            {
                out.text = text.to_owned();
            }
        }
        "turn.failed" => {
            out.failed = true;
            if let Some(msg) = event["error"]["message"]
                .as_str()
                .or_else(|| event["message"].as_str())
                .filter(|m| !m.is_empty())
            {
                out.error = Some(msg.to_owned());
            }
        }
        "error" => {
            out.failed = true;
            if let Some(msg) = event["message"]
                .as_str()
                .or_else(|| event["error"]["message"].as_str())
                .filter(|m| !m.is_empty())
            {
                out.error = Some(msg.to_owned());
            }
        }
        _ => {}
    }
}

fn kill_orphans(pidfile: &Path) {
    let Ok(contents) = std::fs::read_to_string(pidfile) else {
        return;
    };
    let mut remaining = Vec::new();
    for line in contents.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match tree::stop_recorded(line, |member| member.contains(" exec")) {
            Ok(Some(_)) => {
                tracing::info!(
                    event = "codex.exec.leftover_stopped",
                    "stopped leftover codex exec process tree"
                );
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    event = "codex.exec.leftover_left_alone",
                    %error,
                    "could not stop leftover codex exec process tree"
                );
            }
        }
        if matches!(tree::Leftover::find(line), Ok(Some(_))) {
            remaining.push(line.to_owned());
        }
    }
    if remaining.is_empty() {
        let _ = std::fs::remove_file(pidfile);
    } else {
        let _ = config::private_write(pidfile, format!("{}\n", remaining.join("\n")).as_bytes());
    }
}

fn parse_images(args: &Value) -> Result<Vec<PathBuf>, ExecFailure> {
    let mut images = Vec::new();
    for value in args["images"].as_array().into_iter().flatten() {
        let raw = value.as_str().ok_or_else(|| {
            ExecFailure::new(FailureKind::Rejected, "codex image must be a file path")
        })?;
        let path = PathBuf::from(raw);
        if !(path.is_absolute() && path.is_file()) {
            return Err(ExecFailure::new(
                FailureKind::Rejected,
                format!("codex image path must be an existing absolute file: {raw}"),
            ));
        }
        images.push(path);
    }
    Ok(images)
}

fn codex_env(roots: &ProviderRoots, base: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = base.clone();
    for (k, v) in roots.env(Provider::Codex) {
        env.entry(k).or_insert(v);
    }
    env
}

impl CodexExec {
    pub(super) fn open(data_dir: &Path) -> Result<Self> {
        let roots = ProviderRoots::new(data_dir);
        let dir = roots.codex_home.clone();
        config::private_dir(&dir)?;
        let pidfile = dir.join(PIDFILE);
        kill_orphans(&pidfile);
        Ok(Self {
            dir,
            roots,
            pidfile,
            tracked_tokens: std::sync::Mutex::new(BTreeSet::new()),
            live: std::sync::Mutex::new(HashMap::new()),
        })
    }

    fn record_token(&self, token: &str) {
        let mut tokens = self
            .tracked_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tokens.insert(token.to_owned());
        self.flush_pidfile(&tokens);
    }

    fn release_token(&self, token: &str) {
        let mut tokens = self
            .tracked_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tokens.remove(token);
        self.flush_pidfile(&tokens);
    }

    fn flush_pidfile(&self, tokens: &BTreeSet<String>) {
        if tokens.is_empty() {
            let _ = std::fs::remove_file(&self.pidfile);
            return;
        }
        let mut buf = String::new();
        for token in tokens {
            buf.push_str(token);
            buf.push('\n');
        }
        let _ = config::private_write(&self.pidfile, buf.as_bytes());
    }

    fn spawn_command(
        &self,
        bin: &Path,
        spec: &ExecCommandArgs,
        env: &BTreeMap<String, String>,
    ) -> Result<(tree::Tree, tokio::process::Child)> {
        config::private_dir(&self.dir)?;
        let args = build_args(spec);
        let mut command = std::process::Command::new(bin);
        command
            .args(&args)
            .current_dir(&spec.cwd)
            .envs(codex_env(&self.roots, env))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let (tree, child) = tree::Tree::spawn(command, TREE_KEY, true)?;
        self.record_token(tree.token());
        Ok((tree, child))
    }

    async fn write_prompt_and_close(
        stdin: Option<tokio::process::ChildStdin>,
        prompt: &str,
    ) -> Result<()> {
        let Some(mut pipe) = stdin else {
            bail!("codex exec stdin unavailable");
        };
        pipe.write_all(prompt.as_bytes()).await?;
        pipe.flush().await?;
        drop(pipe);
        Ok(())
    }

    /// Executes a one-shot bot turn via `codex exec --json` / `codex exec resume`.
    pub(crate) async fn run_bot<F, P, PF>(
        &self,
        context: &TurnExecutionContext<'_>,
        bin: &Path,
        persist_session: impl FnOnce(String) -> F,
        mut cancel: tokio::sync::watch::Receiver<bool>,
        mut progress: P,
    ) -> Result<AgentResult>
    where
        F: Future<Output = Result<()>>,
        P: FnMut(Value) -> PF,
        PF: Future<Output = Result<()>>,
    {
        let config = context.config;
        let report = context.trace(ProviderStage::Launch);
        let error =
            |outcome, session: Option<&str>, failure| report.error(outcome, session, failure);
        let own = |detail: String| ExecFailure::new(FailureKind::Unknown, detail);
        if *cancel.borrow() {
            return Err(report.stopped(context.previous, "stopped before codex exec started"));
        }
        let spec = ExecCommandArgs {
            cwd: config.workspace.clone(),
            resume: context.previous.map(str::to_owned),
            model: (!config.model.is_empty()).then(|| config.model.clone()),
            effort: config.reasoning_effort.clone(),
            images: vec![],
            restricted: config.restricted,
        };
        let env = context.child_env();
        let (mut tree, mut child) = self.spawn_command(bin, &spec, &env).map_err(|err| {
            error(
                ManagerFailure::Failed,
                context.previous,
                ExecFailure::new(
                    FailureKind::Rejected,
                    format!("codex exec spawn failed: {err:#}"),
                ),
            )
        })?;
        let token = tree.token().to_owned();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(stderr) = stderr {
            let captured = stderr_buf.clone();
            tokio::spawn(crate::logging::forward_lines(stderr, 16_384, move |line| {
                if let Ok(mut buf) = captured.lock()
                    && buf.len() < 4_096
                {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(line);
                }
                crate::logging::child_line(
                    crate::logging::Source::Agent,
                    "codex.exec.stderr",
                    line,
                    None,
                )
            }));
        }
        let prompt = if context.previous.is_none() {
            let instructions = context.instructions();
            if instructions.trim().is_empty() {
                context.prompt.to_owned()
            } else {
                format!("{instructions}\n\n{}", context.prompt)
            }
        } else {
            context.prompt.to_owned()
        };
        if let Err(err) = Self::write_prompt_and_close(stdin, &prompt).await {
            let _ = agent::terminate_process_tree(&mut child, &mut tree).await;
            self.release_token(&token);
            return Err(error(
                ManagerFailure::Failed,
                context.previous,
                own(format!("codex exec stdin failed: {err:#}")),
            ));
        }

        let turn_id = context
            .config
            .turn_binding
            .as_ref()
            .map(|b| b.client_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut parsed = ParsedOutput {
            thread_id: context.previous.map(str::to_owned),
            ..Default::default()
        };
        let mut persist_opt = Some(persist_session);
        if let Some(id) = parsed.thread_id.clone()
            && let Some(persist) = persist_opt.take()
        {
            let _ = persist(id.clone()).await;
            let _ = context.record_native_session(&id, None).await;
            let _ = context.record_started(&id, &turn_id).await;
        }
        let mut lines = stdout
            .map(|s| transport::Lines::new(tokio::io::BufReader::new(s), transport::FRAME_BYTES));
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(config.timeout_secs.max(1));
        let mut cancelled = false;
        let mut timed_out = false;
        let exit_status = loop {
            tokio::select! {
                biased;
                _ = agent::wait_for_cancel(&mut cancel) => {
                    cancelled = true;
                    break None;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    timed_out = true;
                    break None;
                }
                next = async {
                    match lines.as_mut() {
                        Some(lines) => lines.next_line().await,
                        None => Ok(None),
                    }
                } => {
                    match next {
                        Ok(Some(line)) => {
                            parse_jsonl_line(&line, &mut parsed);
                            if let Some(id) = parsed.thread_id.clone()
                                && let Some(persist) = persist_opt.take()
                            {
                                let _ = persist(id.clone()).await;
                                let _ = context.record_native_session(&id, None).await;
                                let _ = context.record_started(&id, &turn_id).await;
                            }
                        }
                        Ok(None) => {
                            break child.wait().await.ok();
                        }
                        Err(err) => {
                            tracing::warn!(%err, "codex exec stdout stream ended with error");
                            break child.wait().await.ok();
                        }
                    }
                }
            }
        };
        if cancelled || timed_out {
            let _ = tokio::time::timeout(
                STOP_WAIT,
                agent::terminate_process_tree(&mut child, &mut tree),
            )
            .await;
            self.release_token(&token);
            if cancelled {
                return Err(report.stopped(parsed.thread_id.as_deref(), "codex exec stopped"));
            }
            return Err(error(
                ManagerFailure::Failed,
                parsed.thread_id.as_deref(),
                ExecFailure::new(FailureKind::TimedOut, "codex exec timed out"),
            ));
        }
        let _ = agent::terminate_process_tree(&mut child, &mut tree).await;
        self.release_token(&token);
        let session = parsed
            .thread_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        if let Some(persist) = persist_opt.take() {
            let _ = persist(session.clone()).await;
            let _ = context.record_native_session(&session, None).await;
            let _ = context.record_started(&session, &turn_id).await;
        }
        let ok = exit_status.is_some_and(|s| s.success()) && !parsed.failed;
        if !ok {
            let stderr_tail = stderr_buf.lock().map(|b| b.clone()).unwrap_or_default();
            let detail = parsed
                .error
                .filter(|m| !m.is_empty())
                .or_else(|| (!stderr_tail.is_empty()).then_some(stderr_tail))
                .unwrap_or_else(|| "codex exec exited unsuccessfully".into());
            return Err(error(
                ManagerFailure::Failed,
                Some(&session),
                ExecFailure::new(FailureKind::Unknown, detail),
            ));
        }
        if !parsed.text.is_empty() {
            let _ = progress(json!({"type":"text_snapshot","text":parsed.text})).await;
        }
        Ok(AgentResult {
            session_id: Some(session),
            output: parsed.text,
            usage: None,
        })
    }
}

struct WorkTask {
    node: Weak<Runtime>,
    network: String,
    work_id: String,
    turn_id: String,
    initial_thread: Option<String>,
    prompt: String,
    tree: tree::Tree,
    child: tokio::process::Child,
    token: String,
    cancel: tokio::sync::watch::Receiver<bool>,
}

async fn run_work_task(task: WorkTask) {
    let WorkTask {
        node,
        network,
        work_id,
        turn_id,
        initial_thread,
        prompt,
        mut tree,
        mut child,
        token,
        mut cancel,
    } = task;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(stderr) = stderr {
        let captured = stderr_buf.clone();
        tokio::spawn(crate::logging::forward_lines(stderr, 16_384, move |line| {
            if let Ok(mut buf) = captured.lock()
                && buf.len() < 4_096
            {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(line);
            }
            crate::logging::child_line(
                crate::logging::Source::Agent,
                "codex.exec.work.stderr",
                line,
                None,
            )
        }));
    }
    if let Err(err) = CodexExec::write_prompt_and_close(stdin, &prompt).await {
        let _ = agent::terminate_process_tree(&mut child, &mut tree).await;
        if let Some(node) = node.upgrade() {
            node.codex_exec
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&work_id);
            node.codex_exec.release_token(&token);
            let _ = node
                .signal_work(
                    &network,
                    &work_id,
                    Signal::StartRejected(ExecFailure::new(
                        FailureKind::Rejected,
                        format!("codex exec stdin failed: {err:#}"),
                    )),
                )
                .await;
        }
        return;
    }

    let mut parsed = ParsedOutput {
        thread_id: initial_thread.clone(),
        ..Default::default()
    };
    let mut started = false;
    if let (Some(id), Some(node_arc)) = (parsed.thread_id.clone(), node.upgrade()) {
        let _ = node_arc
            .signal_work(&network, &work_id, Signal::ThreadCreated(id))
            .await;
        let _ = node_arc
            .signal_work(
                &network,
                &work_id,
                Signal::TurnStarted {
                    turn_id: turn_id.clone(),
                    epoch: 0,
                },
            )
            .await;
        started = true;
    }
    let mut lines =
        stdout.map(|s| transport::Lines::new(tokio::io::BufReader::new(s), transport::FRAME_BYTES));
    let mut cancelled = false;
    let exit_status = loop {
        tokio::select! {
            biased;
            _ = agent::wait_for_cancel(&mut cancel) => {
                cancelled = true;
                break None;
            }
            next = async {
                match lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => Ok(None),
                }
            } => match next {
                Ok(Some(line)) => {
                    parse_jsonl_line(&line, &mut parsed);
                    if !started
                        && let (Some(id), Some(node_arc)) = (parsed.thread_id.clone(), node.upgrade())
                    {
                        let _ = node_arc
                            .signal_work(&network, &work_id, Signal::ThreadCreated(id))
                            .await;
                        let _ = node_arc
                            .signal_work(
                                &network,
                                &work_id,
                                Signal::TurnStarted {
                                    turn_id: turn_id.clone(),
                                    epoch: 0,
                                },
                            )
                            .await;
                        started = true;
                    }
                }
                Ok(None) => {
                    break child.wait().await.ok();
                }
                Err(err) => {
                    tracing::warn!(%err, work_id, "codex exec work stdout ended with error");
                    break child.wait().await.ok();
                }
            }
        }
    };
    let _ = agent::terminate_process_tree(&mut child, &mut tree).await;
    let Some(node) = node.upgrade() else {
        return;
    };
    node.codex_exec
        .live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&work_id);
    node.codex_exec.release_token(&token);
    if !started {
        let fallback_thread = parsed
            .thread_id
            .unwrap_or_else(|| format!("codex-{work_id}"));
        let _ = node
            .signal_work(&network, &work_id, Signal::ThreadCreated(fallback_thread))
            .await;
        let _ = node
            .signal_work(
                &network,
                &work_id,
                Signal::TurnStarted {
                    turn_id: turn_id.clone(),
                    epoch: 0,
                },
            )
            .await;
    }
    let (status, error) = if cancelled {
        (TurnStatus::Interrupted, None)
    } else if exit_status.is_some_and(|s| s.success()) && !parsed.failed {
        (TurnStatus::Completed, None)
    } else {
        let stderr_tail = stderr_buf.lock().map(|b| b.clone()).unwrap_or_default();
        let detail = parsed
            .error
            .filter(|m| !m.is_empty())
            .or_else(|| (!stderr_tail.is_empty()).then_some(stderr_tail))
            .unwrap_or_else(|| "codex exec exited unsuccessfully".into());
        (
            TurnStatus::Failed,
            Some(ExecFailure::new(FailureKind::Unknown, detail)),
        )
    };
    if !parsed.text.is_empty() {
        let _ = node
            .signal_work(&network, &work_id, Signal::Text(parsed.text.clone()))
            .await;
    }
    let _ = node
        .signal_work(
            &network,
            &work_id,
            Signal::TurnCompleted {
                turn_id,
                status,
                text: parsed.text,
                error,
            },
        )
        .await;
}

impl Executor for CodexExec {
    fn start_or_resume<'a>(
        &'a self,
        node: &'a Arc<Runtime>,
        network: &'a str,
        work: &'a WorkSpec,
        thread: Option<&'a str>,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let images = match parse_images(args) {
                Ok(images) => images,
                Err(failure) => return Err(failure.into()),
            };
            let cwd = PathBuf::from(&work.cwd);
            if !(cwd.is_absolute() && cwd.is_dir()) {
                return Err(ExecFailure::new(
                    FailureKind::Rejected,
                    "the work directory must be an existing absolute path",
                )
                .into());
            }
            let local = node.providers();
            let bin = local.bin(Provider::Codex);
            let mut env = local.launch_env(Provider::Codex);
            let prompt = if let Some(access) = node.work_launch(&work.work_id) {
                env.extend(access.env.clone());
                access.prompt(&work.prompt)
            } else {
                work.prompt.clone()
            };
            let effort = args["effort"].as_str().map(str::to_owned);
            let spec = ExecCommandArgs {
                cwd,
                resume: thread.map(str::to_owned),
                model: work.execution_model().map(str::to_owned),
                effort,
                images,
                restricted: false,
            };
            let (tree, child) = self.spawn_command(&bin, &spec, &env).map_err(|err| {
                ExecFailure::new(
                    FailureKind::Rejected,
                    format!("codex exec spawn failed: {err:#}"),
                )
            })?;
            let token = tree.token().to_owned();
            let turn_id = format!("exec-{}", work.work_id);
            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
            self.live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    work.work_id.clone(),
                    LiveExec {
                        turn_id: turn_id.clone(),
                        cancel: cancel_tx,
                    },
                );
            let weak = Arc::downgrade(node);
            let network = network.to_owned();
            let work_id = work.work_id.clone();
            let initial_thread = thread.map(str::to_owned);
            tokio::spawn(run_work_task(WorkTask {
                node: weak,
                network,
                work_id,
                turn_id,
                initial_thread,
                prompt,
                tree,
                child,
                token,
                cancel: cancel_rx,
            }));
            Ok(false)
        })
    }

    fn probe<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<Probe>> {
        Box::pin(async move {
            let live = self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = live.get(&work.work_id) {
                return Ok(Probe::Running {
                    turn_id: entry.turn_id.clone(),
                    epoch: 0,
                });
            }
            if matches!(work.state, WorkState::Finished { .. }) {
                return Ok(Probe::Missing);
            }
            Ok(Probe::Missing)
        })
    }

    fn interrupt<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let cancel = self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&work.work_id)
                .map(|entry| entry.cancel.clone());
            match cancel {
                Some(cancel) => {
                    let _ = cancel.send(true);
                    Ok(())
                }
                None => bail!("codex exec is not running this work"),
            }
        })
    }

    fn send_turn<'a>(
        &'a self,
        _: &'a SteerTarget,
        _: &'a str,
        _: &'a SteerInput,
    ) -> BoxFuture<'a, SteerAck> {
        Box::pin(async {
            SteerAck::Refused("one-shot codex exec cannot steer a running turn".into())
        })
    }

    fn read_back<'a>(
        &'a self,
        _: &'a SteerTarget,
        _: &'a str,
    ) -> BoxFuture<'a, Option<SteerTrace>> {
        Box::pin(async { None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args_covers_fresh_resume_images_effort_and_readonly() {
        let fresh = build_args(&ExecCommandArgs {
            cwd: PathBuf::from("/tmp/work"),
            resume: None,
            model: Some("gpt-5".into()),
            effort: Some("high".into()),
            images: vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.png")],
            restricted: false,
        });
        assert_eq!(
            fresh,
            vec![
                "exec",
                "--json",
                "--skip-git-repo-check",
                "-C",
                "/tmp/work",
                "-m",
                "gpt-5",
                "-i",
                "/tmp/a.png",
                "-i",
                "/tmp/b.png",
                "-c",
                "model_reasoning_effort=high",
                "--dangerously-bypass-approvals-and-sandbox",
                "-",
            ]
        );

        let readonly = build_args(&ExecCommandArgs {
            cwd: PathBuf::from("/tmp/work"),
            resume: None,
            model: None,
            effort: None,
            images: vec![],
            restricted: true,
        });
        assert!(readonly.contains(&"-s".to_owned()));
        assert!(readonly.contains(&"read-only".to_owned()));
        assert!(!readonly.contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned()));

        let resume = build_args(&ExecCommandArgs {
            cwd: PathBuf::from("/tmp/work"),
            resume: Some("sess-123".into()),
            model: Some("gpt-5".into()),
            effort: Some("low".into()),
            images: vec![PathBuf::from("/tmp/c.png")],
            restricted: false,
        });
        assert_eq!(
            resume,
            vec![
                "exec",
                "resume",
                "sess-123",
                "--json",
                "--skip-git-repo-check",
                "-m",
                "gpt-5",
                "-i",
                "/tmp/c.png",
                "-c",
                "model_reasoning_effort=low",
                "--dangerously-bypass-approvals-and-sandbox",
                "-",
            ]
        );
    }

    #[test]
    fn parse_jsonl_extracts_thread_text_and_errors() {
        let mut out = ParsedOutput::default();
        parse_jsonl_line(r#"{"type":"thread.started","thread_id":"th-42"}"#, &mut out);
        parse_jsonl_line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"first"}}"#,
            &mut out,
        );
        parse_jsonl_line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"final answer"}}"#,
            &mut out,
        );
        assert_eq!(out.thread_id.as_deref(), Some("th-42"));
        assert_eq!(out.text, "final answer");
        assert!(!out.failed);

        let mut err = ParsedOutput::default();
        parse_jsonl_line(
            r#"{"type":"turn.failed","error":{"message":"rate limited"}}"#,
            &mut err,
        );
        assert!(err.failed);
        assert_eq!(err.error.as_deref(), Some("rate limited"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_binary_exec_resume_and_cancel_process_tree() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("vibeface-codex-exec-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let bin = dir.join("fake-codex");
        let log_file = dir.join("args.log");
        let image = dir.join("shot.png");
        std::fs::write(&image, b"png")?;
        let script = format!(
            r#"#!/bin/sh
set -eu
PROMPT=$(cat)
printf '%s\n' "$*" >> "{log}"
case "$PROMPT" in
  *SLEEP*)
    printf '{{"type":"thread.started","thread_id":"th-sleep"}}\n'
    sleep 30
    ;;
  *)
    printf '{{"type":"thread.started","thread_id":"th-fake-1"}}\n'
    printf '{{"type":"item.completed","item":{{"type":"agent_message","text":"ok:%s"}}}}\n' "$PROMPT"
    printf '{{"type":"turn.completed"}}\n'
    ;;
esac
"#,
            log = log_file.display()
        );
        std::fs::write(&bin, script)?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;

        let exec = CodexExec::open(&dir)?;
        let (tree, mut child) = exec.spawn_command(
            &bin,
            &ExecCommandArgs {
                cwd: dir.clone(),
                resume: None,
                model: Some("gpt-5".into()),
                effort: Some("medium".into()),
                images: vec![image.clone()],
                restricted: false,
            },
            &BTreeMap::new(),
        )?;
        let token = tree.token().to_owned();
        CodexExec::write_prompt_and_close(child.stdin.take(), "hello").await?;
        let output = child.wait_with_output().await?;
        exec.release_token(&token);
        assert!(output.status.success());
        let mut parsed = ParsedOutput::default();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            parse_jsonl_line(line, &mut parsed);
        }
        assert_eq!(parsed.thread_id.as_deref(), Some("th-fake-1"));
        assert_eq!(parsed.text, "ok:hello");
        assert!(!exec.pidfile.exists(), "pidfile cleaned after exit");

        let (mut tree2, mut child2) = exec.spawn_command(
            &bin,
            &ExecCommandArgs {
                cwd: dir.clone(),
                resume: Some("th-fake-1".into()),
                model: None,
                effort: None,
                images: vec![],
                restricted: true,
            },
            &BTreeMap::new(),
        )?;
        let token2 = tree2.token().to_owned();
        CodexExec::write_prompt_and_close(child2.stdin.take(), "SLEEP").await?;
        let mut lines = transport::Lines::new(
            tokio::io::BufReader::new(child2.stdout.take().unwrap()),
            transport::FRAME_BYTES,
        );
        let first = lines.next_line().await?.unwrap();
        assert!(first.contains("th-sleep"));
        let terminated = tokio::time::timeout(
            STOP_WAIT,
            agent::terminate_process_tree(&mut child2, &mut tree2),
        )
        .await?;
        exec.release_token(&token2);
        assert!(terminated);
        let recorded = std::fs::read_to_string(&log_file)?;
        assert!(recorded.contains("exec --json --skip-git-repo-check -C"));
        assert!(recorded.contains("-i "));
        assert!(recorded.contains("model_reasoning_effort=medium"));
        assert!(recorded.contains("exec resume th-fake-1 --json"));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
