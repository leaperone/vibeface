//! opencode on this device: one `opencode serve` on loopback that the Node starts when a bot turn
//! or a work first needs it, and starts again when it died or its program or variables changed.
//! Sessions live in opencode's own store, so a work is read back from there after a restart and
//! never sent again. v2 keeps a shell environment per session; each turn replaces it before
//! prompting with platform basics, private provider roots and that turn's Node tool credentials.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use super::executor::{Executor, SteerAck, SteerInput, SteerTrace};
use super::provider_adapter::bounded;
use super::*;
use crate::clock::now_ms;
use crate::manager::{self, ManagerFailure, Sdk, TurnExecutionContext};
#[cfg(test)]
use crate::manager::{ManagerConfig, ManagerError};
use crate::scheduling::{SteerOutcome, SteerTarget};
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
/// Names the serve's process tree in this account's job object namespace.
const SERVE_TREE_KEY: &str = "opencode-serve";
const READY_WAIT: Duration = Duration::from_secs(30);
const REQUEST_WAIT: Duration = Duration::from_secs(30);
/// How often a turn reads whether its run ended; the event stream may miss the end.
const TICK: Duration = Duration::from_secs(1);
const WORK_TICK: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 500 });
/// Our message shows, the session is idle and nothing answered it this long after the last send:
/// the run ended without an answer, as with a model opencode does not have.
const QUIET_MS: i64 = 10_000;
/// A message opencode has not shown this long after it was sent never arrived.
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
    /// Sessions a work is being sent into now.
    starting: std::sync::Mutex<BTreeSet<String>>,
    cancelled_inputs: std::sync::Mutex<BTreeSet<String>>,
}

/// One entry of a claim set, released when dropped.
struct Claim<'a>(&'a std::sync::Mutex<BTreeSet<String>>, String);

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
enum Sent {
    Taken,
    /// Nothing ran.
    Refused(ExecFailure),
    Unknown(String),
}

impl Opencode {
    pub(super) async fn native_directory(&self, session: &str) -> Result<PathBuf> {
        vibeface_protocol::validate_id(session).map_err(anyhow::Error::msg)?;
        let (conn, _serving) = self.conn().await?;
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
            starting: Default::default(),
            cancelled_inputs: Default::default(),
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

    /// Stops the serve; the Node calls this when it shuts down.
    pub(crate) async fn stop(&self) {
        if let Some(serve) = self.serve.lock().await.take() {
            serve.stop().await;
        }
    }

    /// The running serve and a use of it. A serve is started first when there is none or it
    /// died, and also when its launch changed and nothing else uses it: runs on it go on.
    async fn conn(&self) -> Result<(Conn, Use)> {
        self.conn_for(None).await
    }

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
        // ponytail: the port may be taken before the serve binds it; the next use starts again.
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
        // ponytail: a message 4096 back reads as gone; turns and works read recent ones.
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

    async fn received(&self, conn: &Conn, session: &str, id: &str) -> Result<bool> {
        if self.message(conn, session, id).await?.is_some() {
            return Ok(true);
        }
        self.inbox_contains(conn, session, id).await
    }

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

    async fn abort(&self, conn: &Conn, session: &str) -> Result<(u16, Value)> {
        let path = format!("/api/session/{session}/interrupt");
        let query = [("resume", "false")];
        self.call(conn, Method::POST, &path, &query, None).await
    }

    /// An interrupt leaves queued input intact, so remove this turn's queued messages first.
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
        let (conn, _serving) = if infer_work_end {
            let (conn, serving) = self.conn().await?;
            (conn, Some(serving))
        } else {
            (
                self.running().await.context("no opencode serve runs")?,
                None,
            )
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
        let workspace = config
            .workspace
            .to_str()
            .context("manager workspace must be an existing absolute directory")?;
        let report = context.trace(ProviderStage::Validate);
        let error =
            |outcome, session: Option<&str>, failure| report.error(outcome, session, failure);
        let failed =
            |session: Option<&str>, failure| error(ManagerFailure::Failed, session, failure);
        // Faults of this Node's own bookkeeping, not of opencode.
        let own = |detail: &str| ExecFailure::new(FailureKind::Unknown, detail);
        let unknown = |session: Option<&str>, detail: &str| {
            error(ManagerFailure::Unknown, session, own(detail))
        };
        let stopped = |session: Option<&str>| {
            report.stopped(session, "stopped before the opencode run started")
        };
        if *cancel.borrow() {
            return Err(stopped(previous));
        }
        let model = parse_model(&config.model).map_err(|failure| failed(previous, failure))?;
        report.enter(ProviderStage::Launch);
        let expected = match &config.sdk {
            Sdk::Opencode { bin, .. } => Launch {
                bin: bin.clone(),
                env: context.provider_env().clone(),
            },
            _ => {
                return Err(failed(
                    previous,
                    own("opencode needs its captured launch configuration"),
                ));
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(config.timeout_secs);
        let (conn, serving) = tokio::select! {
            biased;
            _ = agent::wait_for_cancel(&mut cancel) => return Err(stopped(previous)),
            _ = tokio::time::sleep_until(deadline) => return Err(failed(previous,
                ExecFailure::new(FailureKind::TimedOut, "opencode management timed out before the turn started"))),
            result = self.conn_for(Some(expected)) => result.map_err(|e| failed(previous, launch_failure(&e)))?,
        };
        report.enter(ProviderStage::SessionStart);
        let resumed = match previous {
            Some(id) => self.session(&conn, id).await.map_err(|e| {
                failed(
                    previous,
                    ExecFailure::new(FailureKind::Transport, format!("opencode: {e:#}")),
                )
            })?,
            None => None,
        };
        let (session, prompt, instructions) = match (resumed, previous) {
            (Some(found), Some(id)) => {
                let busy = self
                    .busy(&conn, id)
                    .await
                    .map_err(|e| failed(previous, own(&format!("read opencode status: {e}"))))?;
                let pending = self
                    .inbox(&conn, id)
                    .await
                    .map_err(|e| failed(previous, own(&format!("read opencode inbox: {e}"))))?;
                if busy || !pending.is_empty() {
                    return Err(failed(
                        previous,
                        ExecFailure::new(
                            FailureKind::WriterBusy,
                            "opencode still has a run or pending input in this session",
                        ),
                    ));
                }
                if let Some(model) = model.as_ref()
                    && found["model"] != *model
                {
                    self.switch_model(&conn, id, model).await.map_err(|e| {
                        failed(
                            previous,
                            ExecFailure::new(FailureKind::Transport, format!("opencode: {e:#}")),
                        )
                    })?;
                }
                (
                    id.to_owned(),
                    context.prompt_for_session(true).await.map_err(|e| {
                        failed(previous, own(&format!("compile the opencode prompt: {e}")))
                    })?,
                    context.turn_prefix(true),
                )
            }
            _ => {
                let id = (self.create(&conn, workspace, model.as_ref()).await)
                    .map_err(|f| failed(previous, f))?;
                (
                    id,
                    context.prompt_for_session(false).await.map_err(|e| {
                        failed(
                            previous,
                            own(&format!("compile the opencode fresh prompt: {e}")),
                        )
                    })?,
                    context.turn_prefix(false),
                )
            }
        };
        let native = Some(session.as_str());
        report.enter(ProviderStage::Record);
        if let Err(e) = persist_session(session.clone()).await {
            // A stop fences the attempt, so saving its session fails then.
            return Err(if *cancel.borrow() {
                stopped(native)
            } else {
                failed(native, own(&format!("persist the opencode session: {e}")))
            });
        }
        let message = match &config.turn_binding {
            Some(turn) => {
                context
                    .record_native_session(&session, None)
                    .await
                    .map_err(|e| failed(native, own(&format!("record the opencode turn: {e}"))))?;
                reply_message(&turn.client_id)
            }
            None => format!("msg_{}", crate::crypto::random_hex(12)),
        };
        let env = context.tool_env();
        report.enter(ProviderStage::SessionStart);
        self.environment(&conn, &session, &env)
            .await
            .map_err(|e| failed(native, own(&format!("set the tool environment: {e}"))))?;
        if !instructions.is_empty() {
            self.instruct(&conn, &session, &instructions)
                .await
                .map_err(|e| failed(native, own(&format!("set the instructions: {e}"))))?;
        }
        let (events_tx, mut events) =
            transport::json_channel(transport::QUEUE_ITEMS, transport::QUEUE_BYTES);
        let (up, ready) = tokio::sync::oneshot::channel();
        let follow = follow_events(
            self.http.clone(),
            conn.clone(),
            session.clone(),
            events_tx,
            up,
        );
        let mut guard = TurnGuard {
            owner: self,
            session: session.clone(),
            events: tokio::spawn(follow),
            serving: Some(serving),
            start: &report.start,
            terminal: false,
        };
        // Progress is best effort: the turn goes on without the stream after a while.
        let _ = tokio::time::timeout(Duration::from_secs(5), ready).await;
        let first = json!({"id":message,"text":prompt});
        let live = Live {
            turn: message.clone(),
            conn: conn.clone(),
            sent: vec![message.clone()],
            last_post_ms: now_ms(),
            open: true,
        };
        self.live
            .lock()
            .expect("live")
            .insert(session.clone(), live);
        if *cancel.borrow() {
            return Err(stopped(native));
        }
        report.enter(ProviderStage::TurnStart);
        report.set_start(manager::StartEvidence::Unknown);
        match self.send(&conn, &session, &first).await {
            Sent::Taken => {}
            Sent::Refused(failure) => {
                report.set_start(manager::StartEvidence::NotStarted);
                return Err(failed(native, failure));
            }
            Sent::Unknown(detail) => match self.received(&conn, &session, &message).await {
                Ok(true) => {}
                Ok(false) | Err(_) => return Err(unknown(native, &detail)),
            },
        }
        report.set_start(manager::StartEvidence::Started);
        self.touch(&session);
        report.enter(ProviderStage::Record);
        if let Err(e) = context
            .record_native_session(&session, Some(&message))
            .await
        {
            let kind = if self.stop_run(&conn, &session, &message).await {
                guard.terminal = true;
                ManagerFailure::Failed
            } else {
                ManagerFailure::Unknown
            };
            return Err(error(
                kind,
                native,
                own(&format!("record the opencode turn: {e}")),
            ));
        }
        report.enter(ProviderStage::Run);
        let mut seen = Seen::default();
        let mut ticks = tokio::time::interval(TICK);
        let mut streaming = true;
        let mut reported_start = false;
        let mut settled_since = None;
        let messages = loop {
            let mut native_start_event = false;
            let mut terminal_event = false;
            let check = tokio::select! {
                biased;
                _ = agent::wait_for_cancel(&mut cancel) => {
                    report.enter(ProviderStage::Interrupt);
                    let last = self.close(&session);
                    break if self.stop_run(&conn, &session, &last).await {
                        guard.terminal = true;
                        Err(error(ManagerFailure::Cancelled, native, own("opencode run stopped")))
                    } else {
                        Err(unknown(native, "opencode did not confirm the stop"))
                    };
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let last = self.close(&session);
                    let kind = if self.stop_run(&conn, &session, &last).await {
                        guard.terminal = true;
                        ManagerFailure::Failed
                    } else {
                        ManagerFailure::Unknown
                    };
                    break Err(error(kind, native, ExecFailure::new(FailureKind::TimedOut, "opencode management timed out")));
                }
                event = events.recv(), if streaming => match event {
                    Some(event) => {
                        let event = report.redact_progress(event);
                        native_start_event = event["type"] == "session.step.started"
                            && event["data"]["assistantMessageID"].is_string();
                        if let Some(update) = seen.apply(&event)
                            && let Err(e) = transport::deliver(progress(update), &mut cancel, deadline).await
                        {
                            // Not knowing what was shown, the run must not go on unseen.
                            let last = self.close(&session);
                            guard.terminal = self.stop_run(&conn, &session, &last).await;
                            break Err(unknown(native, &e.to_string()));
                        }
                        terminal_event = matches!(
                            event["type"].as_str(),
                            Some(
                                "session.idle"
                                    | "session.execution.succeeded"
                                    | "session.execution.failed"
                                    | "session.execution.interrupted"
                            )
                        );
                        terminal_event
                    }
                    None => {
                        if let Some(error) = events.failure() {
                            tracing::warn!(%error, "opencode progress unavailable; reconciling native run");
                        }
                        streaming = false;
                        // Reconcile immediately through the independent HTTP path.
                        true
                    }
                },
                _ = ticks.tick() => true,
            };
            if !check && (!native_start_event || reported_start) {
                continue;
            }
            let running = tokio::select! {
                biased;
                _ = agent::wait_for_cancel(&mut cancel) => continue,
                _ = tokio::time::sleep_until(deadline) => continue,
                running = self.running() => running,
            };
            if running.is_none_or(|now| now.started_ms != conn.started_ms) {
                guard.terminal = true;
                self.close(&session);
                let lost = ExecFailure::new(
                    FailureKind::Lost,
                    "the opencode serve stopped during the run",
                );
                break Err(failed(native, lost));
            }
            let errored = seen.error.is_some();
            let settled = if check {
                self.settled(&conn, &session, errored).await.ok().flatten()
            } else {
                None
            };
            if !reported_start {
                let native_started = native_start_event
                    || match &settled {
                        Some(messages) => chain(messages, &message).reply.is_some(),
                        None => self
                            .tail(&conn, &session, &message)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|messages| chain(&messages, &message).reply.is_some()),
                    };
                if native_started {
                    if let Err(error) = context.notify_started(&message).await {
                        let last = self.close(&session);
                        guard.terminal = self.stop_run(&conn, &session, &last).await;
                        break Err(unknown(
                            native,
                            &format!("record the opencode native start: {error}"),
                        ));
                    }
                    reported_start = true;
                }
            }
            if let Some(messages) = settled {
                let observed = settled_since.get_or_insert_with(tokio::time::Instant::now);
                // A polled end can arrive before the stream's progress and terminal frames.
                if streaming && !terminal_event && observed.elapsed() < TICK {
                    continue;
                }
                guard.terminal = true;
                break Ok(messages);
            } else if check {
                settled_since = None;
            }
        }?;
        let sent = self.posted(&session).0;
        let chains: Vec<Chain> = sent.iter().map(|id| chain(&messages, id)).collect();
        // The run ends with the last message that shows.
        let Some(last) = chains.iter().rev().find(|chain| chain.visible) else {
            return Err(match seen.error.take() {
                Some(failure) => failed(native, failure),
                None => unknown(native, "opencode never showed the message it was sent"),
            });
        };
        if let Some(failure) = seen.error.take() {
            return Err(failed(native, failure));
        }
        let reply = match &last.reply {
            None => {
                let failure = own(
                    "opencode ended the run without an answer; check that the model exists and its provider is signed in",
                );
                return Err(failed(native, failure));
            }
            Some(reply) if reply["error"]["type"] == "aborted" => {
                return Err(report.interrupted(&cancel, native));
            }
            Some(reply) if !reply["error"].is_null() => {
                return Err(failed(native, failure_of(&reply["error"])));
            }
            Some(reply) => reply,
        };
        let text = chains
            .iter()
            .map(|chain| chain.text.as_str())
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let output = report.redact_text(text);
        let output = crate::scheduler::prefix(&output, MAX_OUTPUT).to_owned();
        // An empty model is opencode's choice, which the turn records.
        let model = format!(
            "{}/{}",
            reply["model"]["providerID"].as_str().unwrap_or("?"),
            reply["model"]["id"].as_str().unwrap_or("?")
        );
        tracing::info!(event = "agent.turn.model", session_id = %session, %model, "opencode answered");
        Ok(AgentResult {
            session_id: Some(session),
            output,
            usage: Some(json!({"model":model})),
        })
    }
}

/// Forwards the serve's events of `session` until the stream ends or the turn goes; `up` fires
/// with the first event, `server.connected`.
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

fn session_of(event: &Value) -> Option<&str> {
    event["data"]["sessionID"].as_str()
}

/// What the event stream showed of a turn: its answers as neutral progress, and the first error
/// opencode reported.
#[derive(Default)]
struct Seen {
    tools: HashMap<String, &'static str>,
    tool_names: HashMap<String, &'static str>,
    error: Option<ExecFailure>,
}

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

fn tool_name(tool: &str) -> &'static str {
    match tool {
        "bash" => "command",
        "edit" | "write" | "patch" | "multiedit" | "apply_patch" => "file change",
        "webfetch" | "websearch" => "web search",
        _ => "tool",
    }
}

/// One message we sent and what answered it.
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

fn steer_message(message_id: &str) -> String {
    hashed("msg_", &format!("vibeface-steer:{message_id}"), 24)
}

/// An image of a work as opencode takes it: an existing local file.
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
            let id = work.work_id.as_str();
            let reject = |failure: ExecFailure| -> Result<bool> { Err(failure.into()) };
            let mut files = Vec::new();
            for image in args["images"].as_array().into_iter().flatten() {
                match image_part(image) {
                    Ok(file) => files.push(file),
                    Err(failure) => return reject(failure),
                }
            }
            // ponytail: opencode takes no effort per message; a model variant would carry it.
            let model = match parse_model(work.execution_model().unwrap_or_default()) {
                Ok(model) => model,
                Err(failure) => return reject(failure),
            };
            let expected = self.launch.lock().expect("launch").current.clone();
            let (conn, serving) = match self.conn_for(Some(expected)).await {
                Ok(conn) => conn,
                Err(error) => return reject(launch_failure(&error)),
            };
            let (session, model_change) = match thread {
                Some(session) => match self.session(&conn, session).await? {
                    Some(found) => {
                        let change = model
                            .as_ref()
                            .filter(|selected| &found["model"] != *selected)
                            .cloned();
                        (session.to_owned(), change)
                    }
                    None => {
                        let failure = ExecFailure::new(
                            FailureKind::Rejected,
                            format!("opencode has no session {session}"),
                        );
                        return reject(failure);
                    }
                },
                None => {
                    let cwd = Path::new(&work.cwd);
                    if !(cwd.is_absolute() && cwd.is_dir()) {
                        let failure = ExecFailure::new(
                            FailureKind::Rejected,
                            "the work directory must be an existing absolute path",
                        );
                        return reject(failure);
                    }
                    match self.create(&conn, &work.cwd, model.as_ref()).await {
                        Ok(session) => (session, None),
                        Err(failure) => return reject(failure),
                    }
                }
            };
            // A pinned session is already Starting at admission. Only a durable native
            // reservation makes that unfinished start a possible session writer.
            let _claim = match thread {
                Some(_) => {
                    let claim = Claim::take(&self.starting, &session);
                    let holder = {
                        let session = session.to_owned();
                        let work_id = id.to_owned();
                        node.store
                            .call("opencode.work_records_on_thread", move |store| {
                                for run in store.work_records_on_thread(&session)? {
                                    if run.work_id == work_id || run.state.finished() {
                                        continue;
                                    }
                                    if matches!(run.state, WorkState::Starting { .. })
                                        && !store.work_native_submission_reserved(&run.work_id)?
                                    {
                                        continue;
                                    }
                                    return Ok(Some(run));
                                }
                                Ok(None)
                            })
                            .await
                    }?;
                    let busy = match (&claim, &holder) {
                        (None, _) => {
                            Some("opencode is starting another work in this session".to_owned())
                        }
                        (_, Some(run)) => Some(format!(
                            "work {} still holds this opencode session ({}); it ends when that work finishes or the user settles it",
                            run.work_id,
                            run.state.name()
                        )),
                        _ if !self.inbox(&conn, &session).await?.is_empty() => {
                            Some("opencode still has pending input in this session".to_owned())
                        }
                        _ if self.busy(&conn, &session).await? => {
                            Some("opencode still runs a turn in this session".to_owned())
                        }
                        _ => None,
                    };
                    if let Some(busy) = busy {
                        return reject(ExecFailure::new(FailureKind::WriterBusy, busy));
                    }
                    claim
                }
                None => None,
            };
            // Journaled before the send: a restart reads the run back by the work's message.
            let signal = Signal::ThreadCreated(session.clone());
            let record = node.signal_work(network, id, signal).await?;
            if record.state
                != (WorkState::Starting {
                    thread: Some(session.clone()),
                })
            {
                return Ok(false);
            }
            if let Some(model) = model_change {
                self.switch_model(&conn, &session, &model).await?;
            }
            let message = work_message(id);
            // The session's Shell environment is replaced for each work, so it carries this
            // work's own access and nothing of the work before it.
            let access = node.work_launch(id);
            let mut body = json!({"id":message,"text":match &access {
                Some(access) => access.prompt(&work.prompt),
                None => work.prompt.clone(),
            }});
            if !files.is_empty() {
                body["files"] = json!(files);
            }
            let tool_env = access.map(|access| access.env).unwrap_or_default();
            if let Err(error) = self.environment(&conn, &session, &tool_env).await {
                return reject(ExecFailure::new(
                    FailureKind::Transport,
                    format!("opencode: {error:#}"),
                ));
            }
            match self.send(&conn, &session, &body).await {
                Sent::Taken => {
                    let epoch = conn.started_ms as u64;
                    let signal = Signal::TurnStarted {
                        turn_id: message,
                        epoch,
                    };
                    // The work runs now; its follower reads the turn back.
                    if let Err(error) = node.signal_work(network, id, signal).await {
                        tracing::warn!(event = "opencode.work_update_pending", %error, work_id = id, "the opencode work waits for its probe");
                    }
                }
                Sent::Refused(failure) => return reject(failure),
                Sent::Unknown(detail) => {
                    tracing::warn!(
                        event = "opencode.send_unknown",
                        work_id = id,
                        detail,
                        "unknown whether opencode took the work"
                    );
                }
            }
            let follower = follow(Arc::downgrade(node), network.to_owned(), id.to_owned());
            let owner = node.opencode.clone();
            let held_work = id.to_owned();
            let runtime = Arc::downgrade(node);
            tokio::spawn(async move {
                follower.await;
                let Some(node) = runtime.upgrade() else {
                    return;
                };
                let finished = {
                    let held_work = held_work.clone();
                    node.store
                        .call("opencode.held_work_finished", move |store| {
                            store.work_record(&held_work)
                        })
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|record| record.state.finished())
                };
                if !finished {
                    owner
                        .unresolved_uses
                        .lock()
                        .expect("unresolved uses")
                        .insert(format!("work:{held_work}"), serving);
                }
            });
            Ok(false)
        })
    }

    fn probe<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<Probe>> {
        Box::pin(async move {
            let id = work_message(&work.work_id);
            if self
                .cancelled_inputs
                .lock()
                .expect("cancelled inputs")
                .contains(&id)
            {
                return Ok(Probe::Terminal {
                    turn_id: id,
                    status: TurnStatus::Interrupted,
                    text: String::new(),
                    error: None,
                });
            }
            let session = work.state.thread().context("the work has no session")?;
            self.probe_native(session, &id, true).await
        })
    }

    fn interrupt<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let session = work.state.thread().context("the work has no session")?;
            let (conn, _serving) = self.conn().await?;
            (self.session(&conn, session).await?).context("opencode no longer has the session")?;
            let id = work_message(&work.work_id);
            if self.cancel_inbox_message(&conn, session, &id).await? {
                self.cancelled_inputs
                    .lock()
                    .expect("cancelled inputs")
                    .insert(id);
                return Ok(());
            }
            let (status, body) = self.abort(&conn, session).await?;
            ensure!(
                (200..300).contains(&status),
                "opencode refused the stop ({status}): {body}"
            );
            Ok(())
        })
    }

    fn send_turn<'a>(
        &'a self,
        into: &'a SteerTarget,
        message_id: &'a str,
        input: &'a SteerInput,
    ) -> BoxFuture<'a, SteerAck> {
        Box::pin(async move {
            let id = steer_message(message_id);
            let joined = {
                let mut live = self.live.lock().expect("live");
                (live.get_mut(&into.thread_id))
                    .filter(|turn| turn.open && turn.turn == into.turn_id)
                    .map(|turn| {
                        turn.sent.push(id.clone());
                        turn.last_post_ms = now_ms();
                        turn.conn.clone()
                    })
            };
            let Some(conn) = joined else {
                return SteerAck::Refused("the reply already ended".into());
            };
            let mut body = json!({"id":id,"text":input.message(message_id)});
            if !input.files.is_empty() {
                let mut files = Vec::new();
                for file in &input.files {
                    let Ok(uri) = reqwest::Url::from_file_path(&file.local_path) else {
                        if let Some(turn) = self.live.lock().expect("live").get_mut(&into.thread_id)
                        {
                            turn.sent.retain(|sent| *sent != id);
                        }
                        return SteerAck::Refused(
                            "an attachment has no absolute file reference".into(),
                        );
                    };
                    files.push(json!({"uri":uri.as_str(),"name":file.attachment.name}));
                }
                body["files"] = json!(files);
            }
            body["delivery"] = json!("steer");
            match self.send(&conn, &into.thread_id, &body).await {
                Sent::Taken => {
                    self.touch(&into.thread_id);
                    SteerAck::Accepted { turn_id: Some(id) }
                }
                Sent::Refused(failure) => {
                    if let Some(turn) = self.live.lock().expect("live").get_mut(&into.thread_id) {
                        turn.sent.retain(|sent| *sent != id);
                    }
                    SteerAck::Refused(failure.detail)
                }
                Sent::Unknown(_) => SteerAck::Unknown,
            }
        })
    }

    fn read_back<'a>(
        &'a self,
        into: &'a SteerTarget,
        message_id: &'a str,
    ) -> BoxFuture<'a, Option<SteerTrace>> {
        Box::pin(async move {
            let id = steer_message(message_id);
            let (conn, _serving) = self.conn().await.ok()?;
            if self.session(&conn, &into.thread_id).await.ok()?.is_none() {
                return Some(SteerTrace::TargetUnseen);
            }
            let messages = self.tail(&conn, &into.thread_id, &id).await.ok()?;
            let busy = self.busy(&conn, &into.thread_id).await.ok()?;
            let Some(messages) = messages else {
                let queued = self
                    .inbox(&conn, &into.thread_id)
                    .await
                    .ok()?
                    .iter()
                    .any(|message| message["id"] == id);
                return Some(if busy || queued {
                    SteerTrace::Pending
                } else {
                    SteerTrace::NotArrived
                });
            };
            let chain = chain(&messages, &id);
            let turn_id = id;
            if chain.terminal() {
                return Some(SteerTrace::Ended {
                    turn_id,
                    outcome: if chain
                        .reply
                        .as_ref()
                        .is_some_and(|reply| reply["error"].is_null())
                    {
                        SteerOutcome::Answered
                    } else {
                        SteerOutcome::Unfinished
                    },
                });
            }
            Some(if busy {
                SteerTrace::Received { turn_id }
            } else {
                SteerTrace::Ended {
                    turn_id,
                    outcome: SteerOutcome::Unfinished,
                }
            })
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::manager::{Sdk, TurnBinding, run_manager};
    use crate::runtime::test_support::{join_network, open_node, provider_work};
    use axum::extract::{Path as UrlPath, Query, Request, State};
    use axum::http::{StatusCode, header};
    use axum::response::sse::{Event, Sse};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::Engine as _;
    use tokio::sync::watch;

    type Turns = Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-opencode")
    }

    #[derive(Default)]
    struct Fake {
        /// A new password is a new serve: the runs of the one before died with it.
        password: String,
        sessions: BTreeMap<String, FakeSession>,
        /// Every message sent: its session, body and the tool environment its shells get.
        prompts: Vec<Value>,
        aborts: usize,
        held: BTreeMap<String, String>,
        peak_active: usize,
        interrupted: Vec<String>,
        environment_failure: bool,
        unavailable: bool,
        ids: usize,
    }

    #[derive(Default)]
    struct FakeSession {
        directory: String,
        /// The session's own permission rules.
        permission: Value,
        model: Value,
        environment: Value,
        /// The `vibeface` instruction entry and how many times it was put.
        instructions: Value,
        instruction_puts: usize,
        busy: bool,
        messages: Vec<Value>,
        inbox: Vec<Value>,
    }

    impl Fake {
        fn id(&mut self, prefix: &str) -> String {
            self.ids += 1;
            format!("{prefix}_{}", self.ids)
        }

        fn messages(&mut self, session: &str) -> &mut Vec<Value> {
            &mut self.sessions.get_mut(session).expect("session").messages
        }
    }

    #[derive(Clone)]
    struct Api {
        /// Where the fixture records how the serve was started.
        dir: PathBuf,
        fake: Arc<std::sync::Mutex<Fake>>,
        events: tokio::sync::broadcast::Sender<Value>,
    }

    impl Api {
        fn emit(&self, event: Value) {
            let _ = self.events.send(event);
        }

        fn event(&self, event_type: &str, data: Value) -> Value {
            json!({"id":format!("evt_{}", uuid::Uuid::new_v4().simple()),"created":now_ms(),
                "type":event_type,"data":data})
        }

        fn begin(&self, fake: &mut Fake, session: &str) -> String {
            let id = fake.id("msg");
            let model = fake.sessions[session].model.clone();
            let info = json!({"id":id,"type":"assistant","agent":"build",
                "model":model,"time":{"created":now_ms()},"content":[]});
            self.emit(self.event(
                "session.step.started",
                json!({"sessionID":session,
                "assistantMessageID":id,"agent":"build","model":{"providerID":"fake","id":"m"}}),
            ));
            fake.messages(session).push(info);
            id
        }

        fn finish(&self, fake: &mut Fake, session: &str, id: &str, text: &str) {
            let call = fake.id("call");
            let at = now_ms();
            self.emit(self.event(
                "session.tool.input.started",
                json!({"sessionID":session,
                "assistantMessageID":id,"id":call,"name":"bash"}),
            ));
            self.emit(self.event(
                "session.tool.called",
                json!({"sessionID":session,
                "assistantMessageID":id,"id":call,"input":{},"executed":true}),
            ));
            self.emit(self.event(
                "session.tool.success",
                json!({"sessionID":session,
                "assistantMessageID":id,"id":call,"content":[{"type":"text","text":"done"}],"metadata":{},"executed":true}),
            ));
            self.emit(self.event(
                "session.text.started",
                json!({"sessionID":session,
                "assistantMessageID":id,"ordinal":0}),
            ));
            self.emit(self.event(
                "session.text.delta",
                json!({"sessionID":session,
                "assistantMessageID":id,"ordinal":0,"delta":text}),
            ));
            self.emit(self.event(
                "session.text.ended",
                json!({"sessionID":session,
                "assistantMessageID":id,"ordinal":0,"text":text}),
            ));
            let tool = json!({"type":"tool","id":call,"name":"bash","executed":true,
                "state":{"status":"completed","input":{},"metadata":{},"content":[{"type":"text","text":"done"}]},
                "time":{"created":at,"ran":at,"completed":now_ms()}});
            let part = json!({"type":"text","text":text});
            let reply = (fake.messages(session).iter_mut())
                .find(|message| message["id"] == id)
                .expect("reply");
            reply["time"]["completed"] = json!(now_ms());
            reply["finish"] = json!("stop");
            reply["content"] = json!([tool, part]);
            self.emit(self.event(
                "session.step.ended",
                json!({"sessionID":session,
                "assistantMessageID":id,"finish":"stop"}),
            ));
        }

        fn idle(&self, fake: &mut Fake, session: &str) {
            fake.sessions.get_mut(session).expect("session").busy = false;
            self.emit(self.event("session.execution.succeeded", json!({"sessionID":session})));
            self.emit(self.event("session.idle", json!({"sessionID":session})));
        }
    }

    /// Every request carries the serve's password as opencode's basic auth.
    async fn auth(
        State(api): State<Api>,
        request: Request,
        next: axum::middleware::Next,
    ) -> Response {
        let unavailable = api.fake.lock().unwrap().unavailable;
        if unavailable {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let password = std::fs::read_to_string(api.dir.join("password")).unwrap_or_default();
        let expected =
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"));
        let given =
            (request.headers().get(header::AUTHORIZATION)).and_then(|value| value.to_str().ok());
        if password.is_empty() || given != Some(format!("Basic {expected}").as_str()) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        {
            let mut fake = api.fake.lock().unwrap();
            if fake.password != password {
                fake.password = password;
                fake.held.clear();
                fake.sessions
                    .values_mut()
                    .for_each(|session| session.busy = false);
            }
        }
        next.run(request).await
    }

    fn missing() -> Response {
        let body =
            json!({"_tag":"SessionNotFoundError","sessionID":"ses_missing","message":"not found"});
        (StatusCode::NOT_FOUND, Json(body)).into_response()
    }

    async fn create(State(api): State<Api>, Json(body): Json<Value>) -> Json<Value> {
        let directory = body["location"]["directory"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut fake = api.fake.lock().unwrap();
        let id = format!("ses_fake{}", fake.sessions.len() + 1);
        let session = FakeSession {
            directory,
            permission: body["permissions"].clone(),
            model: body["model"].clone(),
            ..Default::default()
        };
        let created = json!({"id":id,"projectID":"project_fake","cost":0,
            "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},
            "time":{"created":now_ms(),"updated":now_ms()},"agent":"build",
            "model":session.model,"permissions":session.permission,
            "location":{"directory":session.directory}});
        fake.sessions.insert(id, session);
        Json(json!({"data":created}))
    }

    async fn active(State(api): State<Api>) -> Json<Value> {
        let fake = api.fake.lock().unwrap();
        let busy = (fake.sessions.iter())
            .filter(|(_, session)| session.busy)
            .map(|(id, _)| (id.clone(), json!({"type":"running"})));
        Json(json!({"data":Value::Object(busy.collect())}))
    }

    async fn session(State(api): State<Api>, UrlPath(id): UrlPath<String>) -> Response {
        let fake = api.fake.lock().unwrap();
        match fake.sessions.get(&id) {
            Some(found) => Json(json!({"data":{"id":id,"projectID":"project_fake","cost":0,
                    "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},
                    "time":{"created":0,"updated":0},"model":found.model,
                    "location":{"directory":found.directory}}}))
            .into_response(),
            None => missing(),
        }
    }

    async fn messages(
        State(api): State<Api>,
        UrlPath(id): UrlPath<String>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Response {
        let fake = api.fake.lock().unwrap();
        let Some(found) = fake.sessions.get(&id) else {
            return missing();
        };
        let limit = (query.get("limit"))
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(usize::MAX);
        let mut messages = found.messages.clone();
        if query.get("order").is_some_and(|order| order == "desc") {
            messages.reverse();
        }
        messages.truncate(limit);
        Json(json!({"data":messages,"cursor":{}})).into_response()
    }

    async fn message(
        State(api): State<Api>,
        UrlPath((id, message)): UrlPath<(String, String)>,
    ) -> Response {
        let fake = api.fake.lock().unwrap();
        let found = (fake.sessions.get(&id))
            .and_then(|session| (session.messages.iter()).find(|m| m["id"] == message.as_str()));
        found.map_or_else(missing, |found| Json(json!({"data":found})).into_response())
    }

    async fn inbox(State(api): State<Api>, UrlPath(id): UrlPath<String>) -> Response {
        let fake = api.fake.lock().unwrap();
        let Some(session) = fake.sessions.get(&id) else {
            return missing();
        };
        Json(json!({"data":session.inbox})).into_response()
    }

    async fn cancel_inbox(
        State(api): State<Api>,
        UrlPath((session, id)): UrlPath<(String, String)>,
    ) -> StatusCode {
        let mut fake = api.fake.lock().unwrap();
        let Some(session) = fake.sessions.get_mut(&session) else {
            return StatusCode::NOT_FOUND;
        };
        session.inbox.retain(|item| item["id"] != id);
        StatusCode::NO_CONTENT
    }

    async fn switch_model(
        State(api): State<Api>,
        UrlPath(id): UrlPath<String>,
        Json(body): Json<Value>,
    ) -> StatusCode {
        let mut fake = api.fake.lock().unwrap();
        let Some(session) = fake.sessions.get_mut(&id) else {
            return StatusCode::NOT_FOUND;
        };
        session.model = body["model"].clone();
        StatusCode::NO_CONTENT
    }

    async fn environment(
        State(api): State<Api>,
        UrlPath(id): UrlPath<String>,
        Json(body): Json<Value>,
    ) -> StatusCode {
        let mut fake = api.fake.lock().unwrap();
        if fake.environment_failure {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        let Some(session) = fake.sessions.get_mut(&id) else {
            return StatusCode::NOT_FOUND;
        };
        session.environment = body["variables"].clone();
        StatusCode::NO_CONTENT
    }

    async fn instruct(
        State(api): State<Api>,
        UrlPath(id): UrlPath<String>,
        Json(body): Json<Value>,
    ) -> StatusCode {
        let mut fake = api.fake.lock().unwrap();
        let Some(session) = fake.sessions.get_mut(&id) else {
            return StatusCode::NOT_FOUND;
        };
        session.instructions = body["value"].clone();
        session.instruction_puts += 1;
        StatusCode::NO_CONTENT
    }

    async fn prompt(
        State(api): State<Api>,
        UrlPath(session): UrlPath<String>,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let id = body["id"].as_str().unwrap_or_default().to_owned();
        let text = body["text"].as_str().unwrap_or_default().to_owned();
        let mut fake = api.fake.lock().unwrap();
        let (env, instructions, puts) = fake
            .sessions
            .get(&session)
            .map(|session| {
                (
                    session.environment.clone(),
                    session.instructions.clone(),
                    session.instruction_puts,
                )
            })
            .unwrap_or_default();
        fake.prompts
            .push(json!({"session":session,"body":body,"env":env,
            "instructions":instructions,"instruction_puts":puts}));
        let Some(found) = fake.sessions.get_mut(&session) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"_tag":"SessionNotFoundError","message":"not found"})),
            );
        };
        found
            .messages
            .push(json!({"id":id,"type":"user","time":{"created":now_ms()},"text":text}));
        found.inbox.retain(|item| item["id"] != id);
        found.busy = true;
        let active = fake
            .sessions
            .values()
            .filter(|session| session.busy)
            .count();
        fake.peak_active = fake.peak_active.max(active);
        if text == "INBOX" {
            let accepted = json!({"id":id,"sessionID":session,"time":{"created":now_ms()},
                "type":"user","payload":{"text":text},"delivery":"queue"});
            let session = fake.sessions.get_mut(&session).unwrap();
            session.messages.retain(|message| message["id"] != id);
            session.inbox.push(accepted.clone());
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"_tag":"UnknownError","message":"accepted then lost response"})),
            );
        }
        if text == "HOLD" {
            let reply = api.begin(&mut fake, &session);
            fake.held.insert(session.clone(), reply);
            return (
                StatusCode::OK,
                Json(json!({"data":{"id":id,"sessionID":session,
                "time":{"created":now_ms()},"type":"user","payload":{"text":text},"delivery":"steer"}})),
            );
        }
        let accepted = json!({"id":id,"sessionID":session,"time":{"created":now_ms()},
            "type":"user","payload":{"text":text},"delivery":"steer"});
        fake.sessions
            .get_mut(&session)
            .unwrap()
            .inbox
            .push(accepted.clone());
        drop(fake);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut fake = api.fake.lock().unwrap();
            let queued = &mut fake.sessions.get_mut(&session).unwrap().inbox;
            if !queued.iter().any(|input| input["id"] == id) {
                api.idle(&mut fake, &session);
                return;
            }
            queued.retain(|input| input["id"] != id);
            if let Some(held) = fake.held.remove(&session) {
                api.finish(&mut fake, &session, &held, "first");
            }
            let reply = api.begin(&mut fake, &session);
            if text == "FAIL" {
                let error = json!({"type":"provider.auth","message":"fixture denied","status":401});
                let message = fake
                    .messages(&session)
                    .iter_mut()
                    .find(|message| message["id"] == reply)
                    .unwrap();
                message["time"]["completed"] = json!(now_ms());
                message["error"] = error.clone();
                fake.sessions.get_mut(&session).unwrap().busy = false;
                api.emit(api.event(
                    "session.execution.failed",
                    json!({"sessionID":session,"error":error}),
                ));
                return;
            }
            api.finish(&mut fake, &session, &reply, &format!("re:{text}"));
            api.idle(&mut fake, &session);
        });
        (StatusCode::OK, Json(json!({"data":accepted})))
    }

    async fn abort(State(api): State<Api>, UrlPath(session): UrlPath<String>) -> Json<Value> {
        let mut fake = api.fake.lock().unwrap();
        fake.aborts += 1;
        fake.interrupted.push(session.clone());
        if let Some(held) = fake.held.remove(&session) {
            let reply = (fake.messages(&session).iter_mut())
                .find(|message| message["id"] == held.as_str())
                .expect("reply");
            reply["error"] = json!({"type":"aborted","message":"The operation was aborted."});
            reply["time"]["completed"] = json!(now_ms());
            api.emit(api.event(
                "session.execution.interrupted",
                json!({"sessionID":session,"reason":"user"}),
            ));
        }
        if fake.sessions.contains_key(&session) {
            api.idle(&mut fake, &session);
        }
        Json(json!({"interrupted":true}))
    }

    async fn events(
        State(api): State<Api>,
    ) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
        let connected = json!({"id":"evt_connected","type":"server.connected","data":{}});
        let start = (Some(connected), api.events.subscribe());
        Sse::new(futures_util::stream::unfold(
            start,
            |(first, mut events)| async move {
                let event = match first {
                    Some(event) => event,
                    None => events.recv().await.ok()?,
                };
                Some((Ok(Event::default().data(event.to_string())), (None, events)))
            },
        ))
    }

    /// A scratch directory and the fake API the fixture names as its serve's address.
    struct Place {
        dir: PathBuf,
        port: u16,
        fake: Arc<std::sync::Mutex<Fake>>,
        api: tokio::task::JoinHandle<()>,
    }

    impl Place {
        async fn new() -> Result<Self> {
            let dir =
                std::env::temp_dir().join(format!("vibeface-opencode-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("work"))?;
            std::fs::create_dir_all(dir.join("fixture-state"))?;
            let dir = dir.canonicalize()?;
            let fake = Arc::<std::sync::Mutex<Fake>>::default();
            let api = Api {
                dir: dir.join("fixture-state"),
                fake: fake.clone(),
                events: tokio::sync::broadcast::channel(1024).0,
            };
            let app = Router::new()
                .route("/api/session", post(create))
                .route("/api/session/active", get(active))
                .route("/api/session/{id}", get(session))
                .route("/api/session/{id}/message", get(messages))
                .route("/api/session/{id}/message/{message}", get(message))
                .route("/api/session/{id}/inbox", get(inbox))
                .route(
                    "/api/session/{id}/inbox/{input}",
                    axum::routing::delete(cancel_inbox),
                )
                .route("/api/session/{id}/model", post(switch_model))
                .route(
                    "/api/session/{id}/environment",
                    axum::routing::put(environment),
                )
                .route(
                    "/api/experimental/session/{id}/instructions/entries/vibeface",
                    axum::routing::put(instruct),
                )
                .route("/api/session/{id}/prompt", post(prompt))
                .route("/api/session/{id}/interrupt", post(abort))
                .route("/api/event", get(events))
                .layer(axum::middleware::from_fn_with_state(api.clone(), auth))
                .with_state(api);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let port = listener.local_addr()?.port();
            let api = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Ok(Self {
                dir,
                port,
                fake,
                api,
            })
        }

        /// The fixture's variables: where it records and where the fake API listens.
        fn env(&self) -> BTreeMap<String, String> {
            BTreeMap::from([
                (
                    "FAKE_OPENCODE_DIR".into(),
                    self.dir.join("fixture-state").display().to_string(),
                ),
                ("FAKE_OPENCODE_PORT".into(), self.port.to_string()),
                ("FAKE_API_KEY".into(), "fixture-key".into()),
                ("DATABASE_URL".into(), "postgres://fixture-private".into()),
                ("GH_PAT".into(), "fixture-pat".into()),
                ("NODE_PRIVATE_VALUE".into(), "fixture-node-private".into()),
            ])
        }

        fn opencode(&self) -> Result<Arc<Opencode>> {
            let server = Opencode::open(&self.dir.join("node"), fixture(), self.env())?;
            Ok(Arc::new(server))
        }

        fn prompts(&self) -> Vec<Value> {
            self.fake.lock().unwrap().prompts.clone()
        }

        /// What the fixture recorded of the serves it stood in for.
        fn recorded(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.join("fixture-state").join(name)).unwrap_or_default()
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            self.api.abort();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn bot(place: &Place, server: &Arc<Opencode>, client: &str, turns: &Turns) -> ManagerConfig {
        let turns = turns.clone();
        let launch = server.launch.lock().expect("launch").current.clone();
        let lease = Arc::new(
            server
                .lease(&launch.bin, &launch.env)
                .expect("fixture launch"),
        );
        ManagerConfig {
            sdk: Sdk::Opencode {
                server: server.clone(),
                bin: launch.bin,
                launch: Some(lease),
            },
            workspace: place.dir.join("work"),
            model: "fake/m".into(),
            reasoning_effort: None,
            timeout_secs: 30,
            custom_tools: BTreeMap::new(),
            tool_cli: None,
            instructions: "Answer briefly.".into(),
            tool_env: BTreeMap::from([("VIBEFACE_NODE_URL".into(), "http://127.0.0.1:9".into())]),
            tool_token: Some("tool-token-fixture".into()),
            provider_env: launch.env,
            process_started: None,
            restricted: false,
            turn_binding: Some(TurnBinding {
                client_id: client.into(),
                started: None,
                record: Arc::new(move |session, turn| {
                    turns.lock().unwrap().push((session, turn));
                    Box::pin(async { anyhow::Ok(()) })
                }),
                fresh_prompt: None,
            }),
        }
    }

    /// One bot turn: its result, the session saved with how many messages opencode had been
    /// sent by then, and the progress shown.
    async fn turn(
        place: &Place,
        config: &ManagerConfig,
        prompt: &str,
        previous: Option<&str>,
        cancel: watch::Receiver<bool>,
    ) -> (Result<AgentResult>, Option<(String, usize)>, Vec<Value>) {
        let saved = std::sync::Mutex::new(None);
        let shown = std::sync::Mutex::new(Vec::new());
        let result = run_manager(
            config,
            prompt,
            previous,
            |session| {
                *saved.lock().unwrap() = Some((session, place.prompts().len()));
                async { anyhow::Ok(()) }
            },
            cancel,
            |update| {
                shown.lock().unwrap().push(update);
                async { anyhow::Ok(()) }
            },
        )
        .await;
        let (saved, shown) = (saved.into_inner().unwrap(), shown.into_inner().unwrap());
        (result, saved, shown)
    }

    /// The session and message of the bot turn once opencode took it.
    async fn started(turns: &Turns) -> (String, String) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some((session, Some(turn))) = turns.lock().unwrap().last().cloned() {
                    return (session, turn);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the turn was recorded")
    }

    fn spec(target: &str, place: &Place, prompt: &str) -> WorkSpec {
        WorkSpec {
            model: Some("fake/m".into()),
            resolved: crate::model::ResolvedModel {
                provider: Provider::Opencode,
                model: Some("fake/m".into()),
            },
            ..provider_work(Provider::Opencode, target, &place.dir.join("work"), prompt)
        }
    }

    /// A Node in a network of its own whose opencode is the fixture, and that network.
    async fn node(place: &Place) -> Result<(Arc<Runtime>, String)> {
        let data = place.dir.join("node");
        let mut configuration =
            Config::local("127.0.0.1:0".parse()?, vec![place.dir.join("work")], false);
        configuration.providers.execution = [Provider::Opencode].into();
        configuration.bins.insert(Provider::Opencode, fixture());
        let mut env = crate::providers::ProviderEnv::default();
        let variables = place
            .env()
            .into_iter()
            .map(|(name, value)| (name, Some(value)));
        env.apply(Provider::Opencode, variables.collect())?;
        configuration.provider_env = env;
        let node = open_node(&data, &configuration).await?;
        let (admin, network) = join_network(&node).await?;
        super::super::claude::tests::conversation(&node, &admin, &network, "c", "m1").await?;
        Ok((node, network))
    }

    /// Registers the work `w-1` and has the Node start it on opencode.
    async fn dispatch(node: &Arc<Runtime>, network: &str, spec: &WorkSpec) -> Result<()> {
        let at = now_ms();
        {
            let identity = node.identity.to_owned();
            let network = network.to_owned();
            let spec = spec.clone();
            node.store
                .call("opencode.accept_work_fixture", move |store| {
                    store.accept_work_fixture(&identity, &network, spec, at)
                })
                .await
        }?;
        assert_eq!(
            {
                let network = network.to_owned();
                let conversation = spec.conversation.to_owned();
                node.store
                    .call("opencode.works", move |store| {
                        store.works(&network, &conversation)
                    })
                    .await
            }?
            .into_iter()
            .find(|work| work.work_id == spec.work_id)
            .context("accepted work")?
            .cwd,
            spec.cwd,
            "the admitted work retains its exact requested directory"
        );
        let args = json!({"model":"fake/m"});
        let opencode = node.opencode.clone();
        let sends = (node.start_work(opencode.as_ref(), network, spec, None, &args)).await?;
        ensure!(!sends, "the Node sends an opencode work itself");
        Ok(())
    }

    async fn until(node: &Runtime, done: impl Fn(&WorkState) -> bool) -> Result<WorkRecord> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let record = node
                .store
                .call("opencode.work_record", move |store| {
                    store.work_record("w-1")
                })
                .await?;
            let record = record.context("the work is recorded")?;
            if done(&record.state) {
                return Ok(record);
            }
            ensure!(
                Instant::now() < deadline,
                "the work stayed {:?}",
                record.state
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn two_nodes_keep_opencode_database_and_shell_paths_private() -> Result<()> {
        let place = Place::new().await?;
        let user = place.dir.join("user");
        std::fs::create_dir(&user)?;
        let mut servers = Vec::new();
        for name in ["node-a", "node-b"] {
            let data = place.dir.join(name);
            let mut env = place.env();
            for key in [
                "OPENCODE_DB",
                "OPENCODE_CONFIG_DIR",
                "XDG_DATA_HOME",
                "XDG_CONFIG_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
                "OPENCODE_CONFIG",
                "OPENCODE_CLI_CONFIG_CONTENT",
                "OPENCODE_TEST_HOME",
            ] {
                env.insert(key.into(), user.join(key).display().to_string());
            }
            let server = Arc::new(Opencode::open(&data, fixture(), env)?);
            let (conn, _used) = server.conn().await?;
            let session = server
                .create(&conn, place.dir.to_str().context("directory")?, None)
                .await?;
            server
                .environment(
                    &conn,
                    &session,
                    &BTreeMap::from([(
                        "OPENCODE_DB".into(),
                        user.join("tool.db").display().to_string(),
                    )]),
                )
                .await?;
            let expected = ProviderRoots::new(&data).env(Provider::Opencode);
            let recorded: Vec<Value> = place
                .recorded("roots.jsonl")
                .lines()
                .map(serde_json::from_str)
                .collect::<std::result::Result<_, _>>()?;
            let last = recorded.last().context("recorded launch")?;
            for (key, value) in &expected {
                assert_eq!(last[key], json!(value), "{key}");
            }
            assert_eq!(last["OPENCODE_CONFIG"], Value::Null);
            assert_eq!(last["OPENCODE_CLI_CONFIG_CONTENT"], Value::Null);
            assert_eq!(last["OPENCODE_TEST_HOME"], Value::Null);
            assert_eq!(last["fake_auth_present"], true);
            assert!(Path::new(&expected["OPENCODE_DB"]).is_file());
            let fake = place.fake.lock().unwrap();
            let environment = &fake.sessions[&session].environment;
            for (key, value) in &expected {
                assert_eq!(environment[key], json!(value), "{key}");
            }
            for name in ["OPENCODE_CONFIG", "OPENCODE_TEST_HOME"] {
                assert!(
                    environment.get(name).is_none(),
                    "{name} reached the tool environment"
                );
            }
            drop(fake);
            servers.push(server);
        }
        assert_eq!(std::fs::read_dir(&user)?.count(), 0);
        for server in servers {
            server.stop().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn unsupported_bot_effort_is_rejected_without_starting_opencode() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let mut config = bot(&place, &server, "effort", &turns);
        config.reasoning_effort = Some("high".into());
        let error = run_manager(
            &config,
            "hello",
            None,
            |_| async { panic!("must not persist") },
            watch::channel(false).1,
            |_| async { panic!("must not send") },
        )
        .await
        .err()
        .expect("expected failure");
        let error = error
            .downcast_ref::<ManagerError>()
            .context("structured failure")?;
        assert_eq!(error.stage, ProviderStage::Validate);
        assert_eq!(error.start, manager::StartEvidence::NotStarted);
        assert!(server.running().await.is_none());
        assert!(place.prompts().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn opencode_manager_presubmit_fences_keep_the_prompt_unsent() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let config = bot(&place, &server, "presubmit-fences", &turns);
        manager::tests::assert_manager_presubmit_fences(&config, || {
            Ok(place.recorded("argv").lines().count())
        })
        .await?;
        assert!(turns.lock().unwrap().is_empty());
        assert!(place.prompts().is_empty());
        server.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_bot_with_a_missing_opencode_session_sends_the_full_prompt_once() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let mut config = bot(&place, &server, "missing-bot-session", &turns);
        let full = "full management context";
        config
            .turn_binding
            .as_mut()
            .context("turn binding")?
            .fresh_prompt = Some(full.into());
        let previous = "ses_missing";
        let (result, saved, _) = turn(
            &place,
            &config,
            "incremental management update",
            Some(previous),
            watch::channel(false).1,
        )
        .await;
        server.stop().await;

        let replacement = result?.session_id.context("replacement session")?;
        assert_ne!(replacement, previous);
        assert_eq!(saved, Some((replacement.clone(), 0)));
        let prompts = place.prompts();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["session"], replacement.as_str());
        assert_eq!(prompts[0]["body"]["text"], full);
        assert_eq!(prompts[0]["instructions"], "Answer briefly.");
        Ok(())
    }

    #[tokio::test]
    async fn a_session_takes_the_stable_instructions_once_and_a_new_one_takes_them_again()
    -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let (_, never) = watch::channel(false);
        let config = bot(&place, &server, "attempt-1", &turns);
        let (first, _, _) = turn(&place, &config, "hello", None, never.clone()).await;
        let session = first?.session_id.context("session")?;
        assert_eq!(place.prompts()[0]["body"]["text"], "hello");
        assert_eq!(place.prompts()[0]["instructions"], "Answer briefly.");
        assert_eq!(place.prompts()[0]["instruction_puts"], 1);

        // The session has seen a turn: the scheduler sends a delta and keeps a whole prompt by.
        let seen = |client: &str| {
            let mut config = bot(&place, &server, client, &turns);
            config.turn_binding.as_mut().unwrap().fresh_prompt = Some("whole context".into());
            config
        };
        let mut config = seen("attempt-2");
        config
            .tool_env
            .insert("VIBEFACE_NODE_URL".into(), "http://127.0.0.1:10".into());
        let (next, _, _) = turn(&place, &config, "more", Some(&session), never.clone()).await;
        assert_eq!(next?.session_id.as_deref(), Some(session.as_str()));
        let sent = &place.prompts()[1];
        assert_eq!(sent["session"], session.as_str());
        assert_eq!(sent["body"]["text"], "more");
        assert_eq!(
            sent["instruction_puts"], 1,
            "the session keeps its instructions"
        );
        assert_eq!(
            sent["env"]["VIBEFACE_NODE_URL"], "http://127.0.0.1:10",
            "each turn sets the tool address again"
        );

        // No turn was confirmed in the session: it may never have taken the first message.
        let config = bot(&place, &server, "attempt-3", &turns);
        let (unseen, _, _) = turn(&place, &config, "again", Some(&session), never.clone()).await;
        unseen?;
        assert_eq!(place.prompts()[2]["body"]["text"], "again");
        assert_eq!(place.prompts()[2]["instruction_puts"], 2);

        // opencode no longer has the session: its replacement starts with them.
        let (rebuilt, _, _) = turn(
            &place,
            &seen("attempt-4"),
            "delta",
            Some("ses_missing"),
            never,
        )
        .await;
        let replacement = rebuilt?.session_id.context("replacement")?;
        server.stop().await;
        assert_ne!(replacement, session);
        let sent = &place.prompts()[3];
        assert_eq!(sent["session"], replacement.as_str());
        assert_eq!(sent["body"]["text"], "whole context");
        assert_eq!(sent["instructions"], "Answer briefly.");
        Ok(())
    }

    #[tokio::test]
    async fn a_bot_turn_streams_its_reply_and_the_next_turn_goes_on_in_its_session() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let (_, never) = watch::channel(false);
        let config = bot(&place, &server, "attempt-1", &turns);
        let (result, saved, shown) = turn(&place, &config, "hello", None, never.clone()).await;
        let result = result?;
        let session = result.session_id.clone().context("session")?;
        assert_eq!(
            saved,
            Some((session.clone(), 0)),
            "the session is saved before the send"
        );
        assert_eq!(result.output, "re:hello");
        assert_eq!(result.usage, Some(json!({"model":"fake/m"})));
        assert_eq!(
            shown,
            [
                json!({"type":"tool","item_id":"call_2","name":"command","status":"running"}),
                json!({"type":"tool","item_id":"call_2","name":"command","status":"completed"}),
                json!({"type":"text_delta","item_id":"msg_1:0","text":"re:hello"}),
                json!({"type":"text_snapshot","item_id":"msg_1:0","text":"re:hello"}),
            ]
        );
        let message = hashed("msg_", "vibeface-turn:attempt-1", 24);
        assert_eq!(
            *turns.lock().unwrap(),
            [
                (session.clone(), None),
                (session.clone(), Some(message.clone()))
            ]
        );
        assert_eq!(
            place.fake.lock().unwrap().sessions[&session].permission,
            json!([{"action":"*","resource":"*","effect":"allow"},
                {"action":"question","resource":"*","effect":"deny"}]),
            "the session's own rules win over the user's opencode permission"
        );
        let sent = &place.prompts()[0];
        assert_eq!(sent["session"], session.as_str());
        assert_eq!(sent["body"], json!({"id":message,"text":"hello"}));
        assert_eq!(sent["instructions"], "Answer briefly.");
        assert_eq!(sent["env"]["VIBEFACE_NODE_URL"], "http://127.0.0.1:9");
        assert_eq!(sent["env"]["VIBEFACE_TOOL_TOKEN"], "tool-token-fixture");
        for name in [
            "FAKE_API_KEY",
            "OPENCODE_SERVER_PASSWORD",
            "DATABASE_URL",
            "GH_PAT",
            "NODE_PRIVATE_VALUE",
        ] {
            assert!(
                sent["env"].get(name).is_none(),
                "{name} reached the tool session"
            );
        }
        assert!(sent["env"]["PATH"].is_string());
        assert!(
            place
                .recorded("argv")
                .starts_with("serve --hostname 127.0.0.1 --port ")
        );
        let settings: Value = serde_json::from_str(&place.recorded("config.json"))?;
        assert_eq!(
            settings["permission"],
            json!({"*":"allow","question":"deny"})
        );
        assert!(
            settings["plugin"].is_null(),
            "session environments do not use a plugin"
        );

        let mut config = bot(&place, &server, "attempt-2", &turns);
        config.model = "fake/next".into();
        let (next, saved, _) = turn(&place, &config, "more", Some(&session), never).await;
        assert_eq!(next?.output, "re:more");
        assert_eq!(
            place.fake.lock().unwrap().sessions[&session].model,
            json!({"providerID":"fake","id":"next"})
        );
        assert_eq!(saved.map(|(saved, _)| saved), Some(session.clone()));
        assert_eq!(place.prompts()[1]["session"], session.as_str());
        assert_eq!(
            place.recorded("argv").lines().count(),
            1,
            "one serve runs both turns"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_message_steered_into_the_running_reply_is_answered_in_it() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let mut config = bot(&place, &server, "attempt-1", &turns);
        let native_starts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded_starts = native_starts.clone();
        let start_ready = Arc::new(tokio::sync::Notify::new());
        let marked = start_ready.clone();
        config.turn_binding.as_mut().unwrap().started = Some(Arc::new(move |turn| {
            recorded_starts.lock().unwrap().push(turn);
            marked.notify_one();
            Box::pin(async { Ok(()) })
        }));
        let bytes = b"%PDF-complete-fixture-content".to_vec();
        let path = place.dir.join("attached.pdf");
        std::fs::write(&path, &bytes)?;
        let input = SteerInput {
            text: "also this".into(),
            quoted: None,
            files: vec![super::super::executor::PreparedAttachment {
                attachment: Attachment {
                    hash: crate::crypto::digest(&bytes),
                    size: bytes.len() as u64,
                    name: "attached.pdf".into(),
                },
                local_path: path.clone(),
                mime_type: "application/pdf".into(),
                bytes,
            }],
        };
        let (_, never) = watch::channel(false);
        let steer = async {
            tokio::time::timeout(Duration::from_secs(5), start_ready.notified())
                .await
                .expect("the held turn reports its actual native start");
            let (thread_id, turn_id) = started(&turns).await;
            assert_eq!(*native_starts.lock().unwrap(), vec![turn_id.clone()]);
            let into = SteerTarget {
                provider: Provider::Opencode,
                attempt_id: "attempt-1".into(),
                thread_id,
                turn_id,
            };
            assert_eq!(
                server.send_turn(&into, "m-1", &input).await,
                SteerAck::Accepted {
                    turn_id: Some(steer_message("m-1"))
                }
            );
            into
        };
        let ((reply, _, _), into) = tokio::join!(turn(&place, &config, "HOLD", None, never), steer);
        let output = reply?.output;
        assert_eq!(
            place.prompts()[1]["body"]["files"][0],
            json!({"uri":reqwest::Url::from_file_path(path).unwrap().as_str(),"name":"attached.pdf"})
        );
        assert!(
            output.starts_with("first\n\nre:") && output.contains("also this"),
            "{output}"
        );
        assert_eq!(
            server.read_back(&into, "m-1").await,
            Some(SteerTrace::Ended {
                turn_id: steer_message("m-1"),
                outcome: SteerOutcome::Answered
            })
        );
        assert_eq!(
            server.read_back(&into, "m-2").await,
            Some(SteerTrace::NotArrived)
        );
        assert_eq!(
            server
                .send_turn(
                    &into,
                    "m-3",
                    &SteerInput {
                        text: "late".into(),
                        quoted: None,
                        files: vec![]
                    }
                )
                .await,
            SteerAck::Refused("the reply already ended".into())
        );
        Ok(())
    }

    #[tokio::test]
    async fn steer_readback_waits_for_a_final_reply_after_tools() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let (conn, _serving) = server.conn().await?;
        let session = server
            .create(&conn, place.dir.to_str().context("directory")?, None)
            .await
            .map_err(|failure| anyhow::anyhow!(failure.detail))?;
        assert_eq!(server.native_directory(&session).await?, place.dir);
        assert!(server.native_directory("ses_missing").await.is_err());
        let id = steer_message("input-tools");
        let target = SteerTarget {
            provider: Provider::Opencode,
            attempt_id: "attempt-tools".into(),
            thread_id: session.clone(),
            turn_id: "original-message".into(),
        };
        for finish in ["tool-calls", "unknown"] {
            {
                let mut fake = place.fake.lock().unwrap();
                let found = fake.sessions.get_mut(&session).context("session")?;
                found.busy = true;
                found.messages = vec![
                    json!({"id":id,"type":"user","time":{"created":now_ms()}}),
                    json!({"id":"tool-step","type":"assistant","time":{"created":now_ms(),"completed":now_ms()},
                        "finish":finish,"content":[]}),
                ];
            }
            assert_eq!(
                server.read_back(&target, "input-tools").await,
                Some(SteerTrace::Received {
                    turn_id: id.clone()
                })
            );
        }
        place
            .fake
            .lock()
            .unwrap()
            .sessions
            .get_mut(&session)
            .unwrap()
            .messages[1]["finish"] = json!("stop");
        assert_eq!(
            server.read_back(&target, "input-tools").await,
            Some(SteerTrace::Ended {
                turn_id: id.clone(),
                outcome: SteerOutcome::Answered
            })
        );
        {
            let mut fake = place.fake.lock().unwrap();
            let reply = &mut fake.sessions.get_mut(&session).unwrap().messages[1];
            reply["finish"] = json!("tool-calls");
            reply["error"] = json!({"type":"aborted","message":"cancelled during tools"});
        }
        assert_eq!(
            server.read_back(&target, "input-tools").await,
            Some(SteerTrace::Ended {
                turn_id: id,
                outcome: SteerOutcome::Unfinished
            })
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_bot_turn_aborted_by_opencode_is_not_a_requested_stop() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let config = bot(&place, &server, "attempt-1", &turns);
        let interrupted = async {
            let (session, _) = started(&turns).await;
            let mut fake = place.fake.lock().unwrap();
            let held = fake.held.remove(&session).context("held reply")?;
            let reply = fake
                .messages(&session)
                .iter_mut()
                .find(|reply| reply["id"] == held)
                .context("reply")?;
            reply["error"] = json!({"type":"aborted","message":"The operation was aborted."});
            reply["time"]["completed"] = json!(now_ms());
            fake.sessions.get_mut(&session).unwrap().busy = false;
            anyhow::Ok(())
        };
        let ((result, _, _), ended) = tokio::join!(
            turn(&place, &config, "HOLD", None, watch::channel(false).1),
            interrupted
        );
        ended?;
        let error = result.err().context("an aborted turn has no reply")?;
        let error = error
            .downcast_ref::<ManagerError>()
            .context("manager error")?;
        assert_eq!(error.outcome, ManagerFailure::Failed, "{error}");
        assert!(error.to_string().contains("without being asked"), "{error}");
        assert_eq!(place.fake.lock().unwrap().aborts, 0);
        Ok(())
    }

    #[tokio::test]
    async fn stopping_a_bot_turn_aborts_its_opencode_run() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let config = bot(&place, &server, "attempt-1", &turns);
        let (stop, cancel) = watch::channel(false);
        let stopping = async {
            started(&turns).await;
            let serving = server.serve.lock().await;
            tokio::time::sleep(TICK + Duration::from_millis(50)).await;
            stop.send(true).unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while place.fake.lock().unwrap().aborts == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("cancellation does not wait for the serve startup lock");
            drop(serving);
        };
        let ((result, _, _), ()) =
            tokio::join!(turn(&place, &config, "HOLD", None, cancel), stopping);
        let Err(error) = result else {
            bail!("a stopped turn has no reply");
        };
        let error = error
            .downcast_ref::<ManagerError>()
            .context("a manager error")?;
        assert!(error.cancelled(), "{error}");
        assert!(place.fake.lock().unwrap().aborts >= 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_bot_turn_whose_progress_fails_stops_its_run_before_reading_unknown() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = Turns::default();
        let config = bot(&place, &server, "attempt-1", &turns);
        let result = run_manager(
            &config,
            "hello",
            None,
            |_| async { anyhow::Ok(()) },
            watch::channel(false).1,
            |_| async { Err(anyhow::anyhow!("the progress could not be written")) },
        )
        .await;
        let Err(error) = result else {
            bail!("a turn whose progress failed has no reply");
        };
        let error = error
            .downcast_ref::<ManagerError>()
            .context("a manager error")?;
        assert_eq!(error.outcome, ManagerFailure::Unknown, "{error}");
        assert!(place.fake.lock().unwrap().aborts >= 1);
        Ok(())
    }

    #[tokio::test]
    async fn sixteen_bot_sessions_keep_outputs_environments_and_cancellation_apart() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = (0..16).map(|_| Turns::default()).collect::<Vec<_>>();
        let channels = (0..16).map(|_| watch::channel(false)).collect::<Vec<_>>();
        let configs = (0..16)
            .map(|index| {
                let mut config = bot(&place, &server, &format!("attempt-{index}"), &turns[index]);
                config.tool_token = Some(format!("token-{index}"));
                config
            })
            .collect::<Vec<_>>();
        let running =
            futures_util::future::join_all(configs.iter().enumerate().map(|(index, config)| {
                turn(&place, config, "HOLD", None, channels[index].1.clone())
            }));
        let control = async {
            let started = futures_util::future::join_all(turns.iter().map(started)).await;
            channels[0].0.send(true).unwrap();
            for (index, (session, turn)) in started.iter().enumerate().skip(1) {
                let target = SteerTarget {
                    provider: Provider::Opencode,
                    attempt_id: format!("attempt-{index}"),
                    thread_id: session.clone(),
                    turn_id: turn.clone(),
                };
                assert_eq!(
                    server
                        .send_turn(
                            &target,
                            &format!("m-{index}"),
                            &SteerInput {
                                text: format!("only-{index}"),
                                quoted: None,
                                files: vec![]
                            }
                        )
                        .await,
                    SteerAck::Accepted {
                        turn_id: Some(steer_message(&format!("m-{index}")))
                    }
                );
            }
            started
        };
        let (results, started) = tokio::join!(running, control);
        assert!(
            results[0]
                .0
                .as_ref()
                .err()
                .expect("failed turn")
                .downcast_ref::<ManagerError>()
                .unwrap()
                .cancelled()
        );
        for (index, (result, saved, _)) in results.into_iter().enumerate().skip(1) {
            let result = result?;
            assert_eq!(
                result.session_id.as_deref(),
                Some(started[index].0.as_str())
            );
            assert!(
                result.output.contains(&format!("only-{index}")),
                "{}",
                result.output
            );
            for other in 1..16 {
                if other != index {
                    assert!(
                        !result
                            .output
                            .contains(&format!("\"text\":\"only-{other}\"")),
                        "{}",
                        result.output
                    );
                }
            }
            assert_eq!(saved.unwrap().0, started[index].0);
        }
        let fake = place.fake.lock().unwrap();
        assert_eq!(fake.sessions.len(), 16);
        assert_eq!(fake.peak_active, 16);
        assert!(
            fake.interrupted
                .iter()
                .all(|session| session == &started[0].0)
        );
        for prompt in &fake.prompts {
            let session = prompt["session"].as_str().unwrap();
            let index = started.iter().position(|(id, _)| id == session).unwrap();
            assert_eq!(
                prompt["env"]["VIBEFACE_TOOL_TOKEN"],
                format!("token-{index}")
            );
            for name in [
                "FAKE_API_KEY",
                "OPENCODE_SERVER_PASSWORD",
                "DATABASE_URL",
                "GH_PAT",
                "NODE_PRIVATE_VALUE",
            ] {
                assert!(
                    prompt["env"].get(name).is_none(),
                    "{name} reached the tool session"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn one_failed_bot_session_does_not_fail_the_others() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let turns = (0..4).map(|_| Turns::default()).collect::<Vec<_>>();
        let configs = (0..4)
            .map(|index| bot(&place, &server, &format!("attempt-{index}"), &turns[index]))
            .collect::<Vec<_>>();
        let (_, never) = watch::channel(false);
        let results =
            futures_util::future::join_all(configs.iter().enumerate().map(|(index, config)| {
                turn(
                    &place,
                    config,
                    if index == 0 { "FAIL" } else { "hello" },
                    None,
                    never.clone(),
                )
            }))
            .await;
        assert_eq!(
            results[0]
                .0
                .as_ref()
                .err()
                .expect("failed turn")
                .downcast_ref::<ManagerError>()
                .unwrap()
                .failure
                .kind,
            FailureKind::AuthFailed
        );
        for (result, _, _) in results.into_iter().skip(1) {
            assert_eq!(result?.output, "re:hello");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_refused_tool_environment_never_starts_the_prompt() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        place.fake.lock().unwrap().environment_failure = true;
        let config = bot(&place, &server, "attempt-1", &Turns::default());
        let (_, never) = watch::channel(false);
        let (result, _, _) = turn(&place, &config, "hello", None, never).await;
        let error = result.err().expect("the turn is refused");
        assert!(
            format!("{error:#}").contains("set the tool environment"),
            "{error:#}"
        );
        assert_eq!(place.fake.lock().unwrap().sessions.len(), 1);
        assert!(place.prompts().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn accepted_inbox_input_is_not_reported_as_not_started_or_replayed() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let (conn, _serving) = server.conn().await?;
        let cwd = place.dir.join("work").display().to_string();
        let session = server
            .create(&conn, &cwd, None)
            .await
            .map_err(|failure| anyhow::anyhow!(failure.detail))?;
        let id = work_message("w-1");
        assert!(matches!(
            server
                .send(&conn, &session, &json!({"id":id,"text":"INBOX"}))
                .await,
            Sent::Unknown(_)
        ));
        assert!(server.message(&conn, &session, &id).await?.is_none());
        assert!(server.received(&conn, &session, &id).await?);
        let (mut work, _) = crate::work::accept(spec("t", &place, "INBOX"), 0);
        crate::work::transition(&mut work, Signal::ThreadCreated(session));
        assert!(matches!(server.probe(&work).await?, Probe::Running { .. }));
        assert_eq!(place.prompts().len(), 1);
        let turns = Turns::default();
        let mut config = bot(&place, &server, "queued-attempt", &turns);
        let native_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let marked = native_started.clone();
        config.turn_binding.as_mut().unwrap().started = Some(Arc::new(move |_| {
            marked.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }));
        let (stop, cancel) = watch::channel(false);
        let cancel_queued = async {
            let (session, _) = started(&turns).await;
            assert!(
                place.fake.lock().unwrap().sessions[&session]
                    .messages
                    .is_empty()
            );
            assert!(
                !native_started.load(std::sync::atomic::Ordering::SeqCst),
                "a queued prompt is not a native start"
            );
            stop.send(true).unwrap();
        };
        let ((result, _, _), ()) =
            tokio::join!(turn(&place, &config, "INBOX", None, cancel), cancel_queued);
        assert!(
            result
                .err()
                .context("the queued turn was cancelled")?
                .downcast_ref::<ManagerError>()
                .context("manager error")?
                .cancelled()
        );
        assert!(!native_started.load(std::sync::atomic::Ordering::SeqCst));
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_an_idle_inbox_removes_input_before_another_turn_can_run() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let (conn, _serving) = server.conn().await?;
        let session = server
            .create(&conn, &place.dir.join("work").to_string_lossy(), None)
            .await
            .map_err(|failure| anyhow::anyhow!(failure.detail))?;
        let id = work_message("queued-work");
        server
            .send(&conn, &session, &json!({"id":id,"text":"INBOX"}))
            .await;
        place
            .fake
            .lock()
            .unwrap()
            .sessions
            .get_mut(&session)
            .unwrap()
            .busy = false;
        assert!(matches!(
            server.probe_reply(&session, &id).await?,
            Probe::Running { .. }
        ));
        let recorded = Turns::default();
        let config = bot(&place, &server, "next", &recorded);
        let (blocked, _, _) = turn(
            &place,
            &config,
            "next",
            Some(&session),
            watch::channel(false).1,
        )
        .await;
        assert_eq!(
            blocked
                .err()
                .expect("pending input blocks a new turn")
                .downcast_ref::<ManagerError>()
                .unwrap()
                .failure
                .kind,
            FailureKind::WriterBusy
        );
        assert_eq!(place.prompts().len(), 1);
        assert!(server.stop_run(&conn, &session, &id).await);
        assert!(!server.received(&conn, &session, &id).await?);
        assert_eq!(server.probe_reply(&session, &id).await?, Probe::NotStarted);
        let (result, _, _) = turn(
            &place,
            &config,
            "next",
            Some(&session),
            watch::channel(false).1,
        )
        .await;
        assert_eq!(result?.output, "re:next");
        assert_eq!(place.prompts().len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn stopping_a_queued_work_removes_its_input_and_finishes_the_work() -> Result<()> {
        let place = Place::new().await?;
        let (node, network) = node(&place).await?;
        let work = spec(&node.identity.device_id()?, &place, "INBOX");
        dispatch(&node, &network, &work).await?;
        let running = until(&node, |state| matches!(state, WorkState::Running { .. })).await?;
        let session = running.state.thread().unwrap().to_owned();
        place
            .fake
            .lock()
            .unwrap()
            .sessions
            .get_mut(&session)
            .unwrap()
            .busy = false;
        node.store.call("opencode.connection.execute_batch", move |store| Ok(store.connection.execute_batch("CREATE TEMP TRIGGER refuse_terminal_work BEFORE INSERT ON work_runs WHEN NEW.state='finished' BEGIN SELECT RAISE(FAIL,'fixture terminal write failure'); END;")?)).await?;
        node.interrupt_work(&network, &work.work_id).await?;
        let interrupted = Probe::Terminal {
            turn_id: work_message(&work.work_id),
            status: TurnStatus::Interrupted,
            text: String::new(),
            error: None,
        };
        assert_eq!(node.opencode.probe(&running).await?, interrupted);
        assert_eq!(node.opencode.probe(&running).await?, interrupted);
        assert!(
            node.signal_work(&network, &work.work_id, Signal::Probed(interrupted.clone()))
                .await
                .is_err()
        );
        assert_eq!(node.opencode.probe(&running).await?, interrupted);
        node.store
            .call("opencode.connection.execute_batch", move |store| {
                Ok(store
                    .connection
                    .execute_batch("DROP TRIGGER refuse_terminal_work;")?)
            })
            .await?;
        node.signal_work(&network, &work.work_id, Signal::Probed(interrupted))
            .await?;
        let stopped = until(&node, WorkState::finished).await?;
        assert_eq!(
            stopped.state,
            WorkState::Finished {
                outcome: WorkOutcome::Interrupted
            }
        );
        assert!(
            place.fake.lock().unwrap().sessions[&session]
                .inbox
                .is_empty()
        );
        assert_eq!(place.prompts().len(), 1);
        assert!(
            !node
                .opencode
                .cancelled_inputs
                .lock()
                .unwrap()
                .contains(&work_message(&work.work_id))
        );
        Ok(())
    }

    #[tokio::test]
    async fn reading_a_running_reply_preserves_it_and_its_pending_inputs() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let (conn, _serving) = server.conn().await?;
        let session = server
            .create(&conn, &place.dir.join("work").to_string_lossy(), None)
            .await
            .map_err(|failure| anyhow::anyhow!(failure.detail))?;
        server
            .send(&conn, &session, &json!({"id":"msg_active","text":"HOLD"}))
            .await;
        server
            .send(&conn, &session, &json!({"id":"msg_pending","text":"INBOX"}))
            .await;
        assert!(matches!(
            server.probe_reply(&session, "msg_active").await?,
            Probe::Running { .. }
        ));
        assert!(place.fake.lock().unwrap().sessions[&session].busy);
        assert!(
            server
                .inbox_contains(&conn, &session, "msg_pending")
                .await?
        );
        assert_eq!(place.fake.lock().unwrap().aborts, 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_dispatched_opencode_work_runs_in_its_own_session_and_ends_with_its_reply()
    -> Result<()> {
        let place = Place::new().await?;
        let (node, network) = node(&place).await?;
        let spec = spec(&node.identity.device_id()?, &place, "do it");
        dispatch(&node, &network, &spec).await?;
        let record = until(&node, WorkState::finished).await?;
        assert_eq!(
            record.state,
            WorkState::Finished {
                outcome: WorkOutcome::Completed
            }
        );
        assert_eq!(record.text, "re:do it");
        let prompts = place.prompts();
        assert_eq!(prompts.len(), 1);
        for name in [
            "FAKE_API_KEY",
            "OPENCODE_SERVER_PASSWORD",
            "DATABASE_URL",
            "GH_PAT",
            "NODE_PRIVATE_VALUE",
        ] {
            assert!(
                prompts[0]["env"].get(name).is_none(),
                "{name} reached the work session"
            );
        }
        assert!(prompts[0]["env"]["PATH"].is_string());
        let session = prompts[0]["session"].as_str().context("session")?;
        let rules = place.fake.lock().unwrap().sessions[session]
            .permission
            .clone();
        assert_eq!(
            rules[0],
            json!({"action":"*","resource":"*","effect":"allow"})
        );
        assert_eq!(prompts[0]["body"]["id"], work_message("w-1").as_str());
        assert_eq!(
            place.fake.lock().unwrap().sessions[session].model,
            json!({"providerID":"fake","id":"m"})
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_opencode_work_is_read_back_after_a_restart_and_never_sent_again() -> Result<()> {
        let place = Place::new().await?;
        let (node, network) = node(&place).await?;
        let spec = spec(&node.identity.device_id()?, &place, "HOLD");
        dispatch(&node, &network, &spec).await?;
        until(&node, |state| matches!(state, WorkState::Running { .. })).await?;
        drop(node);
        let node = Arc::new(Runtime::reopen(&place.dir.join("node")).await?);
        node.reconcile_works(&network).await?;
        assert_eq!(place.recorded("argv").lines().count(), 1, "not due yet");
        node.live_probe_at
            .store(now_ms() - 60_000, std::sync::atomic::Ordering::Relaxed);
        node.reconcile_works(&network).await?;
        let record = until(&node, WorkState::finished).await?;
        assert_eq!(
            record.state,
            WorkState::Finished {
                outcome: WorkOutcome::Interrupted
            }
        );
        assert_eq!(place.prompts().len(), 1, "the work was sent once");
        assert_eq!(
            place.recorded("argv").lines().count(),
            2,
            "the restart started another serve"
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_opencode_session_without_the_work_reads_as_not_started() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let (accepted, _) = crate::work::accept(spec("t", &place, "do it"), 0);
        let on = |session: &str| {
            let mut work = accepted.clone();
            crate::work::transition(&mut work, Signal::ThreadCreated(session.into()));
            work
        };
        assert!(server.probe_reply("ses_gone", "msg_gone").await.is_err());
        assert!(
            place.recorded("argv").is_empty(),
            "reply probes do not start a serve"
        );
        assert_eq!(server.probe(&on("ses_gone")).await?, Probe::Missing);
        assert_eq!(place.recorded("argv").lines().count(), 1);
        let (conn, _serving) = server.conn().await?;
        let cwd = place.dir.join("work").display().to_string();
        let created = server.create(&conn, &cwd, None).await;
        let session = created.map_err(|failure| anyhow::anyhow!(failure.detail))?;
        assert_eq!(server.probe(&on(&session)).await?, Probe::NotStarted);
        assert!(place.prompts().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_second_work_into_a_running_opencode_session_is_refused_and_never_sent() -> Result<()>
    {
        let place = Place::new().await?;
        let (node, network) = node(&place).await?;
        let first = spec(&node.identity.device_id()?, &place, "HOLD");
        dispatch(&node, &network, &first).await?;
        let running = until(&node, |state| matches!(state, WorkState::Running { .. })).await?;
        let session = running
            .state
            .thread()
            .context("the work's session")?
            .to_owned();
        let second = WorkSpec {
            resolved: crate::model::ResolvedModel {
                provider: Provider::Opencode,
                model: Some("fake/other".into()),
            },
            work_id: "w-2".into(),
            call_ref: "w-2".into(),
            prompt: "again".into(),
            thread: Some(session.clone()),
            ..first
        };
        {
            let identity = node.identity.to_owned();
            let network = network.to_owned();
            let second = second.clone();
            node.store
                .call("opencode.accept_work_fixture", move |store| {
                    store.accept_work_fixture(&identity, &network, second, now_ms())
                })
                .await
        }?;
        let args = json!({"model":"fake/other"});
        let opencode = node.opencode.clone();
        let busy = node
            .start_work(opencode.as_ref(), &network, &second, Some(&session), &args)
            .await
            .expect_err("the session runs another work");
        assert!(
            format!("{busy:#}").contains("resource_conflict"),
            "the dispatch says why: {busy:#}"
        );
        assert_eq!(
            busy.downcast_ref::<ExecFailure>()
                .map(|failure| failure.kind),
            Some(FailureKind::WriterBusy)
        );
        assert_eq!(
            place.fake.lock().unwrap().sessions[&session].model,
            json!({"providerID":"fake","id":"m"}),
            "a refused work must not change the running session's model"
        );
        let refused = (node
            .store
            .call("opencode.work_record", move |store| {
                store.work_record("w-2")
            })
            .await?)
            .context("recorded")?;
        assert_eq!(
            refused.state,
            WorkState::Finished {
                outcome: WorkOutcome::Rejected
            }
        );
        assert_eq!(
            place.prompts().len(),
            1,
            "the running session got nothing more"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_work_not_known_to_be_sent_keeps_its_opencode_session() -> Result<()> {
        let place = Place::new().await?;
        let (node, network) = node(&place).await?;
        let (conn, _serving) = node.opencode.conn().await?;
        let cwd = place.dir.join("work").display().to_string();
        let created = node.opencode.create(&conn, &cwd, None).await;
        let session = created.map_err(|failure| anyhow::anyhow!(failure.detail))?;
        let unsure = WorkSpec {
            thread: Some(session.clone()),
            ..spec(&node.identity.device_id()?, &place, "do it")
        };
        let second = WorkSpec {
            work_id: "w-2".into(),
            call_ref: "w-2".into(),
            ..unsure.clone()
        };
        {
            let identity = node.identity.to_owned();
            let network = network.to_owned();
            let unsure = unsure.clone();
            node.store
                .call("opencode.accept_work_fixture", move |store| {
                    store.accept_work_fixture(&identity, &network, unsure, now_ms())
                })
                .await
        }?;
        let input = node
            .work_start_lease(&network, &unsure, Some(&session))
            .await?;
        node.signal_work(
            &network,
            &unsure.work_id,
            Signal::ThreadCreated(session.clone()),
        )
        .await?;
        drop(input);
        let unknown = node
            .signal_work(&network, &unsure.work_id, Signal::Probed(Probe::Missing))
            .await?;
        assert!(matches!(unknown.state, WorkState::Unverified { .. }));
        assert!({
            let work_id = unsure.work_id.to_owned();
            node.store
                .call("opencode.work_native_submission_reserved", move |store| {
                    store.work_native_submission_reserved(&work_id)
                })
                .await
        }?);
        {
            let identity = node.identity.to_owned();
            let network = network.to_owned();
            let second = second.clone();
            node.store
                .call("opencode.accept_work_fixture", move |store| {
                    store.accept_work_fixture(&identity, &network, second, now_ms())
                })
                .await
        }?;
        let args = json!({"model":"fake/m"});
        let opencode = node.opencode.clone();
        let busy = node
            .start_work(opencode.as_ref(), &network, &second, Some(&session), &args)
            .await
            .expect_err("the unsure work holds the session");
        assert!(
            format!("{busy:#}").contains("resource_conflict"),
            "{busy:#}"
        );
        assert_eq!(
            busy.downcast_ref::<ExecFailure>()
                .map(|failure| failure.kind),
            Some(FailureKind::WriterBusy)
        );
        let refused = (node
            .store
            .call("opencode.work_record", move |store| {
                store.work_record("w-2")
            })
            .await?)
            .context("recorded")?;
        assert_eq!(
            refused.state,
            WorkState::Finished {
                outcome: WorkOutcome::Rejected
            }
        );
        assert!(place.prompts().is_empty(), "nothing went into the session");
        assert_eq!(
            {
                let work_id = unsure.work_id.to_owned();
                node.store
                    .call("opencode.work_record", move |store| {
                        store.work_record(&work_id)
                    })
                    .await
            }?
            .context("unknown work")?
            .state,
            unknown.state
        );
        assert!({
            let work_id = unsure.work_id.to_owned();
            node.store
                .call("opencode.work_native_submission_reserved", move |store| {
                    store.work_native_submission_reserved(&work_id)
                })
                .await
        }?);
        Ok(())
    }

    #[tokio::test]
    async fn of_two_works_started_at_once_into_one_opencode_session_one_is_sent() -> Result<()> {
        let place = Place::new().await?;
        let (node, network) = node(&place).await?;
        let (conn, _serving) = node.opencode.conn().await?;
        let cwd = place.dir.join("work").display().to_string();
        let created = node.opencode.create(&conn, &cwd, None).await;
        let session = created.map_err(|failure| anyhow::anyhow!(failure.detail))?;
        let first = WorkSpec {
            thread: Some(session.clone()),
            ..spec(&node.identity.device_id()?, &place, "HOLD")
        };
        let second = WorkSpec {
            work_id: "w-2".into(),
            call_ref: "w-2".into(),
            ..first.clone()
        };
        let waiting = WorkSpec {
            work_id: "w-waiting".into(),
            call_ref: "w-waiting".into(),
            ..first.clone()
        };
        for work in [&first, &second, &waiting] {
            let (identity, network, work) = (node.identity.clone(), network.clone(), work.clone());
            node.store
                .call("opencode.accept_fixture", move |store| {
                    store.accept_work_fixture(&identity, &network, work, now_ms())
                })
                .await?;
        }
        let args = json!({"model":"fake/m"});
        let opencode = node.opencode.clone();
        let (one, two) = tokio::join!(
            node.start_work(opencode.as_ref(), &network, &first, Some(&session), &args),
            node.start_work(opencode.as_ref(), &network, &second, Some(&session), &args)
        );
        let starts = [one, two];
        assert_eq!(
            starts.iter().filter(|start| start.is_err()).count(),
            1,
            "the refused start says so: {starts:?}"
        );
        assert_eq!(
            place.prompts().len(),
            1,
            "exactly one went into the session"
        );
        let mut rejected = 0;
        for id in ["w-1", "w-2"] {
            let run = ({
                let id = id.to_owned();
                node.store
                    .call("opencode.work_record", move |store| store.work_record(&id))
                    .await
            }?)
            .context("recorded")?;
            rejected += usize::from(
                run.state
                    == WorkState::Finished {
                        outcome: WorkOutcome::Rejected,
                    },
            );
        }
        assert_eq!(rejected, 1, "the other was refused");
        let (waiting, reserved) = node
            .store
            .call("opencode.waiting_work", move |store| {
                Ok((
                    store.work_record("w-waiting")?.context("waiting work")?,
                    store.work_native_submission_reserved("w-waiting")?,
                ))
            })
            .await?;
        assert_eq!(
            waiting.state,
            WorkState::Starting {
                thread: Some(session),
            },
            "the admitted peer still awaits its first native submission"
        );
        assert!(!reserved, "an admitted peer does not reserve the session");
        Ok(())
    }

    #[tokio::test]
    async fn a_run_a_later_message_joined_reads_as_running_while_its_session_is_busy() -> Result<()>
    {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let (conn, _serving) = server.conn().await?;
        let cwd = place.dir.join("work").display().to_string();
        let created = server.create(&conn, &cwd, None).await;
        let session = created.map_err(|failure| anyhow::anyhow!(failure.detail))?;
        (server.serve.lock().await.as_mut())
            .context("the serve")?
            .conn
            .started_ms -= 3 * QUIET_MS;
        let id = work_message("w-1");
        let sent = now_ms() - 2 * QUIET_MS;
        {
            let mut fake = place.fake.lock().unwrap();
            let found = fake.sessions.get_mut(&session).context("session")?;
            found.busy = true;
            found.messages = vec![
                json!({"id":id,"type":"user","time":{"created":sent}}),
                json!({"id":"msg_1","type":"assistant","time":{"created":sent},"content":[]}),
                json!({"id":"msg_2","type":"user","time":{"created":sent+1}}),
            ];
        }
        let (mut work, _) = crate::work::accept(spec("t", &place, "do it"), 0);
        crate::work::transition(&mut work, Signal::ThreadCreated(session));
        let probe = server.probe(&work).await?;
        assert!(matches!(probe, Probe::Running { .. }), "{probe:?}");
        Ok(())
    }

    #[tokio::test]
    async fn manual_manager_confirmation_releases_opencode_hold_but_refuses_live_or_queued_input()
    -> Result<()> {
        for observable in [true, false] {
            let place = Place::new().await?;
            let (node, admin, data) = super::super::test_support::node().await?;
            let server = node.opencode.clone();
            server.set_launch(fixture(), place.env());
            let (conn, serving) = server.conn().await?;
            let session = server
                .create(&conn, place.dir.to_str().unwrap(), None)
                .await
                .expect("fixture session");
            assert!(matches!(
                server
                    .send(&conn, &session, &json!({"id":"turn","text":"HOLD"}))
                    .await,
                Sent::Taken
            ));
            let (access, check) = super::super::manager_control::tests::pending_manager(
                &node, &admin, SERVER, &session,
            )
            .await?;
            let start = std::sync::Mutex::new(manager::StartEvidence::Started);
            drop(TurnGuard {
                owner: &server,
                session: session.clone(),
                events: tokio::spawn(async {}),
                serving: Some(serving),
                start: &start,
                terminal: false,
            });
            let mut expected = server.launch.lock().expect("launch").current.clone();
            expected
                .env
                .insert("VIBEFACE_FAKE_LAUNCH".into(), "manual-confirmation".into());
            server.set_launch(expected.bin.clone(), expected.env.clone());
            let input = json!({"conversation_id":"c","check_id":check.check_id});
            assert!(node.resolve_check(&access, &input).await.is_err());
            server
                .send(&conn, &session, &json!({"id":"queued","text":"INBOX"}))
                .await;
            place
                .fake
                .lock()
                .unwrap()
                .sessions
                .get_mut(&session)
                .unwrap()
                .busy = false;
            assert!(node.resolve_check(&access, &input).await.is_err());
            assert_eq!(
                node.store
                    .call("opencode.pending_checks", move |store| store
                        .pending_checks())
                    .await?
                    .len(),
                1
            );
            assert_eq!(server.users.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert!(server.configuration_pending(&expected.bin, &expected.env));
            {
                let mut fake = place.fake.lock().unwrap();
                fake.sessions.get_mut(&session).unwrap().inbox.clear();
                fake.unavailable = !observable;
            }
            assert_eq!(node.resolve_check(&access, &input).await?["resolved"], true);
            assert!(
                node.store
                    .call("opencode.pending_checks", move |store| store
                        .pending_checks())
                    .await?
                    .is_empty()
            );
            assert_eq!(server.users.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert!(!server.configuration_pending(&expected.bin, &expected.env));
            server.release_manager(&session);
            node.shutdown().await;
            drop(node);
            std::fs::remove_dir_all(data)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn serve_startup_is_serial_and_a_waiting_turn_can_be_cancelled() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let gate = place.dir.join("startup-release");
        let mut launch = server.launch.lock().expect("launch").current.clone();
        launch.env.insert(
            "FAKE_OPENCODE_STARTUP_GATE".into(),
            gate.display().to_string(),
        );
        server.set_launch(launch.bin, launch.env);
        let turns = Turns::default();
        let config = bot(&place, &server, "attempt-startup", &turns);
        let (stop, cancel) = watch::channel(false);
        let stopping = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while place.recorded("argv").is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            stop.send(true)?;
            anyhow::Ok(())
        };
        let ((result, _, _), stopped) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                turn(&place, &config, "must not send", None, cancel),
                stopping
            )
        })
        .await?;
        stopped?;
        assert!(
            result
                .err()
                .context("cancelled launch")?
                .downcast_ref::<ManagerError>()
                .context("manager error")?
                .cancelled()
        );
        assert!(place.prompts().is_empty());
        let release = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while place.recorded("argv").lines().count() < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            std::fs::write(&gate, "")?;
            anyhow::Ok(())
        };
        let (first, second, released) = tokio::join!(server.conn(), server.conn(), release);
        released?;
        let (first, _one) = first?;
        let (second, _two) = second?;
        assert_eq!(first.started_ms, second.started_ms);
        assert_eq!(
            place.recorded("argv").lines().count(),
            2,
            "the cancelled launch and one shared replacement"
        );
        server.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_changed_launch_waits_until_nothing_runs_on_the_serve() -> Result<()> {
        let place = Place::new().await?;
        let server = place.opencode()?;
        let old = server.launch.lock().expect("launch").current.clone();
        let captured = server.lease(&old.bin, &old.env)?;
        assert!(
            server.serve.lock().await.is_none(),
            "capturing configuration does not launch a provider"
        );
        let (running, serving) = server.conn().await?;
        let Launch { bin, mut env } = old;
        env.insert("VIBEFACE_FAKE_LAUNCH".into(), "2".into());
        env.insert(
            "HOME".into(),
            place.dir.join("next-home").display().to_string(),
        );
        let expected = Launch {
            bin: bin.clone(),
            env: env.clone(),
        };
        server.set_launch(bin, env);
        assert!(server.configuration_pending(&expected.bin, &expected.env));
        assert!(server.lease(&expected.bin, &expected.env).is_err());
        assert!(server.launch.lock().expect("launch").pending.is_some());
        drop(captured);
        assert!(
            server.conn_for(Some(expected.clone())).await.is_err(),
            "a new generation cannot run with the active generation's environment"
        );
        let (during, _) = server.conn().await?;
        assert_eq!(during.tool_base_env, running.tool_base_env);
        assert_eq!(
            (during.base, during.started_ms),
            (running.base.clone(), running.started_ms),
            "a run in progress keeps its serve"
        );
        drop(serving);
        let (after, _) = server.conn_for(Some(expected)).await?;
        assert_eq!(
            after.tool_base_env["HOME"],
            place.dir.join("next-home").display().to_string()
        );
        assert_ne!(
            (after.base, after.started_ms),
            (running.base, running.started_ms),
            "an idle serve takes the new launch"
        );
        server.stop().await;
        Ok(())
    }

    #[test]
    fn opencode_errors_and_model_names_read_as_failures() {
        let kind = |error: Value| failure_of(&error).kind;
        let auth = json!({"type":"provider.auth","message":"sign in"});
        assert_eq!(kind(auth), FailureKind::AuthFailed);
        let quota = json!({"type":"api","message":"slow","status":429});
        assert_eq!(kind(quota), FailureKind::Quota);
        let busy = json!({"type":"api","message":"busy","status":503});
        assert_eq!(kind(busy), FailureKind::Transport);
        let other = json!({"type":"unknown","message":"boom"});
        assert_eq!(kind(other), FailureKind::Unknown);
        assert_eq!(parse_model(" auto "), Ok(None));
        assert_eq!(
            parse_model("deepseek/deepseek-flash"),
            Ok(Some(json!({"providerID":"deepseek","id":"deepseek-flash"})))
        );
        assert_eq!(
            parse_model("flash").map_err(|failure| failure.kind),
            Err(FailureKind::NoModel)
        );
    }

    #[test]
    fn serve_settings_keep_the_endpoint_under_fixed_permissions() {
        let permission = json!({"*":"allow","question":"deny"});
        let launch = BTreeMap::from([(
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            json!({"provider":{"custom":{"npm":"@ai-sdk/openai"}},
                "permission":{"*":"ask"},"share":"auto"})
            .to_string(),
        )]);
        let settings = serve_settings(&launch);
        assert_eq!(settings["provider"]["custom"]["npm"], "@ai-sdk/openai");
        assert_eq!(settings["permission"], permission);
        assert_eq!(settings["agent"]["build"]["permission"], permission);
        assert_eq!(settings["share"], "disabled");
        assert_eq!(settings["autoupdate"], false);
        assert_eq!(serve_settings(&BTreeMap::new())["permission"], permission);
    }
}
