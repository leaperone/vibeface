//! opencode on this device: one `opencode serve` on loopback that the Node starts when a bot turn
//! or a work first needs it, and starts again when it died or its program or variables changed.
//! Sessions live in opencode's own store, so a work is read back from there after a restart and
//! never sent again. v2 keeps a shell environment per session; each turn replaces it before
//! prompting with platform basics, private provider roots and that turn's Node tool credentials.
use super::executor::{Executor, SteerAck, SteerInput, SteerTrace};
use super::provider_adapter::bounded;
use super::*;
use crate::clock::now_ms;
use crate::manager::{self, ManagerFailure, Sdk, TurnExecutionContext};
use crate::scheduling::SteerTarget;
use crate::work::{Probe, Signal, WorkRecord, WorkSpec, WorkState};
use futures_util::future::BoxFuture;
use reqwest::Method;
use vibeface_bridge::failure::ProviderStage;
use vibeface_bridge::transport;
use vibeface_bridge::{
    agent::{self, AgentResult},
    failure::{ExecFailure, FailureKind},
    platform::tree,
    turn::TurnStatus,
};

/// The server reply turns record for opencode: its store keeps the sessions across serves.
pub(crate) const SERVER: &str = "opencode";
pub(crate) fn reply_message(attempt_id: &str) -> String {
    hashed("msg_", &format!("vibeface-turn:{attempt_id}"), 24)
}

const PIDFILE: &str = "serve.pid";
const RUN_PIDFILE: &str = "opencode-run.pid";
/// Names the serve's process tree in this account's job object namespace.
#[allow(dead_code)]
const SERVE_TREE_KEY: &str = "opencode-serve";
const RUN_TREE_KEY: &str = "opencode-run";
const RUN_STOP_WAIT: Duration = Duration::from_secs(6);
#[allow(dead_code)]
const READY_WAIT: Duration = Duration::from_secs(30);
const REQUEST_WAIT: Duration = Duration::from_secs(30);
/// How often a turn reads whether its run ended; the event stream may miss the end.
#[allow(dead_code)]
const TICK: Duration = Duration::from_secs(1);
#[allow(dead_code)]
const WORK_TICK: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 500 });
/// Our message shows, the session is idle and nothing answered it this long after the last send:
/// the run ended without an answer, as with a model opencode does not have.
const QUIET_MS: i64 = 10_000;
/// A message opencode has not shown this long after it was sent never arrived.
#[allow(dead_code)]
const LOST_MS: i64 = 60_000;
const MAX_OUTPUT: usize = 65_536;

/// The Node's opencode serve and the bot turns running on it.
pub struct Opencode {
    dir: PathBuf,
    roots: ProviderRoots,
    launch: Arc<std::sync::Mutex<LaunchState>>,
    serve: Mutex<Option<Serve>>,
    http: reqwest::Client,
    /// Bot turns in progress by session: what a steer joins.
    live: std::sync::Mutex<HashMap<String, Live>>,
    /// Uses of the serve in progress; while any lasts, a changed launch waits.
    users: Arc<std::sync::atomic::AtomicUsize>,
    unresolved_uses: std::sync::Mutex<HashMap<String, Use>>,
    cancelled_inputs: std::sync::Mutex<BTreeSet<String>>,
    /// Active one-shot `opencode run` process trees and cancellation senders.
    run_pidfile: PathBuf,
    run_tokens: std::sync::Mutex<BTreeSet<String>>,
    live_runs: std::sync::Mutex<HashMap<String, LiveRun>>,
    live_bot_sessions: std::sync::Mutex<BTreeSet<String>>,
}

struct LiveRun {
    turn_id: String,
    cancel: tokio::sync::watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

struct LiveBotSession<'a> {
    set: &'a std::sync::Mutex<BTreeSet<String>>,
    session: String,
}

impl LiveBotSession<'_> {
    fn replace(&mut self, next: String) {
        let mut set = self
            .set
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set.remove(&self.session);
        set.insert(next.clone());
        self.session = next;
    }
}

impl Drop for LiveBotSession<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.session);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedRunOutput {
    pub session_id: Option<String>,
    pub text: String,
    pub error: Option<String>,
    pub failed: bool,
}

pub(crate) fn build_run_args(
    session: Option<&str>,
    model: Option<&str>,
    files: &[PathBuf],
    prompt: &str,
) -> Vec<String> {
    let mut args = vec![
        "run".into(),
        "--format".into(),
        "json".into(),
        "--standalone".into(),
        "--auto".into(),
    ];
    if let Some(session) = session.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--session".into());
        args.push(session.to_owned());
    }
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        args.push("--model".into());
        args.push(model.to_owned());
    }
    for file in files {
        args.push("--file".into());
        args.push(file.display().to_string());
    }
    args.push("--".into());
    args.push(prompt.to_owned());
    args
}

pub(crate) fn parse_run_jsonl_line(line: &str, out: &mut ParsedRunOutput) {
    let Ok(event) = serde_json::from_str::<Value>(line.trim()) else {
        return;
    };
    if out.session_id.is_none()
        && let Some(id) = event["sessionID"]
            .as_str()
            .or_else(|| event["session_id"].as_str())
            .or_else(|| event["part"]["sessionID"].as_str())
            .filter(|id| !id.is_empty())
    {
        out.session_id = Some(id.to_owned());
    }
    match event["type"].as_str().unwrap_or_default() {
        "text" => {
            if let Some(text) = event["part"]["text"]
                .as_str()
                .or_else(|| event["text"].as_str())
                .filter(|t| !t.is_empty())
            {
                if out.text.is_empty() {
                    out.text = text.to_owned();
                } else if out.text != text {
                    out.text.push_str("\n\n");
                    out.text.push_str(text);
                }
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
        "error" => {
            out.failed = true;
            if let Some(msg) = event["error"]["data"]["message"]
                .as_str()
                .or_else(|| event["error"]["message"].as_str())
                .or_else(|| event["message"].as_str())
                .filter(|m| !m.is_empty())
            {
                out.error = Some(msg.to_owned());
            }
        }
        _ => {}
    }
}

fn kill_run_orphans(pidfile: &Path) {
    let Ok(contents) = std::fs::read_to_string(pidfile) else {
        return;
    };
    let mut remaining = Vec::new();
    for line in contents.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match tree::stop_recorded(line, |member| member.contains(" run ")) {
            Ok(Some(_)) => {
                tracing::info!(
                    event = "opencode.run.leftover_stopped",
                    "stopped leftover opencode run process tree"
                );
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    event = "opencode.run.leftover_left_alone",
                    %error,
                    "could not stop leftover opencode run process tree"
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

/// One entry of a claim set, released when dropped.
#[allow(dead_code)]
struct Claim<'a>(&'a std::sync::Mutex<BTreeSet<String>>, String);

#[allow(dead_code)]
impl<'a> Claim<'a> {
    fn take(set: &'a std::sync::Mutex<BTreeSet<String>>, key: &str) -> Option<Self> {
        let mut held = set
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.insert(key.to_owned())
            .then(|| Self(set, key.to_owned()))
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        (self.0.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.1);
    }
}

/// One use of the serve, from taking its connection until the turn or call is over.
struct Use(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Use {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Clone, PartialEq)]
struct Launch {
    bin: PathBuf,
    env: BTreeMap<String, String>,
}

struct LaunchState {
    current: Launch,
    pending: Option<Launch>,
    leases: usize,
}

pub struct OpencodeLease(Arc<std::sync::Mutex<LaunchState>>);

impl Drop for OpencodeLease {
    fn drop(&mut self) {
        let mut launch = self.0.lock().expect("launch");
        launch.leases -= 1;
        if launch.leases == 0
            && let Some(pending) = launch.pending.take()
        {
            launch.current = pending;
        }
    }
}

/// How to reach one serve.
#[derive(Clone)]
struct Conn {
    base: String,
    password: String,
    /// A message created before this ran on a serve that is gone.
    started_ms: i64,
    #[allow(dead_code)]
    tool_base_env: BTreeMap<String, String>,
}

struct Serve {
    launch: Launch,
    conn: Conn,
    child: tokio::process::Child,
    tree: tree::Tree,
    reaped: bool,
    pidfile: PathBuf,
}

impl Serve {
    /// Ends the managed tree, retaining its record if cleanup is unconfirmed.
    async fn stop(mut self) {
        self.reaped = agent::terminate_process_tree(&mut self.child, &mut self.tree).await;
    }
}

impl Drop for Serve {
    /// The tools the serve started belong to its tree and end with it.
    fn drop(&mut self) {
        if !self.reaped && (cfg!(windows) || self.child.id() == Some(self.tree.root())) {
            self.tree.kill();
        }
        if matches!(tree::Leftover::find(self.tree.token()), Ok(None)) {
            let _ = std::fs::remove_file(&self.pidfile);
        }
    }
}

/// A serve an earlier run of the Node left is killed, not adopted: its runs died with that Node
/// and probes read them back from the store. Only a tree whose own command line is such a serve
/// is touched; a recorded identifier that now belongs to something else is left running and its
/// stale record dropped, so a reused process group never blocks the next start.
fn kill_orphan(pidfile: &Path) {
    let Ok(token) = std::fs::read_to_string(pidfile) else {
        return;
    };
    match tree::stop_recorded(token.trim(), |member| {
        member.contains(" serve --hostname 127.0.0.1 --port ")
    }) {
        Ok(Some(_)) => tracing::info!(
            event = "opencode.leftover_stopped",
            "stopping the opencode serve left by an earlier run"
        ),
        Ok(None) => {
            let _ = std::fs::remove_file(pidfile);
        }
        Err(error) => {
            tracing::warn!(
                event = "opencode.leftover_left_alone",
                %error,
                "the opencode serve left by an earlier run was not ended"
            );
            let _ = std::fs::remove_file(pidfile);
        }
    }
    if matches!(tree::Leftover::find(token.trim()), Ok(None)) {
        let _ = std::fs::remove_file(pidfile);
    }
}

/// A bot turn in progress.
#[allow(dead_code)]
struct Live {
    /// Its first message, which steers name as the turn.
    turn: String,
    conn: Conn,
    /// Our messages in the order sent: the turn's, then the steered ones.
    sent: Vec<String>,
    last_post_ms: i64,
    /// Steers join until the turn is settled.
    open: bool,
}

/// Ends a turn's events, tool environment and steering however the turn ends.
#[allow(dead_code)]
struct TurnGuard<'a> {
    owner: &'a Opencode,
    session: String,
    events: tokio::task::JoinHandle<()>,
    serving: Option<Use>,
    start: &'a std::sync::Mutex<manager::StartEvidence>,
    terminal: bool,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.events.abort();
        self.owner.live.lock().expect("live").remove(&self.session);
        if !self.terminal
            && *self.start.lock().unwrap() != manager::StartEvidence::NotStarted
            && let Some(serving) = self.serving.take()
        {
            self.owner
                .unresolved_uses
                .lock()
                .expect("unresolved uses")
                .insert(format!("session:{}", self.session), serving);
        }
    }
}

/// What became of a message sent to the serve.
#[allow(dead_code)]
enum Sent {
    Taken,
    /// Nothing ran.
    Refused(ExecFailure),
    Unknown(String),
}

impl Opencode {
    #[allow(dead_code)]
    pub(super) async fn native_directory(&self, session: &str) -> Result<PathBuf> {
        vibeface_protocol::validate_id(session).map_err(anyhow::Error::msg)?;
        let Some(conn) = self.running().await else {
            bail!("one-shot opencode run does not expose a live session directory query");
        };
        let native = self
            .session(&conn, session)
            .await?
            .context("the opencode session does not exist")?;
        ensure!(native["id"] == session, "opencode returned another session");
        let cwd = PathBuf::from(
            native["location"]["directory"]
                .as_str()
                .context("the opencode session has no native directory")?,
        );
        ensure!(
            cwd.is_absolute(),
            "the opencode session directory is not absolute"
        );
        Ok(cwd)
    }

    pub(crate) fn open(
        data_dir: &Path,
        bin: PathBuf,
        env: BTreeMap<String, String>,
    ) -> Result<Self> {
        let dir = data_dir.join("opencode");
        kill_orphan(&dir.join(PIDFILE));
        let run_pidfile = dir.join(RUN_PIDFILE);
        kill_run_orphans(&run_pidfile);
        Ok(Self {
            dir,
            roots: ProviderRoots::new(data_dir),
            launch: Arc::new(std::sync::Mutex::new(LaunchState {
                current: Launch { bin, env },
                pending: None,
                leases: 0,
            })),
            serve: Mutex::new(None),
            http: reqwest::Client::builder()
                .no_proxy()
                .connect_timeout(Duration::from_secs(5))
                .build()?,
            live: Default::default(),
            users: Default::default(),
            unresolved_uses: Default::default(),
            cancelled_inputs: Default::default(),
            run_pidfile,
            run_tokens: Default::default(),
            live_runs: Default::default(),
            live_bot_sessions: Default::default(),
        })
    }

    /// The program and variables of the next serve; one running with others is replaced when
    /// next used while nothing else uses it.
    pub(crate) fn set_launch(&self, bin: PathBuf, env: BTreeMap<String, String>) {
        let next = Launch { bin, env };
        let mut launch = self.launch.lock().expect("launch");
        if launch.current == next {
            launch.pending = None;
        } else if launch.leases > 0 {
            launch.pending = Some(next);
        } else {
            launch.current = next;
            launch.pending = None;
        }
    }

    pub(crate) fn lease(
        &self,
        bin: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<OpencodeLease> {
        ensure!(
            !self.configuration_pending(bin, env),
            "opencode launch change waits for active turns"
        );
        let mut launch = self.launch.lock().expect("launch");
        ensure!(
            launch.current.bin == bin && launch.current.env == *env && launch.pending.is_none(),
            "opencode launch changed; capture its configuration again"
        );
        launch.leases += 1;
        Ok(OpencodeLease(self.launch.clone()))
    }

    /// Whether saved settings differ from the launch `opencode serve` runs or is about to.
    pub(crate) fn launch_differs(&self, bin: &Path, env: &BTreeMap<String, String>) -> bool {
        let launch = self.launch.lock().expect("launch");
        launch.current.bin != bin || launch.current.env != *env || launch.pending.is_some()
    }

    pub(crate) fn configuration_pending(&self, bin: &Path, env: &BTreeMap<String, String>) -> bool {
        let expected = Launch {
            bin: bin.to_owned(),
            env: env.clone(),
        };
        if self.launch_differs(bin, env) {
            return true;
        }
        if self.users.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            return false;
        }
        match self.serve.try_lock() {
            Ok(serve) => serve.as_ref().is_some_and(|serve| serve.launch != expected),
            Err(_) => true,
        }
    }

    pub(crate) fn release_work(&self, work_id: &str) {
        self.cancelled_inputs
            .lock()
            .expect("cancelled inputs")
            .remove(&work_message(work_id));
        self.unresolved_uses
            .lock()
            .expect("unresolved uses")
            .remove(&format!("work:{work_id}"));
    }

    pub(crate) fn release_manager(&self, session: &str) {
        self.unresolved_uses
            .lock()
            .expect("unresolved uses")
            .remove(&format!("session:{session}"));
    }

    /// Stops any active one-shot runs or legacy serve and awaits termination.
    pub(crate) async fn stop(&self) {
        let active: Vec<(
            tokio::sync::watch::Sender<bool>,
            Option<tokio::task::JoinHandle<()>>,
        )> = {
            let mut runs = self
                .live_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            runs.drain()
                .map(|(_, run)| (run.cancel, run.task))
                .collect()
        };
        for (cancel, _) in &active {
            let _ = cancel.send(true);
        }
        for (_, task) in active {
            if let Some(handle) = task {
                let _ = tokio::time::timeout(RUN_STOP_WAIT, handle).await;
            }
        }
        if let Some(serve) = self.serve.lock().await.take() {
            serve.stop().await;
        }
    }

    fn record_run_token(&self, token: &str) {
        let mut tokens = self
            .run_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tokens.insert(token.to_owned());
        self.flush_run_pidfile(&tokens);
    }

    fn release_run_token(&self, token: &str) {
        let mut tokens = self
            .run_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tokens.remove(token);
        self.flush_run_pidfile(&tokens);
    }

    fn flush_run_pidfile(&self, tokens: &BTreeSet<String>) {
        if tokens.is_empty() {
            let _ = std::fs::remove_file(&self.run_pidfile);
            return;
        }
        let mut buf = String::new();
        for token in tokens {
            buf.push_str(token);
            buf.push('\n');
        }
        let _ = config::private_write(&self.run_pidfile, buf.as_bytes());
    }

    fn ensure_private_roots(&self) -> Result<()> {
        config::private_dir(&self.dir)?;
        for (name, value) in self.roots.env(Provider::Opencode) {
            if value == "true" {
                continue;
            }
            let path = Path::new(&value);
            config::private_dir(if name == "OPENCODE_DB" {
                path.parent()
                    .context("OpenCode database directory missing")?
            } else {
                path
            })?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_oneshot_run(
        &self,
        bin: &Path,
        cwd: &Path,
        launch_env: &BTreeMap<String, String>,
        extra_env: &BTreeMap<String, String>,
        session: Option<&str>,
        model: Option<&str>,
        files: &[PathBuf],
        prompt: &str,
    ) -> Result<(tree::Tree, tokio::process::Child)> {
        self.ensure_private_roots()?;
        let settings = serve_settings(launch_env);
        let args = build_run_args(session, model, files, prompt);
        let mut command = std::process::Command::new(bin);
        command
            .envs(launch_env)
            .envs(extra_env)
            .envs(self.roots.env(Provider::Opencode))
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CLI_CONFIG_CONTENT")
            .env_remove("OPENCODE_TEST_HOME")
            .env("OPENCODE_CONFIG_CONTENT", settings.to_string())
            .args(&args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let (tree, child) = tree::Tree::spawn(command, RUN_TREE_KEY, true)?;
        self.record_run_token(tree.token());
        Ok((tree, child))
    }

    /// The running serve and a use of it. A serve is started first when there is none or it
    /// died, and also when its launch changed and nothing else uses it: runs on it go on.
    #[allow(dead_code)]
    async fn conn(&self) -> Result<(Conn, Use)> {
        self.conn_for(None).await
    }

    #[allow(dead_code)]
    async fn conn_for(&self, expected: Option<Launch>) -> Result<(Conn, Use)> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut serve = self.serve.lock().await;
        let launch = self.launch.lock().expect("launch").current.clone();
        if let Some(expected) = &expected {
            ensure!(
                &launch == expected,
                "opencode launch changed; capture its configuration again"
            );
        }
        if let (Some(expected), Some(running)) = (&expected, serve.as_ref()) {
            ensure!(
                running.launch == *expected || self.users.load(SeqCst) == 0,
                "opencode launch change waits for active turns"
            );
        }
        if let Some(running) = serve.as_mut()
            && (running.launch == launch || self.users.load(SeqCst) > 0)
            && tree::try_observe_exit(&mut running.child).is_ok_and(|status| status.is_none())
        {
            self.users.fetch_add(1, SeqCst);
            return Ok((running.conn.clone(), Use(self.users.clone())));
        }
        if let Some(old) = serve.take() {
            old.stop().await;
        }
        let started = self.spawn(launch).await?;
        self.users.fetch_add(1, SeqCst);
        Ok((serve.insert(started).conn.clone(), Use(self.users.clone())))
    }

    /// The serve running now, never started here.
    async fn running(&self) -> Option<Conn> {
        let mut serve = self.serve.lock().await;
        let running = serve.as_mut()?;
        tree::try_observe_exit(&mut running.child)
            .is_ok_and(|status| status.is_none())
            .then(|| running.conn.clone())
    }

    #[allow(dead_code)]
    async fn spawn(&self, launch: Launch) -> Result<Serve> {
        config::private_dir(&self.dir)?;
        let pidfile = self.dir.join(PIDFILE);
        kill_orphan(&pidfile);
        if let Ok(token) = std::fs::read_to_string(&pidfile) {
            for _ in 0..20 {
                if matches!(tree::Leftover::find(token.trim()), Ok(None)) {
                    std::fs::remove_file(&pidfile)?;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        ensure!(
            !pidfile.exists(),
            "the previous opencode process tree has not been confirmed stopped"
        );
        for (name, value) in self.roots.env(Provider::Opencode) {
            if value == "true" {
                continue;
            }
            let path = Path::new(&value);
            config::private_dir(if name == "OPENCODE_DB" {
                path.parent()
                    .context("OpenCode database directory missing")?
            } else {
                path
            })?;
        }
        let dir = self.dir.canonicalize()?;
        let password = crate::crypto::random_hex(32);
        crate::logging::add_secret(&password);
        // the port may be taken before the serve binds it; the next use starts again.
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let settings = serve_settings(&launch.env);
        let mut command = std::process::Command::new(&launch.bin);
        command
            .envs(&launch.env)
            .envs(self.roots.env(Provider::Opencode))
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CLI_CONFIG_CONTENT")
            .env_remove("OPENCODE_TEST_HOME")
            .env("OPENCODE_SERVER_USERNAME", "opencode")
            .env("OPENCODE_SERVER_PASSWORD", &password)
            .env("OPENCODE_CONFIG_CONTENT", settings.to_string())
            .args([
                "serve",
                "--hostname",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let (tree, mut child) = tree::Tree::spawn(command, SERVE_TREE_KEY, true)?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let tool_base_env = tool_base_environment(&launch.env);
        let mut serve = Serve {
            launch,
            conn: Conn {
                base: String::new(),
                password,
                started_ms: now_ms(),
                tool_base_env,
            },
            child,
            pidfile,
            tree,
            reaped: false,
        };
        config::private_write(&serve.pidfile, serve.tree.token().as_bytes())?;
        if let Some(stderr) = stderr {
            tokio::spawn(crate::logging::forward_lines(
                stderr,
                usize::MAX >> 1,
                |line| {
                    crate::logging::child_line(
                        crate::logging::Source::Agent,
                        "opencode.serve.stderr",
                        line,
                        None,
                    )
                },
            ));
        }
        let mut lines = transport::Lines::new(
            tokio::io::BufReader::new(stdout.context("the opencode serve has no output")?),
            transport::FRAME_BYTES,
        );
        let listening = async {
            while let Some(line) = lines.next_line().await? {
                if let Some(base) = line.split("listening on ").nth(1) {
                    return anyhow::Ok(base.trim().trim_end_matches('/').to_owned());
                }
            }
            bail!("the opencode serve exited before it listened")
        };
        serve.conn.base = tokio::time::timeout(READY_WAIT, listening)
            .await
            .context("the opencode serve did not listen in time")??;
        // The password goes only to the loopback address the Node asked for.
        ensure!(
            serve.conn.base.starts_with("http://127.0.0.1:"),
            "the opencode serve listens on {}",
            serve.conn.base
        );
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                crate::logging::child_line(
                    crate::logging::Source::Agent,
                    "opencode.serve.stdout",
                    &line,
                    None,
                );
            }
        });
        tracing::info!(
            event = "opencode.serve.started",
            tree = serve.tree.token(),
            "opencode serve started"
        );
        Ok(serve)
    }

    /// One request to the serve: its status and JSON body, `null` when empty and the text when
    /// not JSON. An `Err` is a request whose fate is unknown.
    async fn call(
        &self,
        conn: &Conn,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(u16, Value)> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", conn.base))
            .basic_auth("opencode", Some(&conn.password))
            .query(query)
            .timeout(REQUEST_WAIT);
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(transport::json(body, transport::BODY_BYTES)?);
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        transport::body(response, transport::BODY_BYTES, &mut bytes).await?;
        let body = match serde_json::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) if bytes.is_empty() => Value::Null,
            Err(_) => Value::String(String::from_utf8_lossy(&bytes).chars().take(500).collect()),
        };
        Ok((status, body))
    }

    /// The session as opencode keeps it; `None` when it has none by that ID.
    async fn session(&self, conn: &Conn, id: &str) -> Result<Option<Value>> {
        match self
            .call(conn, Method::GET, &format!("/api/session/{id}"), &[], None)
            .await?
        {
            (200, envelope) => envelope
                .get("data")
                .cloned()
                .filter(|data| !data.is_null())
                .context("opencode sent a session response without data")
                .map(Some),
            (404, _) => Ok(None),
            (status, body) => bail!("opencode answered {status} reading session {id}: {body}"),
        }
    }

    #[allow(dead_code)]
    async fn message(&self, conn: &Conn, session: &str, id: &str) -> Result<Option<Value>> {
        let path = format!("/api/session/{session}/message/{id}");
        match self.call(conn, Method::GET, &path, &[], None).await? {
            (200, envelope) => envelope
                .get("data")
                .cloned()
                .filter(|data| !data.is_null())
                .context("opencode sent a message response without data")
                .map(Some),
            (404, _) => Ok(None),
            (status, body) => bail!("opencode answered {status} reading message {id}: {body}"),
        }
    }

    /// Whether a run goes on in the session, as v2's active-session map reports it.
    async fn busy(&self, conn: &Conn, session: &str) -> Result<bool> {
        let (status, body) = self
            .call(conn, Method::GET, "/api/session/active", &[], None)
            .await?;
        ensure!(
            status == 200,
            "opencode answered {status} reading active sessions"
        );
        Ok(body["data"]
            .as_object()
            .context("opencode sent no active session map")?
            .contains_key(session))
    }

    /// The session's messages from `first` on, oldest first; `None` when it has no `first`.
    async fn tail(&self, conn: &Conn, session: &str, first: &str) -> Result<Option<Vec<Value>>> {
        let path = format!("/api/session/{session}/message");
        for limit in [64, 512, 4096] {
            let query = [("limit", limit.to_string()), ("order", "desc".to_owned())];
            let query = query.each_ref().map(|(key, value)| (*key, value.as_str()));
            let (status, body) = self.call(conn, Method::GET, &path, &query, None).await?;
            ensure!(
                status == 200,
                "opencode answered {status} reading session {session}"
            );
            let mut messages = body
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .context("opencode sent no message list")?;
            messages.reverse();
            if let Some(at) = messages.iter().position(|m| m["id"] == first) {
                return Ok(Some(messages.split_off(at)));
            }
            if messages.len() < limit as usize {
                return Ok(None);
            }
        }
        // a message 4096 back reads as gone; turns and works read recent ones.
        Ok(None)
    }

    async fn inbox(&self, conn: &Conn, session: &str) -> Result<Vec<Value>> {
        let (status, body) = self
            .call(
                conn,
                Method::GET,
                &format!("/api/session/{session}/inbox"),
                &[],
                None,
            )
            .await?;
        ensure!(
            status == 200,
            "opencode answered {status} reading session inbox"
        );
        Ok(body["data"]
            .as_array()
            .context("opencode sent no inbox list")?
            .to_owned())
    }

    async fn inbox_contains(&self, conn: &Conn, session: &str, id: &str) -> Result<bool> {
        Ok(self
            .inbox(conn, session)
            .await?
            .iter()
            .any(|item| item["id"] == id))
    }

    #[allow(dead_code)]
    async fn cancel_inbox_message(&self, conn: &Conn, session: &str, id: &str) -> Result<bool> {
        if !self.inbox_contains(conn, session, id).await? {
            return Ok(false);
        }
        let (status, body) = self
            .call(
                conn,
                Method::DELETE,
                &format!("/api/session/{session}/inbox/{id}"),
                &[],
                None,
            )
            .await?;
        ensure!(
            status == 204,
            "opencode refused the inbox cancellation ({status}): {body}"
        );
        Ok(!self.inbox_contains(conn, session, id).await?
            && self.message(conn, session, id).await?.is_none())
    }

    #[allow(dead_code)]
    async fn received(&self, conn: &Conn, session: &str, id: &str) -> Result<bool> {
        if self.message(conn, session, id).await?.is_some() {
            return Ok(true);
        }
        self.inbox_contains(conn, session, id).await
    }

    #[allow(dead_code)]
    async fn switch_model(&self, conn: &Conn, session: &str, model: &Value) -> Result<()> {
        let (status, body) = self
            .call(
                conn,
                Method::POST,
                &format!("/api/session/{session}/model"),
                &[],
                Some(&json!({"model":model})),
            )
            .await?;
        ensure!(
            status == 204,
            "opencode refused the model switch ({status}): {body}"
        );
        Ok(())
    }

    /// v2 replaces the complete shell environment, so no key from the serve reaches a tool.
    #[allow(dead_code)]
    async fn environment(
        &self,
        conn: &Conn,
        session: &str,
        tool_env: &BTreeMap<String, String>,
    ) -> Result<()> {
        let mut variables = conn.tool_base_env.clone();
        variables.extend(tool_env.clone());
        variables.extend(self.roots.env(Provider::Opencode));
        let (status, body) = self
            .call(
                conn,
                Method::PUT,
                &format!("/api/session/{session}/environment"),
                &[],
                Some(&json!({"variables":variables})),
            )
            .await?;
        ensure!(
            status == 204,
            "opencode refused the tool environment ({status}): {body}"
        );
        Ok(())
    }

    /// Attaches the stable instructions to the session itself rather than to a message, so a
    /// compaction that summarizes the history keeps them whole.
    #[allow(dead_code)]
    async fn instruct(&self, conn: &Conn, session: &str, instructions: &str) -> Result<()> {
        let (status, body) = self
            .call(
                conn,
                Method::PUT,
                &format!("/api/experimental/session/{session}/instructions/entries/vibeface"),
                &[],
                Some(&json!({"value":instructions})),
            )
            .await?;
        ensure!(
            !matches!(status, 404 | 405),
            "opencode has no session instruction entries ({status}); it needs an update"
        );
        ensure!(
            status == 204,
            "opencode refused the instructions ({status}): {body}"
        );
        Ok(())
    }

    /// Creates a session in `directory`; its ID. The session's own rules allow every tool but
    /// questions, which nobody answers: they come after the agent's and the user's configured
    /// rules, and the last that matches wins. A subagent's session does not take them.
    #[allow(dead_code)]
    async fn create(
        &self,
        conn: &Conn,
        directory: &str,
        model: Option<&Value>,
    ) -> Result<String, ExecFailure> {
        let mut body = json!({
            "agent":"build",
            "location":{"directory":directory},
            "permissions":[
                {"action":"*","resource":"*","effect":"allow"},
                {"action":"question","resource":"*","effect":"deny"}
            ]
        });
        if let Some(model) = model {
            body["model"] = model.clone();
        }
        match self
            .call(conn, Method::POST, "/api/session", &[], Some(&body))
            .await
        {
            Ok((200..=299, envelope)) => match envelope["data"]["id"].as_str() {
                Some(id) if vibeface_protocol::validate_id(id).is_ok() => Ok(id.to_owned()),
                _ => Err(ExecFailure::new(
                    FailureKind::Unknown,
                    "opencode created a session without an ID",
                )),
            },
            Ok((status, body)) => Err(http_failure(status, &body)),
            Err(error) => Err(ExecFailure::new(
                FailureKind::Transport,
                format!("opencode: {error:#}"),
            )),
        }
    }

    /// Sends a message; opencode runs it, or takes it into the run going on.
    #[allow(dead_code)]
    async fn send(&self, conn: &Conn, session: &str, body: &Value) -> Sent {
        let path = format!("/api/session/{session}/prompt");
        match self.call(conn, Method::POST, &path, &[], Some(body)).await {
            Ok((200, response))
                if response["data"]["id"] == body["id"]
                    && response["data"]["sessionID"] == session =>
            {
                Sent::Taken
            }
            Ok((status @ 400..=499, body)) => Sent::Refused(http_failure(status, &body)),
            Ok((status, body)) => Sent::Unknown(format!("opencode answered {status}: {body}")),
            Err(error) => Sent::Unknown(format!("opencode: {error:#}")),
        }
    }

    #[allow(dead_code)]
    async fn abort(&self, conn: &Conn, session: &str) -> Result<(u16, Value)> {
        let path = format!("/api/session/{session}/interrupt");
        let query = [("resume", "false")];
        self.call(conn, Method::POST, &path, &query, None).await
    }

    /// An interrupt leaves queued input intact, so remove this turn's queued messages first.
    #[allow(dead_code)]
    async fn stop_run(&self, conn: &Conn, session: &str, last: &str) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let (mut sent, _) = self.posted(session);
        if !sent.iter().any(|id| id == last) {
            sent.push(last.to_owned());
        }
        let mut cancelled = BTreeSet::new();
        loop {
            for id in &sent {
                if matches!(self.cancel_inbox_message(conn, session, id).await, Ok(true)) {
                    cancelled.insert(id.clone());
                }
            }
            let _ = self.abort(conn, session).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let mut ended = matches!(self.busy(conn, session).await, Ok(false));
            for id in &sent {
                ended &= cancelled.contains(id)
                    || matches!(self.message(conn, session, id).await, Ok(Some(_)));
            }
            if ended {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
        }
    }

    /// What the turn in `session` sent, in order, and when it last sent.
    fn posted(&self, session: &str) -> (Vec<String>, i64) {
        let live = self.live.lock().expect("live");
        live.get(session)
            .map(|turn| (turn.sent.clone(), turn.last_post_ms))
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    fn touch(&self, session: &str) {
        if let Some(turn) = self.live.lock().expect("live").get_mut(session) {
            turn.last_post_ms = now_ms();
        }
    }

    pub(crate) fn shift_after_sleep(&self, sleep_ms: i64) {
        if sleep_ms <= 0 {
            return;
        }
        for turn in self.live.lock().expect("live").values_mut() {
            turn.last_post_ms = turn.last_post_ms.saturating_add(sleep_ms);
        }
    }

    /// Closes the turn in `session` to steers; the last message it sent.
    #[allow(dead_code)]
    fn close(&self, session: &str) -> String {
        let mut live = self.live.lock().expect("live");
        live.get_mut(session)
            .map(|turn| {
                turn.open = false;
                turn.sent.last().cloned().unwrap_or_default()
            })
            .unwrap_or_default()
    }

    /// The session's messages from the turn's first once its run is over, `None` while it runs.
    /// It is over once the session is idle and every message we sent is answered, shows
    /// unanswered (`QUIET_MS`) or not at all (`LOST_MS`), or opencode reported an error. That
    /// closes the turn to steers, unless one came in meanwhile.
    #[allow(dead_code)]
    async fn settled(
        &self,
        conn: &Conn,
        session: &str,
        errored: bool,
    ) -> Result<Option<Vec<Value>>> {
        let (sent, last_post) = self.posted(session);
        let Some(first) = sent.first() else {
            return Ok(None);
        };
        if self.busy(conn, session).await? {
            return Ok(None);
        }
        let messages = self.tail(conn, session, first).await?.unwrap_or_default();
        let chains: Vec<Chain> = sent.iter().map(|id| chain(&messages, id)).collect();
        let quiet = now_ms() - last_post;
        let over = errored
            || chains.iter().all(Chain::terminal)
            || (quiet > QUIET_MS && chains.iter().all(|chain| chain.visible))
            || quiet > LOST_MS;
        if !over {
            return Ok(None);
        }
        let mut live = self.live.lock().expect("live");
        if let Some(turn) = live.get_mut(session) {
            if turn.sent.len() != sent.len() {
                return Ok(None);
            }
            turn.open = false;
        }
        Ok(Some(messages))
    }

    pub(crate) async fn probe_reply(&self, session: &str, message_id: &str) -> Result<Probe> {
        self.probe_native(session, message_id, false).await
    }

    async fn probe_native(
        &self,
        session: &str,
        message_id: &str,
        infer_work_end: bool,
    ) -> Result<Probe> {
        vibeface_protocol::validate_id(session).map_err(anyhow::Error::msg)?;
        vibeface_protocol::validate_id(message_id).map_err(anyhow::Error::msg)?;
        let id = message_id.to_owned();
        let _ = infer_work_end;
        let Some(conn) = self.running().await else {
            return Ok(Probe::Missing);
        };
        let Some(found) = self.session(&conn, session).await? else {
            return Ok(Probe::Missing);
        };
        let epoch = conn.started_ms as u64;
        let Some(messages) = self.tail(&conn, session, &id).await? else {
            if self.inbox_contains(&conn, session, &id).await? {
                return Ok(Probe::Running { turn_id: id, epoch });
            }
            return Ok(Probe::NotStarted);
        };
        found["location"]["directory"]
            .as_str()
            .context("opencode sent a session without its directory")?;
        let later = messages.iter().skip(1).any(|m| m["type"] == "user");
        let busy = self.busy(&conn, session).await?;
        if !later && busy {
            return Ok(Probe::Running { turn_id: id, epoch });
        }
        let chain = chain(&messages, &id);
        let done = |status, error| Probe::Terminal {
            turn_id: id.clone(),
            status,
            text: chain.text.clone(),
            error,
        };
        let finished = |reply: &Value| {
            if infer_work_end {
                !reply["time"]["completed"].is_null()
                    && (later
                        || !matches!(reply["finish"].as_str(), Some("tool-calls" | "unknown")))
            } else {
                final_reply(reply)
            }
        };
        Ok(match &chain.reply {
            Some(reply) if reply["error"]["type"] == "aborted" => {
                done(TurnStatus::Interrupted, None)
            }
            Some(reply) if !reply["error"].is_null() => {
                done(TurnStatus::Failed, Some(failure_of(&reply["error"])))
            }
            Some(reply) if finished(reply) => done(TurnStatus::Completed, None),
            _ if !infer_work_end => Probe::Missing,
            _ if chain.created_ms < conn.started_ms => {
                let failure = ExecFailure::new(
                    FailureKind::Restarted,
                    "the opencode serve running this work stopped",
                );
                done(TurnStatus::Interrupted, Some(failure))
            }
            _ if busy || now_ms() - chain.created_ms < QUIET_MS => Probe::Running {
                turn_id: id.clone(),
                epoch,
            },
            _ => {
                let failure = ExecFailure::new(
                    FailureKind::Unknown,
                    "opencode ended this run without an answer; check that the model exists and its provider is signed in",
                );
                done(TurnStatus::Failed, Some(failure))
            }
        })
    }

    pub(crate) async fn manager_running(&self, session: &str) -> Option<bool> {
        if self
            .live_bot_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(session)
        {
            return Some(true);
        }
        let conn = {
            let mut serve = self.serve.lock().await;
            let Some(serve) = serve.as_mut() else {
                return Some(false);
            };
            match tree::try_observe_exit(&mut serve.child) {
                Ok(None) => serve.conn.clone(),
                Ok(Some(_)) => return Some(false),
                Err(_) => return None,
            }
        };
        if self.session(&conn, session).await.ok()?.is_none() {
            return Some(false);
        }
        if self.busy(&conn, session).await.ok()? {
            return Some(true);
        }
        Some(!self.inbox(&conn, session).await.ok()?.is_empty())
    }

    pub(crate) async fn run_turn<F, P, PF>(
        &self,
        context: &TurnExecutionContext<'_>,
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
        let previous = context.previous;
        let report = context.trace(ProviderStage::Validate);
        let error =
            |outcome, session: Option<&str>, failure| report.error(outcome, session, failure);
        let failed =
            |session: Option<&str>, failure| error(ManagerFailure::Failed, session, failure);
        let own = |detail: &str| ExecFailure::new(FailureKind::Unknown, detail);
        let stopped = |session: Option<&str>| {
            report.stopped(session, "stopped before the opencode run started")
        };
        if *cancel.borrow() {
            return Err(stopped(previous));
        }
        let bin = match &config.sdk {
            Sdk::Opencode { bin, .. } => bin.clone(),
            _ => {
                return Err(failed(
                    previous,
                    own("opencode needs its captured launch configuration"),
                ));
            }
        };
        let prompt = if previous.is_none() {
            let instructions = context.instructions();
            if instructions.trim().is_empty() {
                context.prompt.to_owned()
            } else {
                format!("{instructions}\n\n{}", context.prompt)
            }
        } else {
            context.prompt.to_owned()
        };
        let model = (!config.model.trim().is_empty()).then(|| config.model.trim());
        let env = context.provider_env();
        let extra_env = context.child_env();
        report.enter(ProviderStage::Launch);
        report.set_start(manager::StartEvidence::Unknown);
        let (mut tree, mut child) = self
            .spawn_oneshot_run(
                &bin,
                &config.workspace,
                env,
                &extra_env,
                previous,
                model,
                &[],
                &prompt,
            )
            .map_err(|err| {
                report.set_start(manager::StartEvidence::NotStarted);
                failed(previous, launch_failure(&err))
            })?;
        report.set_start(manager::StartEvidence::Started);
        let token = tree.token().to_owned();
        let mut live_session = previous.map(|id| {
            self.live_bot_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id.to_owned());
            LiveBotSession {
                set: &self.live_bot_sessions,
                session: id.to_owned(),
            }
        });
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
                    "opencode.run.stderr",
                    line,
                    None,
                )
            }));
        }
        let turn_id = config
            .turn_binding
            .as_ref()
            .map(|binding| binding.client_id.clone())
            .unwrap_or_else(|| reply_message(&uuid::Uuid::new_v4().to_string()));
        let mut parsed = ParsedRunOutput {
            session_id: previous.map(str::to_owned),
            ..Default::default()
        };
        let mut persist_opt = Some(persist_session);
        if let Some(id) = parsed.session_id.clone()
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
                } => match next {
                    Ok(Some(line)) => {
                        parse_run_jsonl_line(&line, &mut parsed);
                        if let Some(id) = parsed.session_id.clone()
                            && let Some(persist) = persist_opt.take()
                        {
                            match &mut live_session {
                                Some(guard) => guard.replace(id.clone()),
                                None => {
                                    self.live_bot_sessions
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .insert(id.clone());
                                    live_session = Some(LiveBotSession {
                                        set: &self.live_bot_sessions,
                                        session: id.clone(),
                                    });
                                }
                            }
                            let _ = persist(id.clone()).await;
                            let _ = context.record_native_session(&id, None).await;
                            let _ = context.record_started(&id, &turn_id).await;
                        }
                    }
                    Ok(None) => {
                        break child.wait().await.ok();
                    }
                    Err(err) => {
                        tracing::warn!(%err, "opencode run stdout stream ended with error");
                        break child.wait().await.ok();
                    }
                }
            }
        };
        if cancelled || timed_out {
            let _ = tokio::time::timeout(
                RUN_STOP_WAIT,
                agent::terminate_process_tree(&mut child, &mut tree),
            )
            .await;
            self.release_run_token(&token);
            if cancelled {
                return Err(report.stopped(parsed.session_id.as_deref(), "opencode run stopped"));
            }
            return Err(failed(
                parsed.session_id.as_deref(),
                ExecFailure::new(FailureKind::TimedOut, "opencode run timed out"),
            ));
        }
        let _ = agent::terminate_process_tree(&mut child, &mut tree).await;
        self.release_run_token(&token);
        let session = parsed
            .session_id
            .clone()
            .unwrap_or_else(|| hashed("ses_", &uuid::Uuid::new_v4().to_string(), 24));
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
                .unwrap_or_else(|| "opencode run exited unsuccessfully".into());
            return Err(failed(Some(&session), own(&detail)));
        }
        let output = report.redact_text(parsed.text);
        let output = crate::scheduler::prefix(&output, MAX_OUTPUT).to_owned();
        if !output.is_empty() {
            let _ = progress(json!({"type":"text_snapshot","text":output})).await;
        }
        Ok(AgentResult {
            session_id: Some(session),
            output,
            usage: model.map(|m| json!({"model": m})),
        })
    }
}

/// Forwards the serve's events of `session` until the stream ends or the turn goes; `up` fires
/// with the first event, `server.connected`.
#[allow(dead_code)]
async fn follow_events(
    http: reqwest::Client,
    conn: Conn,
    session: String,
    events: transport::JsonSender,
    up: tokio::sync::oneshot::Sender<()>,
) {
    let result = async {
        let mut response = http
            .get(format!("{}/api/event", conn.base))
            .basic_auth("opencode", Some(&conn.password))
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "opencode event stream refused"
        );
        let mut up = Some(up);
        let mut sse = transport::Sse::new(transport::FRAME_BYTES);
        while let Some(chunk) = response.chunk().await? {
            let mut input = chunk.as_ref();
            while let Some(bytes) = sse.next(&mut input)? {
                let event: Value = serde_json::from_slice(&bytes)?;
                if let Some(up) = up.take() {
                    let _ = up.send(());
                }
                if session_of(&event) == Some(session.as_str()) {
                    // HTTP requests use a different connection. The turn guard aborts this
                    // task on cancellation, including while a slow consumer holds the queue.
                    events.send(event).await?;
                }
            }
        }
        sse.finish()?;
        anyhow::Ok(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "opencode event stream stopped; reconcile through HTTP");
        events.fail(error);
    }
}

#[allow(dead_code)]
fn session_of(event: &Value) -> Option<&str> {
    event["data"]["sessionID"].as_str()
}

/// What the event stream showed of a turn: its answers as neutral progress, and the first error
/// opencode reported.
#[derive(Default)]
#[allow(dead_code)]
struct Seen {
    tools: HashMap<String, &'static str>,
    tool_names: HashMap<String, &'static str>,
    error: Option<ExecFailure>,
}

#[allow(dead_code)]
impl Seen {
    /// The progress an event shows; the user's own messages, reasoning and tool details stay out.
    fn apply(&mut self, event: &Value) -> Option<Value> {
        match event["type"].as_str()? {
            "session.text.delta" => {
                let data = &event["data"];
                let id = format!(
                    "{}:{}",
                    data["assistantMessageID"].as_str()?,
                    data["ordinal"].as_u64().unwrap_or_default()
                );
                Some(
                    json!({"type":"text_delta","item_id":bounded(&id, 128),"text":bounded(data["delta"].as_str()?, 8000)}),
                )
            }
            "session.text.ended" => {
                let data = &event["data"];
                let id = format!(
                    "{}:{}",
                    data["assistantMessageID"].as_str()?,
                    data["ordinal"].as_u64().unwrap_or_default()
                );
                Some(
                    json!({"type":"text_snapshot","item_id":bounded(&id, 128),"text":bounded(data["text"].as_str()?, 8000)}),
                )
            }
            "session.tool.input.started" => {
                let data = &event["data"];
                let call = data["id"].as_str()?;
                let name = data["name"].as_str().unwrap_or("tool");
                let name = tool_name(name);
                self.tool_names.insert(call.to_owned(), name);
                (self.tools.insert(call.to_owned(), "running") != Some("running")).then(|| {
                    json!({"type":"tool","item_id":bounded(call, 128),"name":name,"status":"running"})
                })
            }
            "session.tool.success" | "session.tool.failed" => {
                let data = &event["data"];
                let call = data["id"].as_str()?;
                let name = self.tool_names.get(call).copied().unwrap_or("tool");
                (self.tools.insert(call.to_owned(), "completed") != Some("completed")).then(|| {
                    json!({"type":"tool","item_id":bounded(call, 128),"name":name,"status":"completed"})
                })
            }
            "session.execution.failed" if self.error.is_none() => {
                self.error = Some(failure_of(&event["data"]["error"]));
                None
            }
            "session.execution.interrupted" if self.error.is_none() => {
                self.error = Some(ExecFailure::new(
                    FailureKind::Unknown,
                    "opencode execution interrupted",
                ));
                None
            }
            _ => None,
        }
    }
}

#[allow(dead_code)]
fn tool_name(tool: &str) -> &'static str {
    match tool {
        "bash" => "command",
        "edit" | "write" | "patch" | "multiedit" | "apply_patch" => "file change",
        "webfetch" | "websearch" => "web search",
        _ => "tool",
    }
}

/// One message we sent and what answered it.
#[allow(dead_code)]
struct Chain {
    visible: bool,
    created_ms: i64,
    /// The last assistant message answering it.
    reply: Option<Value>,
    /// The last text its answers gave.
    text: String,
}

impl Chain {
    fn terminal(&self) -> bool {
        (self.reply.as_ref()).is_some_and(|reply| final_reply(reply) || !reply["error"].is_null())
    }
}

fn final_reply(reply: &Value) -> bool {
    !reply["time"]["completed"].is_null()
        && matches!(
            reply["finish"].as_str(),
            Some("stop" | "length" | "content-filter")
        )
}

/// Each v2 user message owns the assistant messages until the next user message.
fn chain(messages: &[Value], id: &str) -> Chain {
    let user_at = messages.iter().position(|message| message["id"] == id);
    let user = user_at.map(|at| &messages[at]);
    let replies: Vec<&Value> = user_at
        .into_iter()
        .flat_map(|at| messages.iter().skip(at + 1))
        .take_while(|message| message["type"] != "user")
        .filter(|message| message["type"] == "assistant")
        .collect();
    Chain {
        visible: user.is_some(),
        created_ms: (user.and_then(|message| message["time"]["created"].as_i64()))
            .unwrap_or_default(),
        reply: replies.last().map(|message| (*message).clone()),
        text: (replies.iter().rev().map(|message| text_of(message)))
            .find(|text| !text.trim().is_empty())
            .unwrap_or_default(),
    }
}

/// The text an assistant message shows: its own text parts, not the ones opencode adds.
fn text_of(message: &Value) -> String {
    (message["content"].as_array().into_iter().flatten())
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What an error opencode recorded means.
fn failure_of(error: &Value) -> ExecFailure {
    let name = error["type"]
        .as_str()
        .or_else(|| error["_tag"].as_str())
        .unwrap_or("opencode error");
    let detail = error["message"]
        .as_str()
        .map_or_else(|| format!("opencode: {name}"), str::to_owned);
    match (name, error["status"].as_u64()) {
        (_, Some(401 | 403)) | ("provider.auth", _) => {
            ExecFailure::new(FailureKind::AuthFailed, detail)
        }
        (_, Some(429)) => ExecFailure::new(FailureKind::Quota, detail),
        (_, Some(500..=599)) => ExecFailure::new(FailureKind::Transport, detail),
        (_, Some(400..=499)) => ExecFailure::upstream(detail, FailureKind::Rejected),
        _ => ExecFailure::upstream(detail, FailureKind::Unknown),
    }
}

#[allow(dead_code)]
fn http_failure(status: u16, body: &Value) -> ExecFailure {
    let detail = body["message"]
        .as_str()
        .map_or_else(|| body.to_string(), str::to_owned);
    ExecFailure::upstream(
        format!("opencode refused ({status}): {detail}"),
        FailureKind::Rejected,
    )
}

fn launch_failure(error: &anyhow::Error) -> ExecFailure {
    let missing = (error.downcast_ref::<std::io::Error>())
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    let kind = if missing {
        FailureKind::MissingBinary
    } else {
        FailureKind::Unknown
    };
    ExecFailure::new(kind, format!("opencode could not start: {error:#}"))
}

/// opencode names a model `provider/model`; empty or "auto" leaves the choice to it.
fn parse_model(model: &str) -> Result<Option<Value>, ExecFailure> {
    let model = model.trim();
    if model.is_empty() || model == "auto" {
        return Ok(None);
    }
    match model.split_once('/') {
        Some((provider, id)) if !provider.is_empty() && !id.is_empty() => {
            Ok(Some(json!({"providerID":provider,"id":id})))
        }
        _ => Err(ExecFailure::new(
            FailureKind::NoModel,
            format!("opencode names models provider/model, not {model:?}"),
        )),
    }
}

/// The serve's configuration: the launch's own (a custom endpoint) under the Node's fixed
/// settings, which win.
fn serve_settings(launch: &BTreeMap<String, String>) -> Value {
    let mut settings = launch
        .get("OPENCODE_CONFIG_CONTENT")
        .and_then(|content| serde_json::from_str::<Value>(content).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let permission = json!({"*":"allow","question":"deny"});
    for (key, value) in [
        ("$schema", json!("https://opencode.ai/config.json")),
        ("autoupdate", json!(false)),
        ("share", json!("disabled")),
        ("permission", permission.clone()),
        ("agent", json!({"build":{"permission":permission}})),
    ] {
        settings[key] = value;
    }
    settings
}

#[allow(dead_code)]
fn tool_base_environment(launch: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    [
        "PATH",
        "HOME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LC_MESSAGES",
        "TZ",
        "SystemRoot",
        "SystemDrive",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
    ]
    .into_iter()
    .filter_map(|name| {
        let value = launch
            .get(name)
            .cloned()
            .or_else(|| {
                if cfg!(windows) {
                    launch
                        .iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(name))
                        .map(|(_, value)| value.clone())
                } else {
                    None
                }
            })
            .or_else(|| std::env::var(name).ok())?;
        Some((name.into(), value))
    })
    .collect()
}

/// An ID opencode takes, the same for the same seed.
fn hashed(prefix: &str, seed: &str, len: usize) -> String {
    format!("{prefix}{}", &crate::crypto::digest(seed.as_bytes())[..len])
}

/// The message a work is sent as: a restart reads the run back by it.
fn work_message(work_id: &str) -> String {
    hashed("msg_", &format!("vibeface-work:{work_id}"), 24)
}

#[allow(dead_code)]
fn steer_message(message_id: &str) -> String {
    hashed("msg_", &format!("vibeface-steer:{message_id}"), 24)
}

/// An image of a work as opencode takes it: an existing local file.
#[allow(dead_code)]
fn image_part(image: &Value) -> Result<Value, ExecFailure> {
    let refuse = |why: &str| {
        ExecFailure::new(
            FailureKind::Rejected,
            format!("opencode cannot take image {image}: {why}"),
        )
    };
    let path = Path::new(image.as_str().ok_or_else(|| refuse("not a path"))?);
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp") => {}
        _ => return Err(refuse("it takes png, jpeg, gif and webp files")),
    }
    if !(path.is_absolute() && path.is_file()) {
        return Err(refuse("not an existing absolute path"));
    }
    let url = reqwest::Url::from_file_path(path).map_err(|()| refuse("not a file path"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("image");
    Ok(json!({"uri":url.as_str(),"name":name}))
}

/// Follows a started work until it ends. Probes only read, so nothing is ever sent again; the
/// reconcile follows the works of an earlier run.
#[allow(dead_code)]
async fn follow(node: std::sync::Weak<Runtime>, network: String, work_id: String) {
    loop {
        tokio::time::sleep(WORK_TICK).await;
        let Some(node) = node.upgrade() else {
            return;
        };
        let Ok(Some(record)) = ({
            let work_id = work_id.to_owned();
            node.store
                .call("opencode.work_record", move |store| {
                    store.work_record(&work_id)
                })
                .await
        }) else {
            return;
        };
        let starting = matches!(record.state, WorkState::Starting { .. });
        if !starting
            && !matches!(
                record.state,
                WorkState::Running { .. } | WorkState::Interrupting { .. }
            )
        {
            return;
        }
        let signal = match Executor::probe(node.opencode.as_ref(), &record).await {
            Ok(Probe::Running { turn_id, epoch }) if starting => {
                Signal::TurnStarted { turn_id, epoch }
            }
            Ok(probe @ Probe::Terminal { .. }) => Signal::Probed(probe),
            _ => continue,
        };
        if let Err(error) = node.signal_work(&network, &work_id, signal).await {
            tracing::debug!(%error, work_id, "the opencode work waits for its next probe");
        }
    }
}

/// opencode works run on the Node's serve: the Node creates the session, journals it and sends
/// the work itself under a message ID made from the work ID.
fn parse_run_image_paths(args: &Value) -> Result<Vec<PathBuf>, ExecFailure> {
    let mut files = Vec::new();
    for image in args["images"].as_array().into_iter().flatten() {
        let raw = image.as_str().ok_or_else(|| {
            ExecFailure::new(
                FailureKind::Rejected,
                format!("opencode cannot take image {image}: not a path"),
            )
        })?;
        let path = PathBuf::from(raw);
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        match extension.as_deref() {
            Some("png" | "jpg" | "jpeg" | "gif" | "webp") => {}
            _ => {
                return Err(ExecFailure::new(
                    FailureKind::Rejected,
                    format!(
                        "opencode cannot take image {image}: it takes png, jpeg, gif and webp files"
                    ),
                ));
            }
        }
        if !(path.is_absolute() && path.is_file()) {
            return Err(ExecFailure::new(
                FailureKind::Rejected,
                format!("opencode cannot take image {image}: not an existing absolute path"),
            ));
        }
        files.push(path);
    }
    Ok(files)
}

#[allow(clippy::too_many_arguments)]
async fn run_work_oneshot(
    node: std::sync::Weak<Runtime>,
    network: String,
    work_id: String,
    turn_id: String,
    initial_session: Option<String>,
    mut tree: tree::Tree,
    mut child: tokio::process::Child,
    token: String,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) {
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
                "opencode.run.work.stderr",
                line,
                None,
            )
        }));
    }
    let mut parsed = ParsedRunOutput {
        session_id: initial_session,
        ..Default::default()
    };
    let mut started = false;
    if let (Some(id), Some(node_arc)) = (parsed.session_id.clone(), node.upgrade()) {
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
                    parse_run_jsonl_line(&line, &mut parsed);
                    if !started
                        && let (Some(id), Some(node_arc)) = (parsed.session_id.clone(), node.upgrade())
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
                    tracing::warn!(%err, work_id, "opencode run work stdout ended with error");
                    break child.wait().await.ok();
                }
            }
        }
    };
    let _ = agent::terminate_process_tree(&mut child, &mut tree).await;
    let Some(node) = node.upgrade() else {
        return;
    };
    node.opencode
        .live_runs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&work_id);
    node.opencode.release_run_token(&token);
    if !started {
        let fallback_session = parsed
            .session_id
            .unwrap_or_else(|| hashed("ses_", &work_id, 24));
        let _ = node
            .signal_work(&network, &work_id, Signal::ThreadCreated(fallback_session))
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
            .unwrap_or_else(|| "opencode run exited unsuccessfully".into());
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

/// opencode works run as one-shot `opencode run --format json --standalone --auto` subprocesses.
impl Executor for Opencode {
    fn start_or_resume<'a>(
        &'a self,
        node: &'a Arc<Runtime>,
        network: &'a str,
        work: &'a WorkSpec,
        thread: Option<&'a str>,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let files = match parse_run_image_paths(args) {
                Ok(files) => files,
                Err(failure) => return Err(failure.into()),
            };
            if let Err(failure) = parse_model(work.execution_model().unwrap_or_default()) {
                return Err(failure.into());
            }
            let cwd = Path::new(&work.cwd);
            if !(cwd.is_absolute() && cwd.is_dir()) {
                return Err(ExecFailure::new(
                    FailureKind::Rejected,
                    "the work directory must be an existing absolute path",
                )
                .into());
            }
            let launch = self.launch.lock().expect("launch").current.clone();
            let access = node.work_launch(&work.work_id);
            let prompt = match &access {
                Some(access) => access.prompt(&work.prompt),
                None => work.prompt.clone(),
            };
            let extra_env = access.map(|access| access.env).unwrap_or_default();
            let (tree, child) = self
                .spawn_oneshot_run(
                    &launch.bin,
                    cwd,
                    &launch.env,
                    &extra_env,
                    thread,
                    work.execution_model(),
                    &files,
                    &prompt,
                )
                .map_err(|err| launch_failure(&err))?;
            let token = tree.token().to_owned();
            let turn_id = work_message(&work.work_id);
            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
            let handle = tokio::spawn(run_work_oneshot(
                Arc::downgrade(node),
                network.to_owned(),
                work.work_id.clone(),
                turn_id.clone(),
                thread.map(str::to_owned),
                tree,
                child,
                token,
                cancel_rx,
            ));
            self.live_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    work.work_id.clone(),
                    LiveRun {
                        turn_id,
                        cancel: cancel_tx,
                        task: Some(handle),
                    },
                );
            Ok(false)
        })
    }

    fn probe<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<Probe>> {
        Box::pin(async move {
            let live = self
                .live_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(run) = live.get(&work.work_id) {
                return Ok(Probe::Running {
                    turn_id: run.turn_id.clone(),
                    epoch: 0,
                });
            }
            Ok(Probe::Missing)
        })
    }

    fn interrupt<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let cancel = self
                .live_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&work.work_id)
                .map(|run| run.cancel.clone());
            match cancel {
                Some(cancel) => {
                    let _ = cancel.send(true);
                    Ok(())
                }
                None => bail!("opencode run is not running this work"),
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
            SteerAck::Refused("one-shot opencode run cannot steer a running turn".into())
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn opencode_errors_and_model_names_read_as_failures() {
        assert_eq!(parse_model("").unwrap(), None);
        assert_eq!(
            parse_model("openai/gpt-5").unwrap(),
            Some(json!({"providerID": "openai", "id": "gpt-5"}))
        );
        assert!(parse_model("missing-slash").is_err());
        let failure = failure_of(&json!({"type": "provider", "message": "401 unauthorized"}));
        assert!(failure.detail.contains("401 unauthorized"));
    }

    #[test]
    fn serve_settings_keep_the_endpoint_under_fixed_permissions() {
        let mut env = BTreeMap::new();
        env.insert(
            crate::providers::OPENCODE_ENDPOINT_KEY.into(),
            "synthetic-key".into(),
        );
        let settings = serve_settings(&env);
        assert!(settings.is_object());
        assert!(!settings.to_string().contains("synthetic-key"));
    }

    #[test]
    fn parse_run_jsonl_extracts_session_text_and_errors() {
        let mut out = ParsedRunOutput::default();
        parse_run_jsonl_line(r#"{"type":"step_start","sessionID":"ses_abc"}"#, &mut out);
        parse_run_jsonl_line(
            r#"{"type":"text","sessionID":"ses_abc","part":{"text":"part one"}}"#,
            &mut out,
        );
        parse_run_jsonl_line(
            r#"{"type":"text","sessionID":"ses_abc","part":{"text":"part two"}}"#,
            &mut out,
        );
        assert_eq!(out.session_id.as_deref(), Some("ses_abc"));
        assert_eq!(out.text, "part one\n\npart two");
        assert!(!out.failed);

        let mut err = ParsedRunOutput::default();
        parse_run_jsonl_line(
            r#"{"type":"error","sessionID":"ses_err","error":{"data":{"message":"bad model"}}}"#,
            &mut err,
        );
        assert!(err.failed);
        assert_eq!(err.session_id.as_deref(), Some("ses_err"));
        assert_eq!(err.error.as_deref(), Some("bad model"));
    }

    #[tokio::test]
    async fn oneshot_opencode_run_resume_error_xdg_and_cancel_process_tree() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("vibeface-opencode-run-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let bin = dir.join("fake-opencode-run");
        let log_file = dir.join("args.log");
        let env_file = dir.join("env.log");
        let image = dir.join("shot.png");
        std::fs::write(&image, b"png")?;
        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "{log}"
printf 'XDG_DATA_HOME=%s\nXDG_CONFIG_HOME=%s\nOPENCODE_DB=%s\nOPENCODE_SERVER_PASSWORD=%s\n' \
  "${{XDG_DATA_HOME:-}}" "${{XDG_CONFIG_HOME:-}}" "${{OPENCODE_DB:-}}" "${{OPENCODE_SERVER_PASSWORD:-}}" > "{env}"
case "$*" in
  *SLEEP*)
    printf '{{"type":"step_start","sessionID":"ses_sleep"}}\n'
    sleep 30
    ;;
  *FAIL*)
    printf '{{"type":"error","sessionID":"ses_fail","error":{{"message":"boom"}}}}\n'
    exit 1
    ;;
  *)
    printf '{{"type":"text","sessionID":"ses_fake_1","part":{{"text":"ok:opencode"}}}}\n'
    printf '{{"type":"step_finish","sessionID":"ses_fake_1"}}\n'
    ;;
esac
"#,
            log = log_file.display(),
            env = env_file.display(),
        );
        std::fs::write(&bin, script)?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;

        let opencode = Opencode::open(&dir, bin.clone(), BTreeMap::new())?;
        let (tree, child) = opencode.spawn_oneshot_run(
            &bin,
            &dir,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
            Some("openai/gpt-5"),
            std::slice::from_ref(&image),
            "hello",
        )?;
        let token = tree.token().to_owned();
        let output = child.wait_with_output().await?;
        opencode.release_run_token(&token);
        assert!(output.status.success());
        let mut parsed = ParsedRunOutput::default();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            parse_run_jsonl_line(line, &mut parsed);
        }
        assert_eq!(parsed.session_id.as_deref(), Some("ses_fake_1"));
        assert_eq!(parsed.text, "ok:opencode");
        assert!(!opencode.run_pidfile.exists());

        let env_recorded = std::fs::read_to_string(&env_file)?;
        assert!(env_recorded.contains("providers/opencode/data"));
        assert!(env_recorded.contains("providers/opencode/config"));
        assert!(env_recorded.contains("providers/opencode/data/opencode/opencode.db"));
        assert!(env_recorded.contains("OPENCODE_SERVER_PASSWORD=\n"));

        // Non-zero exit with structured JSONL error
        let (tree_err, child_err) = opencode.spawn_oneshot_run(
            &bin,
            &dir,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Some("ses_fake_1"),
            None,
            &[],
            "FAIL",
        )?;
        let token_err = tree_err.token().to_owned();
        let output_err = child_err.wait_with_output().await?;
        opencode.release_run_token(&token_err);
        assert!(!output_err.status.success());
        let mut parsed_err = ParsedRunOutput::default();
        for line in String::from_utf8_lossy(&output_err.stdout).lines() {
            parse_run_jsonl_line(line, &mut parsed_err);
        }
        assert!(parsed_err.failed);
        assert_eq!(parsed_err.error.as_deref(), Some("boom"));

        // Process-tree cancel cleans up pidfile
        let (mut tree2, mut child2) = opencode.spawn_oneshot_run(
            &bin,
            &dir,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Some("ses_fake_1"),
            None,
            &[],
            "SLEEP",
        )?;
        let token2 = tree2.token().to_owned();
        let mut lines = transport::Lines::new(
            tokio::io::BufReader::new(child2.stdout.take().unwrap()),
            transport::FRAME_BYTES,
        );
        let first = lines.next_line().await?.unwrap();
        assert!(first.contains("ses_sleep"));
        let terminated = tokio::time::timeout(
            RUN_STOP_WAIT,
            agent::terminate_process_tree(&mut child2, &mut tree2),
        )
        .await?;
        opencode.release_run_token(&token2);
        assert!(terminated);
        assert!(!opencode.run_pidfile.exists());

        let recorded = std::fs::read_to_string(&log_file)?;
        assert!(recorded.contains("run --format json --standalone --auto"));
        assert!(recorded.contains("--model openai/gpt-5"));
        assert!(recorded.contains("--file "));
        assert!(recorded.contains("--session ses_fake_1"));
        assert!(!recorded.contains(" serve "));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn oneshot_env_precedence_start_evidence_running_state_and_stop() -> Result<()> {
        use crate::manager::{ManagerConfig, ManagerError, StartEvidence, TurnExecutionContext};
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("vibeface-opencode-reg-{}", uuid::Uuid::new_v4()));
        config::private_dir(&dir)?;
        let bin = dir.join("fake-opencode-reg");
        let env_file = dir.join("env.log");
        let script = format!(
            r#"#!/bin/sh
set -eu
printf 'XDG_DATA_HOME=%s\nXDG_CONFIG_HOME=%s\nOPENCODE_DB=%s\n' \
  "${{XDG_DATA_HOME:-}}" "${{XDG_CONFIG_HOME:-}}" "${{OPENCODE_DB:-}}" > "{env}"
case "$*" in
  *TIMEOUT*)
    sleep 30
    ;;
  *ACTIVE*)
    printf '{{"type":"step_start","sessionID":"ses_active"}}\n'
    sleep 1
    printf '{{"type":"text","sessionID":"ses_active","part":{{"text":"done"}}}}\n'
    ;;
esac
"#,
            env = env_file.display(),
        );
        std::fs::write(&bin, script)?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;

        let opencode = Arc::new(Opencode::open(&dir, bin.clone(), BTreeMap::new())?);

        // 1. Node-owned XDG/DB roots override extra_env.
        let mut override_attempt = BTreeMap::new();
        override_attempt.insert("XDG_DATA_HOME".into(), "/bad/data".into());
        override_attempt.insert("XDG_CONFIG_HOME".into(), "/bad/config".into());
        override_attempt.insert("OPENCODE_DB".into(), "/bad/opencode.db".into());
        let (tree, child) = opencode.spawn_oneshot_run(
            &bin,
            &dir,
            &BTreeMap::new(),
            &override_attempt,
            None,
            None,
            &[],
            "ENVCHECK",
        )?;
        let token = tree.token().to_owned();
        let _ = child.wait_with_output().await?;
        opencode.release_run_token(&token);
        let env_recorded = std::fs::read_to_string(&env_file)?;
        assert!(!env_recorded.contains("/bad/data"));
        assert!(!env_recorded.contains("/bad/config"));
        assert!(!env_recorded.contains("/bad/opencode.db"));
        assert!(env_recorded.contains("providers/opencode/data"));

        // 2. Timeout before sessionID sets StartEvidence != NotStarted.
        let cfg_timeout = ManagerConfig {
            sdk: Sdk::Opencode {
                server: opencode.clone(),
                bin: bin.clone(),
                launch: None,
            },
            workspace: dir.clone(),
            model: String::new(),
            reasoning_effort: None,
            timeout_secs: 1,
            custom_tools: BTreeMap::new(),
            tool_cli: None,
            instructions: String::new(),
            tool_env: BTreeMap::new(),
            tool_token: None,
            provider_env: override_attempt.clone(),
            process_started: None,
            turn_binding: None,
            restricted: false,
        };
        let ctx_timeout = TurnExecutionContext {
            config: &cfg_timeout,
            prompt: "TIMEOUT",
            previous: None,
        };
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let err = opencode
            .run_turn(
                &ctx_timeout,
                |_| async { Ok(()) },
                cancel_rx,
                |_| async { Ok(()) },
            )
            .await
            .err()
            .expect("timeout must fail");
        let manager_err = err.downcast_ref::<ManagerError>().unwrap();
        assert_ne!(manager_err.start, StartEvidence::NotStarted);

        // 3. manager_running tracks active one-shot bot session and clears on exit.
        let cfg_active = ManagerConfig {
            timeout_secs: 10,
            ..cfg_timeout.clone()
        };
        let oc_task = opencode.clone();
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let turn_handle = tokio::spawn(async move {
            let ctx = TurnExecutionContext {
                config: &cfg_active,
                prompt: "ACTIVE",
                previous: Some("ses_active"),
            };
            oc_task
                .run_turn(&ctx, |_| async { Ok(()) }, cancel_rx, |_| async { Ok(()) })
                .await
        });
        let seen_running = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if opencode.manager_running("ses_active").await == Some(true) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or(false);
        assert!(
            seen_running,
            "manager_running must report active one-shot turn"
        );
        let _ = turn_handle.await??;
        assert_ne!(opencode.manager_running("ses_active").await, Some(true));

        // 4. Opencode::stop() cancels & awaits active live_runs task and cleans pidfile.
        let (mut tree2, mut child2) = opencode.spawn_oneshot_run(
            &bin,
            &dir,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
            None,
            &[],
            "TIMEOUT",
        )?;
        let token2 = tree2.token().to_owned();
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let handle = tokio::spawn(async move {
            let _ = agent::wait_for_cancel(&mut stop_rx).await;
            let _ = agent::terminate_process_tree(&mut child2, &mut tree2).await;
        });
        opencode.live_runs.lock().unwrap().insert(
            "w-stop".into(),
            LiveRun {
                turn_id: "t-stop".into(),
                cancel: stop_tx,
                task: Some(handle),
            },
        );
        opencode.stop().await;
        opencode.release_run_token(&token2);
        assert!(opencode.live_runs.lock().unwrap().is_empty());
        assert!(
            !opencode.run_pidfile.exists(),
            "run pidfile removed after stop()"
        );

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
