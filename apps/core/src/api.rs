use crate::{identity::local::BootstrapCapability, runtime::Runtime};
pub(crate) mod mcp;
mod static_assets;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};
use tokio::net::TcpListener;

use static_assets::{DEFAULT_CONTENT_SECURITY_POLICY, StaticAssets};

pub(crate) const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_CLIENT_SOCKETS: usize = 256;
/// The scoped CLI posts tool calls to this private path.
pub const TOOL_PATH: &str = "/sdk.v1.SdkCustomToolCallbackService/CallCustomTool";
const MAX_DECISIONS: usize = 16;
const DECISIONS_PER_MINUTE: u32 = 12;
const OAUTH_REQUESTS_PER_MINUTE: u32 = 60;
const MAX_MCP_ACTIVE: usize = 64;
const MCP_REQUESTS_PER_MINUTE: u32 = 600;
const MAX_DECISION_SOURCES: usize = 256;
/// Non-blocking OSC 7501 terminal status observations from `vibeface watch` or `vibeface report`.
const OBSERVATIONS_STATUS: &str = "/api/observations/status";
const TRIAGE: &str = "/api/triage";
const LOG: &str = "/api/log";
/// What a page of another allowed origin may read: the Noise socket and this Node's device ID.
const CROSS_ORIGIN: [&str; 2] = ["/api/client", "/api/info"];
const TLS_HANDSHAKE: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct App {
    node: Arc<Runtime>,
    sites: Vec<Site>,
    decisions: Arc<DecisionLimit>,
    oauth: Arc<DecisionLimit>,
    mcp: Arc<DecisionLimit>,
    /// The `/api/client` connections each browser address holds, counted on `listen` alone.
    addresses: Option<crate::net::Shares>,
    assets: Option<Arc<StaticAssets>>,
    local: bool,
    external_mcp: bool,
}

impl App {
    fn new(node: Arc<Runtime>, sites: Vec<Site>, assets: Option<Arc<StaticAssets>>) -> Self {
        Self {
            node,
            sites,
            decisions: Arc::new(DecisionLimit::default()),
            oauth: Arc::new(DecisionLimit::with_limits(
                MAX_DECISIONS,
                OAUTH_REQUESTS_PER_MINUTE,
                "too many oauth requests",
            )),
            mcp: Arc::new(DecisionLimit::with_limits(
                MAX_MCP_ACTIVE,
                MCP_REQUESTS_PER_MINUTE,
                "too many mcp requests",
            )),
            addresses: None,
            assets,
            local: false,
            external_mcp: false,
        }
    }
}

struct DecisionLimit {
    active: Arc<tokio::sync::Semaphore>,
    sources: Mutex<HashMap<IpAddr, (i64, u32)>>,
    per_minute: u32,
    message: &'static str,
}

impl Default for DecisionLimit {
    fn default() -> Self {
        Self::with_limits(
            MAX_DECISIONS,
            DECISIONS_PER_MINUTE,
            "too many decision requests",
        )
    }
}

impl DecisionLimit {
    fn with_limits(max_active: usize, per_minute: u32, message: &'static str) -> Self {
        Self {
            active: Arc::new(tokio::sync::Semaphore::new(max_active)),
            sources: Mutex::new(HashMap::new()),
            per_minute,
            message,
        }
    }

    fn enter(&self, source: IpAddr, now_ms: i64) -> ApiResult<tokio::sync::OwnedSemaphorePermit> {
        // Per client address as the relay and `listen` count them: an IPv6 /56, not each host.
        let source = crate::net::client_address(source);
        let denied = || ApiError(StatusCode::TOO_MANY_REQUESTS, self.message.into());
        let permit = self
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| denied())?;
        let mut sources = self.sources.lock().map_err(|_| denied())?;
        sources.retain(|_, (start, _)| now_ms.saturating_sub(*start) < 60_000);
        if !sources.contains_key(&source) && sources.len() >= MAX_DECISION_SOURCES {
            return Err(denied());
        }
        let (_, used) = sources.entry(source).or_insert((now_ms, 0));
        if *used >= self.per_minute {
            return Err(denied());
        }
        *used += 1;
        Ok(permit)
    }
}

#[derive(Clone)]
pub(crate) struct Site {
    origin: String,
    authority: String,
    secure: bool,
    loopback: bool,
}

impl Site {
    pub(crate) fn parse(public_url: &str) -> Result<Self> {
        let url = reqwest::Url::parse(public_url).context("invalid public_url")?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "public_url must use HTTP or HTTPS"
        );
        ensure!(
            url.username().is_empty() && url.password().is_none(),
            "public_url must not contain credentials"
        );
        ensure!(
            url.path() == "/" && url.query().is_none() && url.fragment().is_none(),
            "public_url must be an origin without a path, query or fragment"
        );
        let origin = url.origin().ascii_serialization();
        let authority = origin
            .split_once("://")
            .context("public_url requires a host")?
            .1
            .to_owned();
        ensure!(!authority.is_empty(), "public_url requires a host");
        Ok(Self {
            loopback: url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }),
            origin,
            authority,
            secure: url.scheme() == "https",
        })
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, String);
type ApiResult<T> = std::result::Result<T, ApiError>;

impl ApiError {
    fn auth() -> Self {
        Self(StatusCode::UNAUTHORIZED, "authentication required".into())
    }
    fn bad(error: impl std::fmt::Display) -> Self {
        Self(StatusCode::BAD_REQUEST, error.to_string())
    }
    fn forbidden() -> Self {
        Self(StatusCode::FORBIDDEN, "request origin is invalid".into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({"error": crate::logging::scrub(&self.1)})),
        )
            .into_response()
    }
}

pub async fn serve(node: Arc<Runtime>, app_dir: Option<PathBuf>) -> Result<()> {
    let assets = app_dir.map(StaticAssets::load).transpose()?.map(Arc::new);
    let site = Site::parse(&node.config.public_url)?;
    let sites = node
        .config
        .browser_origins()?
        .into_iter()
        .map(|origin| Site::parse(&origin))
        .collect::<Result<Vec<_>>>()?;
    ensure!(!sites.is_empty(), "at least one browser origin is required");
    ensure!(
        site.secure || node.config.listen.ip().is_loopback() || node.config.allow_insecure_lan,
        "non-loopback HTTP requires allow_insecure_lan; use HTTPS for public access"
    );
    let tls = node
        .config
        .tls
        .then(|| TlsFiles::load(&node.data_dir))
        .transpose()?;
    if let Some(files) = &tls {
        tracing::info!(event = "tls.loaded", sha256 = %files.leaf, "serving the TLS certificate");
    }
    let listener = if node.config.web_enabled {
        Some(TcpListener::bind(node.config.listen).await?)
    } else {
        None
    };
    let local_listen = node.config.local_listen;
    let local_listener = TcpListener::bind(local_listen).await.with_context(|| {
        format!(
            "端口 {} 被占用，可用 --local-listen 更换",
            local_listen.port()
        )
    })?;
    let local_url = format!("http://{local_listen}");
    node.local_access
        .publish_listener(local_url.clone(), node.identity.device_id()?)?;
    let local = browser_router_with_assets(
        node.clone(),
        vec![Site::parse(&local_url)?],
        true,
        assets.clone(),
    );
    // Codex threads keep the tool URL they were created with, so the port is reused across
    // starts when free; a new port means new threads.
    let port_file = node.data_dir.join("tool-port");
    let previous = std::fs::read_to_string(&port_file)
        .ok()
        .and_then(|port| port.trim().parse::<u16>().ok());
    let tools = match previous {
        Some(port) => match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => listener,
            Err(_) => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
        },
        None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
    };
    let tool_addr = tools.local_addr()?;
    if previous != Some(tool_addr.port()) {
        std::fs::write(&port_file, tool_addr.port().to_string())?;
    }
    let tool_url = format!("http://{tool_addr}");
    let internal = tool_router(node.clone(), Site::parse(&tool_url)?);
    tokio::try_join!(
        async {
            let router = browser_router_with_assets(node.clone(), sites, false, assets.clone());
            match listener {
                Some(tcp) => serve_public(tcp, tls, router, PUBLIC).await,
                None => std::future::pending().await,
            }
        },
        async {
            axum::serve(
                local_listener,
                local.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        },
        async {
            axum::serve(
                tools,
                internal.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        }
    )?;
    Ok(())
}

/// `config::TLS_CERT`, a full chain, and `config::TLS_KEY`, as `init --tls` makes them or a
/// certificate client on the host installs and renews them. A change to either file is seen at
/// the next connection, so a renewed certificate is served without a restart.
struct TlsFiles {
    dir: PathBuf,
    loaded: Stamp,
    acceptor: tokio_rustls::TlsAcceptor,
    /// SHA-256 of the leaf certificate served.
    leaf: String,
    /// The files as they were when they last failed to load, and when that was.
    failed: Option<(Stamp, std::time::Instant)>,
}

/// Content digests are internal cache identities, including the private key's digest.
type Stamp = [[u8; 32]; 2];
/// An unchanged pair that failed to parse is tried again this often.
const TLS_RETRY: Duration = Duration::from_secs(5);

struct TlsMaterial {
    certificate: Vec<u8>,
    key: zeroize::Zeroizing<Vec<u8>>,
}

impl TlsMaterial {
    fn read(dir: &Path) -> Result<Self> {
        Ok(Self {
            certificate: std::fs::read(dir.join(crate::config::TLS_CERT))
                .context("cannot read TLS certificate")?,
            key: zeroize::Zeroizing::new(
                std::fs::read(dir.join(crate::config::TLS_KEY)).context("cannot read TLS key")?,
            ),
        })
    }

    fn stamp(&self) -> Stamp {
        use sha2::{Digest as _, Sha256};
        [
            Sha256::digest(&self.certificate).into(),
            Sha256::digest(self.key.as_slice()).into(),
        ]
    }
}

impl TlsFiles {
    fn load(dir: &Path) -> Result<Self> {
        let material = TlsMaterial::read(dir)?;
        let loaded = material.stamp();
        let (acceptor, leaf) = tls_acceptor(&material)?;
        Ok(Self {
            dir: dir.to_owned(),
            loaded,
            acceptor,
            leaf,
            failed: None,
        })
    }

    /// The acceptor for the files as they are now. A pair that does not load, such as one caught
    /// between its certificate and its key being replaced, leaves the last good one in place.
    fn current(&mut self) -> tokio_rustls::TlsAcceptor {
        let Ok(material) = TlsMaterial::read(&self.dir) else {
            return self.acceptor.clone();
        };
        let now = material.stamp();
        let due = self
            .failed
            .is_none_or(|(stamp, at)| stamp != now || at.elapsed() >= TLS_RETRY);
        if now != self.loaded && due {
            match tls_acceptor(&material) {
                Ok((acceptor, leaf)) => {
                    tracing::info!(event = "tls.reloaded", sha256 = %leaf, "serving a new TLS certificate");
                    (self.acceptor, self.leaf, self.loaded, self.failed) =
                        (acceptor, leaf, now, None);
                }
                Err(error) => {
                    if self.failed.is_none_or(|(stamp, _)| stamp != now) {
                        tracing::warn!(event = "tls.reload_failed", %error, "keeping the previous TLS certificate");
                    }
                    self.failed = Some((now, std::time::Instant::now()));
                }
            }
        }
        self.acceptor.clone()
    }
}

fn tls_acceptor(material: &TlsMaterial) -> Result<(tokio_rustls::TlsAcceptor, String)> {
    use sha2::{Digest as _, Sha256};
    use tokio_rustls::rustls::{
        self,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
    };
    let chain = CertificateDer::pem_slice_iter(&material.certificate)
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("invalid TLS certificate")?;
    let leaf = hex::encode(Sha256::digest(chain.first().context("no TLS certificate")?));
    let key = PrivateKeyDer::from_pem_slice(&material.key).context("invalid TLS key")?;
    // Refuses a key that is not the leaf certificate's.
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(chain, key)?;
    Ok((tokio_rustls::TlsAcceptor::from(Arc::new(config)), leaf))
}

/// What `listen` admits. Anyone may reach it, so each connection holds a place until it closes,
/// or until the WebSocket it became does.
#[derive(Clone, Copy)]
struct Admission {
    connections: usize,
    /// Per client address, an IPv4 address or IPv6 /56 as the relay counts them.
    per_address: NonZeroUsize,
    /// How long a connection may take to send a request head, just connected or idle after its
    /// last response.
    request_head: Duration,
}

/// Room for the official forwarding limits (32 sessions, 192 queued, 8 per address) and a
/// browser's own HTTP connections, far below the descriptors the relay and discovery service in
/// this process also need.
const PUBLIC: Admission = Admission {
    connections: 1024,
    per_address: NonZeroUsize::new(32).unwrap(),
    request_head: Duration::from_secs(20),
};

/// Serves `listen`, over TLS when `tls` is set. A connection past either limit is closed unread.
async fn serve_public(
    tcp: TcpListener,
    mut tls: Option<TlsFiles>,
    router: Router,
    admission: Admission,
) -> std::io::Result<()> {
    let places = Arc::new(tokio::sync::Semaphore::new(admission.connections));
    let addresses = crate::net::Shares::default();
    loop {
        let (stream, peer) = match tcp.accept().await {
            Ok(accepted) => accepted,
            // Out of descriptors, say; retrying at once would spin.
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(place) = places.clone().try_acquire_owned() else {
            continue;
        };
        let Some(share) = addresses.take(peer.ip(), admission.per_address) else {
            continue;
        };
        let held = (place, share);
        let acceptor = if let Some(mut files) = tls.take() {
            // One refresh at a time, with file reads and certificate validation off the executor.
            let (files, acceptor) = tokio::task::spawn_blocking(move || {
                let acceptor = files.current();
                (files, acceptor)
            })
            .await
            .map_err(std::io::Error::other)?;
            tls = Some(files);
            Some(acceptor)
        } else {
            None
        };
        let router = router.clone();
        // Handshakes run apart, so a slow client holds up no other.
        tokio::spawn(async move {
            let Some(acceptor) = acceptor else {
                return serve_connection(stream, held, peer, router, admission).await;
            };
            let accepting = tokio::time::timeout(TLS_HANDSHAKE, acceptor.accept(stream));
            if let Ok(Ok(stream)) = accepting.await {
                serve_connection(stream, held, peer, router, admission).await;
            }
        });
    }
}

async fn serve_connection<I>(
    io: I,
    held: (tokio::sync::OwnedSemaphorePermit, crate::net::Share),
    peer: SocketAddr,
    router: Router,
    admission: Admission,
) where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut request: Request<hyper::body::Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        tower_service::Service::call(&mut router.clone(), request)
    });
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(admission.request_head);
    let _ = http
        .serve_connection(
            hyper_util::rt::TokioIo::new(Admitted { io, _held: held }),
            service,
        )
        .with_upgrades()
        .await;
}

/// A connection and its admission, given back when the connection, or the WebSocket it became,
/// closes.
struct Admitted<I> {
    io: I,
    _held: (tokio::sync::OwnedSemaphorePermit, crate::net::Share),
}

impl<I: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Admitted<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<I: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Admitted<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

fn tool_router(node: Arc<Runtime>, site: Site) -> Router {
    let app = App::new(node, vec![site], None);
    Router::new()
        .route(TOOL_PATH, post(tool))
        .route("/mcp", post(mcp))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES / 2))
        .layer(middleware::from_fn_with_state(app.clone(), boundary))
        .with_state(app)
}

#[cfg(test)]
pub(crate) fn browser_router(node: Arc<Runtime>, sites: Vec<Site>, local: bool) -> Router {
    browser_router_with_assets(node, sites, local, None)
}

fn browser_router_with_assets(
    node: Arc<Runtime>,
    sites: Vec<Site>,
    local: bool,
    assets: Option<Arc<StaticAssets>>,
) -> Router {
    let mut app = App::new(node, sites, assets);
    app.local = local;
    // Anyone may reach `listen`; every connection to the local listener is this computer's.
    if !local {
        app.addresses = Some(Default::default());
    }
    let mut routes = Router::new();
    if app.node.config.web_enabled {
        app.external_mcp = true;
        routes = routes
            .route("/api/info", get(info))
            .fallback(frontend)
            .route("/api/local/setup", post(local_setup))
            .route("/api/client", get(client_gateway))
            .route("/api/gateway/attach", get(gateway_attach))
            .route("/api/decision", post(decision))
            .route(
                "/.well-known/oauth-protected-resource",
                get(mcp::protected_resource_metadata),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(mcp::protected_resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(mcp::authorization_server_metadata),
            )
            .route("/oauth/register", post(mcp::oauth_register))
            .route(
                "/oauth/authorize",
                get(mcp::oauth_authorize_get).post(mcp::oauth_authorize_post),
            )
            .route("/oauth/token", post(mcp::oauth_token))
            .route(
                "/mcp",
                post(mcp::mcp_post)
                    .get(mcp::mcp_get)
                    .delete(mcp::mcp_delete),
            );
        if local {
            routes = routes
                .route("/api/local/info", get(local_info))
                .route("/api/local/launch", post(local_launch))
                .route("/api/local/exchange", post(local_exchange))
                .route("/api/local/ws", get(local_websocket));
        }
    } else if local {
        // Headless Nodes still accept the authenticated native client on loopback.
        routes = routes.route("/api/client", get(client_gateway));
    }
    if local {
        routes = routes
            .route(OBSERVATIONS_STATUS, post(observations_status))
            .route(TRIAGE, post(triage))
            .route(LOG, post(log));
    }
    routes
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(app.clone(), boundary))
        .with_state(app)
}

async fn boundary(State(app): State<App>, request: Request, next: Next) -> Response {
    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let mut response = match check_boundary(
        &app,
        request.headers(),
        request.method(),
        request.uri().path(),
        ip,
    )
    .await
    .and_then(|()| {
        // Admission comes before maintenance or any discovery and dial work.
        let path = request.uri().path();
        if path == "/api/decision" && *request.method() == Method::POST {
            app.decisions
                .enter(
                    client_ip(
                        ip,
                        request.headers(),
                        &app.node.config.forwarding.trusted_proxies,
                    ),
                    crate::clock::now_ms(),
                )
                .map(Some)
        } else if matches!(
            path,
            "/oauth/register" | "/oauth/token" | "/oauth/authorize"
        ) && matches!(*request.method(), Method::GET | Method::POST)
        {
            app.oauth
                .enter(
                    client_ip(
                        ip,
                        request.headers(),
                        &app.node.config.forwarding.trusted_proxies,
                    ),
                    crate::clock::now_ms(),
                )
                .map(Some)
        } else if path == "/mcp"
            && app.external_mcp
            && !app.local
            && *request.method() == Method::POST
        {
            app.mcp
                .enter(
                    client_ip(
                        ip,
                        request.headers(),
                        &app.node.config.forwarding.trusted_proxies,
                    ),
                    crate::clock::now_ms(),
                )
                .map(Some)
        } else {
            Ok(None)
        }
    }) {
        Ok(_decision) => {
            let work = if matches!(
                *request.method(),
                Method::GET | Method::HEAD | Method::OPTIONS
            ) {
                Ok(None)
            } else {
                app.node.maintenance.enter().map(Some)
            };
            match work {
                Ok(_work) => next.run(request).await,
                Err(_) => ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "node is preparing an update; try again after it restarts".into(),
                )
                .into_response(),
            }
        }
        Err(error) => error.into_response(),
    };
    let headers = response.headers_mut();
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    if !headers.contains_key(header::REFERRER_POLICY) {
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            app.assets.as_ref().map_or_else(
                || HeaderValue::from_static(DEFAULT_CONTENT_SECURITY_POLICY),
                |assets| assets.content_security_policy.clone(),
            ),
        );
    }
    response
}

async fn check_boundary(
    app: &App,
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    ip: IpAddr,
) -> ApiResult<()> {
    if path == "/api/client"
        && !app.node.config.web_enabled
        && (!app.local
            || !ip.is_loopback()
            || headers.contains_key(header::ORIGIN)
            || !headers
                .get(header::UPGRADE)
                .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket")))
    {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    }
    let site = if CROSS_ORIGIN.contains(&path) && *method == Method::GET {
        // Cross-origin by design: this Node's browser origins and those of the personal
        // network's other Gateways, as their signed address records state them. A page such as
        // the official App, served elsewhere, reaches its access Node this way.
        let site = host_site(&app.sites, headers)?;
        if let Some(origin) = headers.get(header::ORIGIN) {
            let origin = one_header(headers, header::ORIGIN.as_str())
                .filter(|_| origin.to_str().is_ok())
                .ok_or_else(ApiError::forbidden)?;
            if !app
                .sites
                .iter()
                .any(|site| site.origin.eq_ignore_ascii_case(origin))
                && !app.node.member_gateway_origin(origin).await
            {
                return Err(ApiError::forbidden());
            }
        }
        site
    } else {
        check_site(&app.sites, headers)?
    };
    if !http_site_allowed(site, app.node.config.allow_insecure_lan, ip) {
        return Err(ApiError::forbidden());
    }
    if path == "/api/local/setup" {
        check_local_setup(site, headers, ip)?;
    }
    if path == OBSERVATIONS_STATUS || path == TRIAGE || path == LOG {
        check_hook(headers, ip)?;
        if app.local && !bearer(headers).is_some_and(|token| app.node.local_access.is_owner(token))
        {
            return Err(ApiError::auth());
        }
    }
    let unsafe_method = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if unsafe_method {
        let is_mcp_delete = path == "/mcp" && *method == Method::DELETE;
        if !is_mcp_delete {
            let content_type = one_header(headers, header::CONTENT_TYPE.as_str())
                .and_then(|value| value.split(';').next())
                .map(str::trim);
            let allowed_ct = match path {
                "/oauth/authorize" => content_type == Some("application/x-www-form-urlencoded"),
                "/oauth/token" => matches!(
                    content_type,
                    Some("application/x-www-form-urlencoded" | "application/json")
                ),
                _ => content_type == Some("application/json"),
            };
            if !allowed_ct {
                let message = match path {
                    "/oauth/authorize" => "application/x-www-form-urlencoded required",
                    "/oauth/token" => {
                        "application/x-www-form-urlencoded or application/json required"
                    }
                    _ => "application/json required",
                };
                return Err(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE, message.into()));
            }
        }
        let is_tool = path == TOOL_PATH
            || path == "/mcp"
            || path == "/api/local/launch"
            || path == "/api/decision";
        let is_external_mcp = path == "/mcp" && app.external_mcp;
        let is_oauth_non_browser = matches!(path, "/oauth/register" | "/oauth/token");
        let bearer_call = (is_tool && bearer(headers).is_some())
            || is_oauth_non_browser
            || is_external_mcp
            || path == OBSERVATIONS_STATUS
            || path == TRIAGE
            || path == LOG;
        if !bearer_call
            && !one_header(headers, header::ORIGIN.as_str())
                .is_some_and(|origin| site.origin.eq_ignore_ascii_case(origin))
        {
            return Err(ApiError::forbidden());
        }
    }
    Ok(())
}

fn host_site<'a>(sites: &'a [Site], headers: &HeaderMap) -> ApiResult<&'a Site> {
    let host = one_header(headers, header::HOST.as_str()).ok_or_else(ApiError::forbidden)?;
    sites
        .iter()
        .find(|site| host.eq_ignore_ascii_case(&site.authority))
        .ok_or_else(ApiError::forbidden)
}

fn check_site<'a>(sites: &'a [Site], headers: &HeaderMap) -> ApiResult<&'a Site> {
    let site = host_site(sites, headers)?;
    if headers.contains_key(header::ORIGIN)
        && !one_header(headers, header::ORIGIN.as_str())
            .is_some_and(|origin| site.origin.eq_ignore_ascii_case(origin))
    {
        return Err(ApiError::forbidden());
    }
    Ok(site)
}

fn http_site_allowed(site: &Site, allow_insecure_lan: bool, peer: IpAddr) -> bool {
    site.secure || allow_insecure_lan || peer.is_loopback()
}

fn check_local_setup(site: &Site, headers: &HeaderMap, peer: IpAddr) -> ApiResult<()> {
    if !peer.is_loopback()
        || !site.loopback
        || one_header(headers, header::ORIGIN.as_str()) != Some(site.origin.as_str())
        || headers.keys().any(|name| {
            name == "forwarded" || name == "x-real-ip" || name.as_str().starts_with("x-forwarded-")
        })
    {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

/// Terminal observations and `vibeface triage` run as local processes: a loopback peer, and no `Origin`, so no web page can post.
fn check_hook(headers: &HeaderMap, peer: IpAddr) -> ApiResult<()> {
    if !peer.is_loopback()
        || headers.contains_key(header::ORIGIN)
        || headers.keys().any(|name| {
            name == "forwarded" || name == "x-real-ip" || name.as_str().starts_with("x-forwarded-")
        })
    {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let token = one_header(headers, header::AUTHORIZATION.as_str())?.strip_prefix("Bearer ")?;
    (!token.is_empty() && token.trim() == token).then_some(token)
}

/// The boundary already refused an `Origin` this Node does not allow, so any left may read it.
async fn info(State(app): State<App>, headers: HeaderMap) -> Response {
    let mut response = Json(app.node.info()).into_response();
    if let Some(origin) = headers.get(header::ORIGIN) {
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(header::VARY, HeaderValue::from_static("origin"));
    }
    response
}

async fn local_info(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let device_id = app.node.identity.device_id().map_err(ApiError::bad)?;
    let network_id = if app.node.has_membership().await.map_err(ApiError::bad)? {
        Some(
            app.node
                .membership_state()
                .await
                .map_err(ApiError::bad)?
                .genesis
                .network_id,
        )
    } else {
        None
    };
    let local_session = network_id.as_ref().and_then(|network_id| {
        local_cookie(&headers, &device_id).and_then(|cookie| {
            app.node
                .local_access
                .session(cookie, &device_id, network_id)
                .ok()
        })
    });
    Ok(Json(
        json!({"enabled":app.node.local_access.enabled(),"has_session":local_session.is_some(),"device_id":local_session.map(|session| session.device_id),"entry":{"address":app.node.local_access.origin().map_err(ApiError::bad)?,"device_id":device_id,"local":true}}),
    ))
}

async fn local_launch(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let capability = bearer(&headers).ok_or_else(ApiError::auth)?;
    let state = app.node.membership_state().await.map_err(ApiError::bad)?;
    let device_id = app.node.identity.device_id().map_err(ApiError::bad)?;
    let token = app
        .node
        .local_access
        .issue(capability, &device_id, &state.genesis.network_id)
        .map_err(|_| ApiError::auth())?;
    Ok(Json(
        json!({"url":app.node.local_access.origin().map_err(ApiError::bad)?,"device_id":device_id,"token":token}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalExchange {
    token: String,
    node_id: String,
    device_id: String,
}

async fn local_exchange(
    State(app): State<App>,
    Json(input): Json<LocalExchange>,
) -> ApiResult<Response> {
    let device_id = app.node.identity.device_id().map_err(ApiError::bad)?;
    if input.node_id != device_id {
        return Err(ApiError::auth());
    }
    let state = app.node.membership_state().await.map_err(ApiError::bad)?;
    let cookie = app
        .node
        .local_access
        .exchange(
            &input.token,
            &device_id,
            &state.genesis.network_id,
            &input.device_id,
        )
        .map_err(|_| ApiError::auth())?;
    let mut response = Json(json!({"entry":{"address":app.node.local_access.origin().map_err(ApiError::bad)?,"device_id":device_id,"local":true},"network_id":state.genesis.network_id})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{}={cookie}; HttpOnly; SameSite=Strict; Path=/api/local; Max-Age={}",
            crate::local_access::cookie_name(&device_id),
            crate::local_access::SESSION_SECONDS
        ))
        .map_err(ApiError::bad)?,
    );
    Ok(response)
}

fn local_cookie<'a>(headers: &'a HeaderMap, device_id: &str) -> Option<&'a str> {
    let name = crate::local_access::cookie_name(device_id);
    let mut cookies = one_header(headers, header::COOKIE.as_str())?
        .split(';')
        .filter_map(|cookie| cookie.trim().split_once('='))
        .filter(|(cookie_name, _)| *cookie_name == name);
    let (_, value) = cookies.next()?;
    cookies.next().is_none().then_some(value)
}

async fn local_websocket(
    State(app): State<App>,
    headers: HeaderMap,
    websocket: WebSocketUpgrade,
) -> ApiResult<Response> {
    let device_id = app.node.identity.device_id().map_err(ApiError::bad)?;
    let cookie = local_cookie(&headers, &device_id)
        .ok_or_else(ApiError::auth)?
        .to_owned();
    let state = app.node.membership_state().await.map_err(ApiError::bad)?;
    app.node
        .local_access
        .session(&cookie, &device_id, &state.genesis.network_id)
        .map_err(|_| ApiError::auth())?;
    Ok(websocket
        .max_message_size(65535)
        .max_frame_size(65535)
        .on_upgrade(move |socket| async move {
            if let Err(error) = crate::client::serve_local(
                app.node,
                crate::client::ClientSocket::server(socket),
                cookie,
            )
            .await
            {
                tracing::debug!(%error, "local browser connection closed");
            }
        }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalSetupRequest {}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LocalSetup {
    OwnerRequired {
        initialized: bool,
    },
    Uninitialized {
        invitation: BootstrapInvitation,
    },
    Initialized {
        entry: LocalEntry,
        /// Lets a browser that never joined show this computer as removed instead of not joined.
        removed: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        local_launch: Option<LocalLaunch>,
    },
}

#[derive(Serialize)]
struct LocalLaunch {
    url: String,
    device_id: String,
    token: String,
}

#[derive(Serialize)]
struct LocalEntry {
    address: String,
    device_id: String,
}

#[derive(Serialize)]
struct BootstrapInvitation {
    url: String,
    device_id: String,
    capability: String,
}

async fn local_setup(
    State(app): State<App>,
    headers: HeaderMap,
    Json(_): Json<LocalSetupRequest>,
) -> ApiResult<Json<LocalSetup>> {
    // A public node's page opens other people's join links; its operator sets it up from
    // its access URL instead.
    if app.node.config.forwarding.any {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "a public node has no local setup".into(),
        ));
    }
    let origin = one_header(&headers, header::ORIGIN.as_str()).ok_or_else(ApiError::forbidden)?;
    let device_id = app.node.identity.device_id().map_err(ApiError::bad)?;
    let initialized = app.node.has_membership().await.map_err(ApiError::bad)?;
    let owner =
        app.local && bearer(&headers).is_some_and(|token| app.node.local_access.is_owner(token));
    if initialized {
        let state = app.node.membership_state().await.map_err(ApiError::bad)?;
        let removed = state
            .project()
            .map_err(ApiError::bad)?
            .revocation(&device_id)
            .is_some();
        let local_launch = if owner && app.node.local_access.enabled() {
            match app.node.local_access.origin() {
                Ok(url) => {
                    let token = app
                        .node
                        .local_access
                        .issue(
                            bearer(&headers).ok_or_else(ApiError::auth)?,
                            &device_id,
                            &state.genesis.network_id,
                        )
                        .map_err(ApiError::bad)?;
                    Some(LocalLaunch {
                        url,
                        device_id: device_id.clone(),
                        token,
                    })
                }
                Err(_) => None,
            }
        } else {
            None
        };
        return Ok(Json(LocalSetup::Initialized {
            entry: LocalEntry {
                address: origin.into(),
                device_id,
            },
            removed,
            local_launch,
        }));
    }
    if !owner {
        return Ok(Json(LocalSetup::OwnerRequired { initialized }));
    }
    let capability = async {
        let bytes = vibeface_bridge::platform::privatefs::read_private_bounded(
            &app.node.data_dir.join("bootstrap.json"),
            4096,
            "the bootstrap capability",
        )?;
        let capability: BootstrapCapability = serde_json::from_slice(&bytes)?;
        let verified_capability = capability.capability.clone();
        app.node
            .store
            .call("local_bootstrap_capability", move |store| {
                store.verify_bootstrap_capability(&verified_capability)
            })
            .await?;
        Ok::<_, anyhow::Error>(capability)
    }
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "local setup is unavailable; verify this Node's initialization before continuing"
                .into(),
        )
    })?;
    Ok(Json(LocalSetup::Uninitialized {
        invitation: BootstrapInvitation {
            url: origin.into(),
            device_id,
            capability: capability.capability,
        },
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ToolCallback {
    tool_name: String,
    args: Value,
    agent_id: String,
}

async fn tool(
    State(_app): State<App>,
    _headers: HeaderMap,
    Json(_input): Json<ToolCallback>,
) -> Response {
    ApiError::bad("legacy internal agent tool callback removed").into_response()
}

async fn mcp(State(_app): State<App>, _headers: HeaderMap, Json(_input): Json<Value>) -> Response {
    ApiError::bad("legacy internal cursor MCP removed; use /mcp").into_response()
}

/// Legacy OSC 7501 terminal status observations removed in the linear tickets architecture.
async fn observations_status(
    State(_app): State<App>,
    Json(_input): Json<Value>,
) -> ApiResult<Json<Value>> {
    Err(ApiError::bad(
        "terminal status observation endpoint removed; use ticket_logs",
    ))
}

/// Legacy triage endpoint removed in the linear tickets architecture.
async fn triage(State(_app): State<App>, Json(_input): Json<Value>) -> ApiResult<Json<Value>> {
    Err(ApiError::bad("triage endpoint removed"))
}

/// Records from this device: `vibeface log` for the coordination Agent or a script, and the
/// desktop app's own errors.
async fn log(State(app): State<App>, Json(input): Json<Value>) -> ApiResult<Json<Value>> {
    use crate::logging::Source;
    let source: Source = serde_json::from_value(input["source"].clone())
        .ok()
        .filter(|source| matches!(source, Source::Agent | Source::Cli | Source::Desktop))
        .ok_or_else(|| ApiError::bad("source must be agent, cli or desktop"))?;
    crate::logging::submit(
        &app.node.log_intake,
        &format!("local-{source:?}"),
        source,
        &input["records"],
        crate::clock::now_ms(),
    )
    .map(Json)
    .map_err(ApiError::bad)
}

async fn decision(
    State(_app): State<App>,
    _headers: HeaderMap,
    Json(_body): Json<Value>,
) -> ApiResult<Json<Value>> {
    Err(ApiError::bad("decision webhook endpoint removed"))
}

async fn gateway_attach(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    websocket: WebSocketUpgrade,
) -> Response {
    if !app.node.config.forwarding.any {
        return (
            StatusCode::FORBIDDEN,
            "this Node does not accept outbound gateway attaches",
        )
            .into_response();
    }
    let ip = client_ip(
        peer.ip(),
        &headers,
        &app.node.config.forwarding.trusted_proxies,
    );
    let node = app.node.clone();
    websocket
        .max_message_size(crate::net::gateway::MAX_FRAME_BYTES + 16)
        .max_frame_size(crate::net::gateway::MAX_FRAME_BYTES + 16)
        .on_upgrade(move |socket| async move {
            node.gateway_hub
                .serve_attach(node.clone(), socket, ip)
                .await;
        })
}

async fn client_gateway(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    websocket: WebSocketUpgrade,
) -> Response {
    let forwarding = &app.node.config.forwarding;
    // Taken before the shared sockets, so one address cannot hold them all.
    let share = match (&app.addresses, forwarding.per_ip) {
        (Some(addresses), Some(limit)) => {
            let client = client_ip(peer.ip(), &headers, &forwarding.trusted_proxies);
            let Some(share) = addresses.take(client, limit) else {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    "this address holds too many client connections",
                )
                    .into_response();
            };
            Some(share)
        }
        _ => None,
    };
    let Some(permit) = crate::client::try_client_slot(&crate::client::CLIENT_SOCKETS) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "too many client connections",
        )
            .into_response();
    };
    websocket
        .max_message_size(65535)
        .max_frame_size(65535)
        .on_upgrade(move |socket| async move {
            let socket = crate::client::ClientSocket::server(socket);
            if let Err(error) = crate::client::serve_gateway(app.node, socket).await {
                tracing::debug!(%error, "client connection closed");
            }
            drop((permit, share));
        })
}

/// The browser's address: what a trusted proxy's single `X-Real-IP` names, or else the peer.
fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpAddr]) -> IpAddr {
    let peer = peer.to_canonical();
    if !trusted.iter().any(|proxy| proxy.to_canonical() == peer) {
        return peer;
    }
    one_header(headers, "x-real-ip")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(peer)
}

async fn frontend(State(app): State<App>, method: Method, uri: axum::http::Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") || path.starts_with("/sdk.v1.") {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if static_assets::StaticAssets::is_unsafe_path(path)
        || path
            .split('/')
            .any(|segment| segment.starts_with('.') || matches!(segment, "_headers" | "_redirects"))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(assets) = app.assets.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path == "/" {
        return static_response(assets.shell_file(), "no-store");
    }
    if let Some(file) = assets.read(path) {
        return static_response(file, static_cache_control(path));
    }
    if path == "/assets"
        || path.starts_with("/assets/")
        || path == "/generated"
        || path.starts_with("/generated/")
        || path.rsplit('/').next().unwrap_or("").contains('.')
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    static_response(assets.shell_file(), "no-store")
}

fn static_cache_control(path: &str) -> &'static str {
    if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else if matches!(
        path,
        "/" | "/_shell.html" | "/index.html" | "/vibeface_secure.js" | "/vibeface_secure_bg.wasm"
    ) {
        "no-store"
    } else {
        "no-cache"
    }
}

fn static_response(file: static_assets::StaticFile, cache: &'static str) -> Response {
    let mut response = ([(header::CONTENT_TYPE, file.content_type)], file.body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    response
}
