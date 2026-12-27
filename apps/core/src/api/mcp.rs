//! External Streamable HTTP MCP endpoint (`/mcp`) with Bearer token and OAuth 2.1 PKCE support.
//!
//! Internal Cursor callbacks stay on `tool_router`'s `/mcp` listener and never touch this module.
use super::{ApiError, ApiResult, App, bearer, one_header};
use crate::{
    clock::now_ms,
    net,
    runtime::{
        Access, Runtime, UserScope,
        mcp_auth::{
            PendingAuthCode, TokenCapacityExceeded, token_device_id_for, validate_redirect_uri,
            verify_pkce_s256,
        },
    },
    triage::AnswerAuthority,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use vibeface_control::mcp;

const CSRF_COOKIE: &str = "vibeface_mcp_csrf";
const MCP_FORWARD_OAUTH_TIMEOUT: Duration = Duration::from_secs(30);
const MCP_FORWARD_RPC_TIMEOUT: Duration = Duration::from_secs(120);
const MCP_FORWARD_READ_TIMEOUT: Duration = Duration::from_secs(10);
const MCP_FORWARD_MAX_FRAME: usize = super::MAX_BODY_BYTES + 4096;

fn request_origin(app: &App, headers: &HeaderMap) -> String {
    if let Some(host) = one_header(headers, header::HOST.as_str())
        && let Some(site) = app
            .sites
            .iter()
            .find(|site| host.eq_ignore_ascii_case(&site.authority))
    {
        return site.origin.clone();
    }
    app.sites
        .first()
        .map(|site| site.origin.clone())
        .unwrap_or_else(|| app.node.config.public_url.clone())
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut cookies = one_header(headers, header::COOKIE.as_str())?
        .split(';')
        .filter_map(|cookie| cookie.trim().split_once('='))
        .filter(|(cookie_name, _)| *cookie_name == name);
    let (_, value) = cookies.next()?;
    cookies.next().is_none().then_some(value)
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn unauthorized_mcp(origin: &str) -> Response {
    let mut response = ApiError::auth().into_response();
    if let Ok(value) = HeaderValue::from_str(&format!(
        "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource\""
    )) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

fn parse_form(bytes: &[u8]) -> Result<HashMap<String, String>, ApiError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ApiError::bad("invalid UTF-8 form body"))?;
    let mut map = HashMap::new();
    for pair in text.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair
            .split_once('=')
            .ok_or_else(|| ApiError::bad("invalid form parameter"))?;
        let key = url_decode(k)?;
        let value = url_decode(v)?;
        map.insert(key, value);
    }
    Ok(map)
}

fn url_decode(input: &str) -> Result<String, ApiError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(ApiError::bad("invalid percent-encoding"));
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .map_err(|_| ApiError::bad("invalid percent-encoding"))?;
                let byte = u8::from_str_radix(hex, 16)
                    .map_err(|_| ApiError::bad("invalid percent-encoding"))?;
                out.push(byte);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ApiError::bad("invalid UTF-8 parameter"))
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        Json(json!({
            "error": error,
            "error_description": description,
        })),
    )
        .into_response()
}

pub(super) async fn protected_resource_metadata(
    State(app): State<App>,
    headers: HeaderMap,
) -> Json<Value> {
    let origin = request_origin(&app, &headers);
    Json(json!({
        "resource": format!("{origin}/mcp"),
        "authorization_servers": [origin],
        "bearer_methods_supported": ["header"],
        "scopes_supported": ["vibeface:mcp"],
    }))
}

pub(super) async fn authorization_server_metadata(
    State(app): State<App>,
    headers: HeaderMap,
) -> Json<Value> {
    let origin = request_origin(&app, &headers);
    Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["vibeface:mcp"],
    }))
}

#[derive(Deserialize)]
pub(super) struct RegisterRequest {
    #[serde(default)]
    client_name: String,
    redirect_uris: Vec<String>,
}

pub(super) async fn oauth_register(
    State(app): State<App>,
    Json(req): Json<RegisterRequest>,
) -> Response {
    let registered = if app.node.config.forwarding.any {
        app.node
            .register_stateless_oauth_client(&req.client_name, req.redirect_uris)
    } else {
        app.node
            .register_oauth_client(&req.client_name, req.redirect_uris)
            .await
    };
    match registered {
        Ok(client) => (
            StatusCode::CREATED,
            Json(json!({
                "client_id": client.client_id,
                "client_name": client.client_name,
                "redirect_uris": client.redirect_uris,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            })),
        )
            .into_response(),
        Err(error) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            &error.to_string(),
        ),
    }
}

#[derive(Deserialize)]
pub(super) struct AuthorizeQuery {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    code_challenge: String,
    code_challenge_method: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

fn validate_authorize_params(
    app: &App,
    client_id: &str,
    redirect_uri: &str,
    response_type: &str,
    code_challenge: &str,
    code_challenge_method: &str,
) -> ApiResult<crate::runtime::mcp_auth::OAuthClientRecord> {
    if response_type != "code" {
        return Err(ApiError::bad("response_type must be code"));
    }
    if code_challenge_method != "S256" || code_challenge.trim().is_empty() {
        return Err(ApiError::bad("PKCE code_challenge with S256 is required"));
    }
    validate_redirect_uri(redirect_uri).map_err(ApiError::bad)?;
    let client = if app.node.config.forwarding.any {
        app.node.verify_stateless_oauth_client(client_id)
    } else {
        app.node
            .find_oauth_client(client_id)
            .map_err(ApiError::bad)?
    }
    .ok_or_else(|| ApiError::bad("unknown client_id"))?;
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err(ApiError::bad(
            "redirect_uri is not registered for this client",
        ));
    }
    Ok(client)
}

pub(super) async fn oauth_authorize_get(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<AuthorizeQuery>,
) -> ApiResult<Response> {
    let client = validate_authorize_params(
        &app,
        &query.client_id,
        &query.redirect_uri,
        &query.response_type,
        &query.code_challenge,
        &query.code_challenge_method,
    )?;
    let csrf = app
        .node
        .mcp_auth
        .issue_csrf(now_ms())
        .map_err(ApiError::bad)?;
    let redirect_origin = reqwest::Url::parse(&query.redirect_uri)
        .map_err(ApiError::bad)?
        .origin()
        .ascii_serialization();
    if redirect_origin == "null" {
        return Err(ApiError::bad("redirect_uri requires an explicit origin"));
    }
    let approval_field = "<div class=\"field\"><label for=\"approval_code\">Operator approval code</label>\
<p class=\"hint\">Run <code>vibeface mcp approve-code</code> on the target Node to generate a 5-minute single-use code.</p>\
<input id=\"approval_code\" type=\"password\" name=\"approval_code\" placeholder=\"vfap_...\" autocomplete=\"off\" required autofocus></div>";
    let state_field = query
        .state
        .as_deref()
        .map(|s| {
            format!(
                "<input type=\"hidden\" name=\"state\" value=\"{}\">",
                html_escape(s)
            )
        })
        .unwrap_or_default();
    let scope_field = query
        .scope
        .as_deref()
        .map(|s| {
            format!(
                "<input type=\"hidden\" name=\"scope\" value=\"{}\">",
                html_escape(s)
            )
        })
        .unwrap_or_default();
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Authorize MCP Client</title>\
<style>\
:root{{\
color-scheme:light dark;\
--background:oklch(100% 0 0);\
--surface:oklch(100% 0 0);\
--surface-muted:oklch(97.8% 0 0);\
--foreground:oklch(15% 0 0);\
--text-secondary:oklch(46% 0 0);\
--text-muted:oklch(59% 0 0);\
--border:oklch(93.5% 0 0);\
--border-strong:oklch(82% 0 0);\
--accent:oklch(23% 0 0);\
--accent-strong:oklch(15% 0 0);\
--accent-foreground:oklch(100% 0 0);\
--shadow-floating:0 20px 48px oklch(0% 0 0 / .08),0 3px 10px oklch(0% 0 0 / .04);\
--bg-wash:linear-gradient(135deg,oklch(97.5% .016 300),oklch(98% .016 65));\
--radius-control:1.125rem;--radius-panel:1.625rem;--radius-pill:9999px;\
--control-height-md:2.75rem;\
--font-body:\"Inter Variable\",Inter,ui-sans-serif,system-ui,-apple-system,sans-serif;\
--font-mono:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;\
}}\
@media(prefers-color-scheme:dark){{:root{{\
--background:oklch(19% 0 0);\
--surface:oklch(21.5% 0 0);\
--surface-muted:oklch(26% 0 0);\
--foreground:oklch(96% 0 0);\
--text-secondary:oklch(77% 0 0);\
--text-muted:oklch(64% 0 0);\
--border:oklch(29% 0 0);\
--border-strong:oklch(40% 0 0);\
--accent:oklch(93% 0 0);\
--accent-strong:oklch(100% 0 0);\
--accent-foreground:oklch(19% 0 0);\
--shadow-floating:0 22px 55px oklch(0% 0 0 / .34);\
--bg-wash:linear-gradient(135deg,oklch(21.5% .016 300),oklch(21.5% .014 65));\
}}}}\
*,*::before,*::after{{box-sizing:border-box;}}\
body{{margin:0;min-height:100svh;display:flex;align-items:center;justify-content:center;padding:1.5rem;\
background:var(--bg-wash);color:var(--foreground);font-family:var(--font-body);font-size:.9375rem;\
line-height:1.45;letter-spacing:-.01em;-webkit-font-smoothing:antialiased;}}\
.card{{width:100%;max-width:27.5rem;background:var(--surface);border:1px solid var(--border);\
border-radius:var(--radius-panel);box-shadow:var(--shadow-floating);padding:1.75rem;}}\
.brand{{display:inline-flex;align-items:center;gap:.5rem;margin-bottom:1.25rem;\
font-size:.8125rem;font-weight:600;color:var(--text-secondary);letter-spacing:.01em;}}\
.dot{{width:.55rem;height:.55rem;border-radius:var(--radius-pill);background:var(--foreground);}}\
h1{{margin:0 0 .5rem;font-size:1.375rem;font-weight:650;letter-spacing:-.03em;line-height:1.15;}}\
.lead{{margin:0 0 1.25rem;color:var(--text-secondary);}}\
.lead strong{{color:var(--foreground);font-weight:600;}}\
.meta{{margin:0 0 1.25rem;padding:.75rem .9rem;background:var(--surface-muted);\
border:1px solid var(--border);border-radius:var(--radius-control);}}\
.meta-label{{display:block;font-size:.75rem;font-weight:500;color:var(--text-secondary);margin-bottom:.25rem;}}\
.meta code{{font-family:var(--font-mono);font-size:.8125rem;color:var(--foreground);\
word-break:break-all;overflow-wrap:anywhere;}}\
.field{{margin-bottom:1.25rem;}}\
label{{display:block;font-size:.875rem;font-weight:550;margin-bottom:.25rem;}}\
.hint{{margin:0 0 .6rem;font-size:.8125rem;color:var(--text-secondary);}}\
.hint code{{font-family:var(--font-mono);font-size:.78rem;padding:.1rem .35rem;\
background:var(--surface-muted);border:1px solid var(--border);border-radius:.4rem;color:var(--foreground);}}\
input[type=password]{{width:100%;height:var(--control-height-md);padding:0 .95rem;\
font-family:var(--font-mono);font-size:.875rem;color:var(--foreground);background:var(--surface);\
border:1px solid var(--border-strong);border-radius:var(--radius-control);outline:none;\
transition:border-color 160ms ease,box-shadow 160ms ease;}}\
input[type=password]:focus{{border-color:var(--foreground);box-shadow:0 0 0 3px oklch(50% 0 0 / .14);}}\
.actions{{display:flex;flex-direction:row-reverse;gap:.625rem;}}\
button{{flex:1;height:var(--control-height-md);border-radius:var(--radius-pill);\
font-family:var(--font-body);font-size:.875rem;font-weight:600;letter-spacing:-.01em;\
cursor:pointer;transition:background-color 160ms ease,opacity 160ms ease,border-color 160ms ease;}}\
.primary{{border:1px solid transparent;background:var(--accent);color:var(--accent-foreground);}}\
.primary:hover{{background:var(--accent-strong);}}\
.secondary{{border:1px solid var(--border-strong);background:var(--surface);color:var(--foreground);}}\
.secondary:hover{{background:var(--surface-muted);}}\
</style></head>\
<body><main class=\"card\">\
<div class=\"brand\"><span class=\"dot\" aria-hidden=\"true\"></span>Vibeface</div>\
<h1>Authorize MCP Client</h1>\
<p class=\"lead\"><strong>{}</strong> requests MCP access to this Vibeface Node.</p>\
<div class=\"meta\"><span class=\"meta-label\">Redirect URI</span><code>{}</code></div>\
<form method=\"post\" action=\"/oauth/authorize\">\
<input type=\"hidden\" name=\"client_id\" value=\"{}\">\
<input type=\"hidden\" name=\"redirect_uri\" value=\"{}\">\
<input type=\"hidden\" name=\"response_type\" value=\"code\">\
<input type=\"hidden\" name=\"code_challenge\" value=\"{}\">\
<input type=\"hidden\" name=\"code_challenge_method\" value=\"S256\">\
<input type=\"hidden\" name=\"csrf\" value=\"{}\">\
{state_field}{scope_field}{approval_field}\
<div class=\"actions\">\
<button class=\"primary\" type=\"submit\" name=\"decision\" value=\"approve\">Approve</button>\
<button class=\"secondary\" type=\"submit\" name=\"decision\" value=\"deny\" formnovalidate>Deny</button>\
</div>\
</form></main></body></html>",
        html_escape(&client.client_name),
        html_escape(&query.redirect_uri),
        html_escape(&query.client_id),
        html_escape(&query.redirect_uri),
        html_escape(&query.code_challenge),
        html_escape(&csrf),
    );
    let mut response = Html(html).into_response();
    let secure = request_origin(&app, &headers).starts_with("https://");
    let cookie = if secure {
        format!(
            "{CSRF_COOKIE}={csrf}; HttpOnly; SameSite=Lax; Secure; Path=/oauth/authorize; Max-Age=600"
        )
    } else {
        format!("{CSRF_COOKIE}={csrf}; HttpOnly; SameSite=Lax; Path=/oauth/authorize; Max-Age=600")
    };
    // Allow HTTPS redirect chains (e.g. www. -> apex 308) while keeping exact URI checks server-side.
    let response_csp = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'self' https: http://localhost:* http://127.0.0.1:* http://[::1]:*";
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(response_csp).map_err(ApiError::bad)?,
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(ApiError::bad)?,
    );
    Ok(response)
}

pub(super) async fn oauth_authorize_post(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let form = parse_form(&body)?;
    let get = |k: &str| form.get(k).map(String::as_str).unwrap_or_default();
    let client_id = get("client_id");
    let redirect_uri = get("redirect_uri");
    let response_type = get("response_type");
    let code_challenge = get("code_challenge");
    let code_challenge_method = get("code_challenge_method");
    let client = validate_authorize_params(
        &app,
        client_id,
        redirect_uri,
        response_type,
        code_challenge,
        code_challenge_method,
    )?;

    let csrf_form = get("csrf");
    let csrf_cookie = cookie_value(&headers, CSRF_COOKIE).unwrap_or_default();
    let now = now_ms();
    if csrf_form.is_empty()
        || !crate::net::same_token(csrf_form, csrf_cookie)
        || !app.node.mcp_auth.consume_csrf(csrf_form, now)
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "invalid or expired CSRF token".into(),
        ));
    }

    let secure = request_origin(&app, &headers).starts_with("https://");
    let clear_csrf = if secure {
        "vibeface_mcp_csrf=; HttpOnly; SameSite=Lax; Secure; Path=/oauth/authorize; Max-Age=0"
    } else {
        "vibeface_mcp_csrf=; HttpOnly; SameSite=Lax; Path=/oauth/authorize; Max-Age=0"
    };

    if get("decision") != "approve" {
        let mut target = reqwest::Url::parse(redirect_uri).map_err(ApiError::bad)?;
        target
            .query_pairs_mut()
            .append_pair("error", "access_denied");
        if let Some(state) = form.get("state").filter(|s| !s.is_empty()) {
            target.query_pairs_mut().append_pair("state", state);
        }
        let mut response = Redirect::to(target.as_str()).into_response();
        response
            .headers_mut()
            .insert(header::SET_COOKIE, HeaderValue::from_static(clear_csrf));
        return Ok(response);
    }

    let approval_code = get("approval_code").trim();
    let Some(target) = token_device_id_for(approval_code, &["vfap"]) else {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "valid single-use operator approval code required (run: vibeface mcp approve-code)"
                .into(),
        ));
    };
    let self_id = app.node.identity.device_id().map_err(ApiError::bad)?;
    let code = if app.node.config.forwarding.any || target != self_id {
        if app.node.config.forwarding.any && target == self_id {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "a public node cannot authorize personal MCP access".into(),
            ));
        }
        authorize_mcp_forward(&app.node, target)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::FORBIDDEN,
                    "target node is not allowed for this gateway".into(),
                )
            })?;
        let forward_req = json!({
            "op": "oauth_authorize",
            "approval_code": approval_code,
            "client_id": client.client_id,
            "client_name": client.client_name,
            "redirect_uris": client.redirect_uris,
            "redirect_uri": redirect_uri,
            "code_challenge": code_challenge,
            "code_challenge_method": code_challenge_method,
            "scope": form.get("scope").cloned().filter(|s| !s.is_empty()),
        });
        let reply = app
            .node
            .net()
            .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "node network unavailable".into()))?
            .request(target, net::MCP, &forward_req, MCP_FORWARD_OAUTH_TIMEOUT)
            .await
            .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "target node is unreachable".into()))?;
        match reply["status"].as_u64() {
            Some(200) => reply["code"]
                .as_str()
                .ok_or_else(|| {
                    ApiError(
                        StatusCode::BAD_GATEWAY,
                        "invalid response from target node".into(),
                    )
                })?
                .to_owned(),
            Some(401) => {
                let message = reply["message"]
                    .as_str()
                    .unwrap_or("valid single-use operator approval code required (run: vibeface mcp approve-code)");
                return Err(ApiError(StatusCode::UNAUTHORIZED, message.into()));
            }
            Some(400) => {
                let message = reply["message"].as_str().unwrap_or("authorization failed");
                return Err(ApiError::bad(message));
            }
            _ => {
                return Err(ApiError(
                    StatusCode::BAD_GATEWAY,
                    "target node rejected forwarded authorization".into(),
                ));
            }
        }
    } else {
        if !app.node.mcp_auth.consume_approval_code(approval_code, now) {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "valid single-use operator approval code required (run: vibeface mcp approve-code)"
                    .into(),
            ));
        }
        app.node
            .mcp_auth
            .issue_auth_code(
                &self_id,
                PendingAuthCode {
                    client_id: client.client_id,
                    redirect_uri: redirect_uri.to_owned(),
                    code_challenge: code_challenge.to_owned(),
                    scope: form.get("scope").cloned().filter(|s| !s.is_empty()),
                    expires_at_ms: 0,
                },
                now,
            )
            .map_err(ApiError::bad)?
    };

    let mut target = reqwest::Url::parse(redirect_uri).map_err(ApiError::bad)?;
    target.query_pairs_mut().append_pair("code", &code);
    if let Some(state) = form.get("state").filter(|s| !s.is_empty()) {
        target.query_pairs_mut().append_pair("state", state);
    }
    let mut response = Redirect::to(target.as_str()).into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, HeaderValue::from_static(clear_csrf));
    Ok(response)
}

pub(super) async fn oauth_token(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let content_type = one_header(&headers, header::CONTENT_TYPE.as_str())
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    let params = match content_type {
        Some("application/json") => match serde_json::from_slice::<HashMap<String, Value>>(&body) {
            Ok(map) => map
                .into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())))
                .collect::<HashMap<_, _>>(),
            Err(_) => {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "invalid JSON");
            }
        },
        Some("application/x-www-form-urlencoded") => match parse_form(&body) {
            Ok(map) => map,
            Err(ApiError(_, msg)) => {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", &msg);
            }
        },
        _ => {
            return oauth_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "invalid_request",
                "application/x-www-form-urlencoded or application/json required",
            );
        }
    };
    let (status, body) = handle_oauth_token_request(&app.node, &params).await;
    (status, Json(body)).into_response()
}

async fn handle_oauth_token_local(
    node: &Arc<Runtime>,
    params: &HashMap<String, String>,
) -> (StatusCode, Value) {
    let get = |k: &str| params.get(k).map(String::as_str).unwrap_or_default();
    let err = |status: StatusCode, code: &str, desc: &str| {
        (status, json!({"error": code, "error_description": desc}))
    };
    match get("grant_type") {
        "authorization_code" => {
            let code = get("code");
            let redirect_uri = get("redirect_uri");
            let verifier = get("code_verifier");
            let client_id = get("client_id");
            let Some(pending) = node.mcp_auth.consume_auth_code(code, now_ms()) else {
                return err(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or expired authorization code",
                );
            };
            if pending.redirect_uri != redirect_uri
                || client_id.is_empty()
                || pending.client_id != client_id
                || !verify_pkce_s256(verifier, &pending.code_challenge)
            {
                return err(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE verification or client binding failed",
                );
            }
            let client = match node.find_oauth_client(&pending.client_id) {
                Ok(Some(c)) => c,
                _ => {
                    return err(
                        StatusCode::BAD_REQUEST,
                        "invalid_client",
                        "client no longer registered",
                    );
                }
            };
            match node.issue_oauth_token(&client).await {
                Ok((access_token, refresh_token, expires_in)) => (
                    StatusCode::OK,
                    json!({
                        "access_token": access_token,
                        "token_type": "Bearer",
                        "expires_in": expires_in,
                        "refresh_token": refresh_token,
                        "scope": pending.scope.unwrap_or_else(|| "vibeface:mcp".into()),
                    }),
                ),
                Err(error) if error.is::<TokenCapacityExceeded>() => err(
                    StatusCode::TOO_MANY_REQUESTS,
                    "temporarily_unavailable",
                    &error.to_string(),
                ),
                Err(error) => err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &error.to_string(),
                ),
            }
        }
        "refresh_token" => {
            let refresh_token = get("refresh_token");
            let client_id = params
                .get("client_id")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            match node
                .rotate_oauth_refresh_token(refresh_token, client_id)
                .await
            {
                Ok(Some((access_token, next_refresh, expires_in))) => (
                    StatusCode::OK,
                    json!({
                        "access_token": access_token,
                        "token_type": "Bearer",
                        "expires_in": expires_in,
                        "refresh_token": next_refresh,
                        "scope": "vibeface:mcp",
                    }),
                ),
                Ok(None) => err(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or revoked refresh token",
                ),
                Err(error) => err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &error.to_string(),
                ),
            }
        }
        _ => err(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "supported: authorization_code, refresh_token",
        ),
    }
}

async fn handle_oauth_token_request(
    node: &Arc<Runtime>,
    params: &HashMap<String, String>,
) -> (StatusCode, Value) {
    let get = |k: &str| params.get(k).map(String::as_str).unwrap_or_default();
    let err = |status: StatusCode, code: &str, desc: &str| {
        (status, json!({"error": code, "error_description": desc}))
    };
    let (target, forward_req) = match get("grant_type") {
        "authorization_code" => {
            let code = get("code");
            let Some(target) = token_device_id_for(code, &["vfac"]) else {
                return err(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or expired authorization code",
                );
            };
            (
                target,
                json!({
                    "op": "oauth_token",
                    "grant_type": "authorization_code",
                    "code": code,
                    "redirect_uri": get("redirect_uri"),
                    "code_verifier": get("code_verifier"),
                    "client_id": get("client_id"),
                }),
            )
        }
        "refresh_token" => {
            let refresh_token = get("refresh_token");
            let Some(target) = token_device_id_for(refresh_token, &["vfmr"]) else {
                return err(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or revoked refresh token",
                );
            };
            (
                target,
                json!({
                    "op": "oauth_token",
                    "grant_type": "refresh_token",
                    "refresh_token": refresh_token,
                    "client_id": get("client_id"),
                }),
            )
        }
        _ => {
            return err(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "supported: authorization_code, refresh_token",
            );
        }
    };
    let self_id = match node.identity.device_id() {
        Ok(id) => id,
        Err(error) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &error.to_string(),
            );
        }
    };
    if target == self_id && !node.config.forwarding.any {
        return handle_oauth_token_local(node, params).await;
    }
    if node.config.forwarding.any && target == self_id {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "a public node does not issue personal MCP tokens",
        );
    }
    if authorize_mcp_forward(node, target).await.is_err() {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "target node is not allowed for this gateway",
        );
    }
    let Ok(network) = node.net() else {
        return err(
            StatusCode::BAD_GATEWAY,
            "temporarily_unavailable",
            "node network unavailable",
        );
    };
    let Ok(reply) = network
        .request(target, net::MCP, &forward_req, MCP_FORWARD_OAUTH_TIMEOUT)
        .await
    else {
        return err(
            StatusCode::BAD_GATEWAY,
            "temporarily_unavailable",
            "target node is unreachable",
        );
    };
    let Some(code) = reply["status"].as_u64().and_then(|s| u16::try_from(s).ok()) else {
        return err(
            StatusCode::BAD_GATEWAY,
            "temporarily_unavailable",
            "invalid response from target node",
        );
    };
    let Ok(status) = StatusCode::from_u16(code) else {
        return err(
            StatusCode::BAD_GATEWAY,
            "temporarily_unavailable",
            "invalid status from target node",
        );
    };
    if !reply["body"].is_object() {
        return err(
            StatusCode::BAD_GATEWAY,
            "temporarily_unavailable",
            "invalid response body from target node",
        );
    }
    (status, reply["body"].clone())
}

pub(super) async fn mcp_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

pub(super) async fn mcp_delete() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn authorize_mcp_forward(node: &Arc<Runtime>, target_device_id: &str) -> anyhow::Result<()> {
    net::endpoint_id(target_device_id)?;
    if node.config.forwarding.any {
        return Ok(());
    }
    let network = node.network_id().await?;
    let device_id = target_device_id.to_owned();
    node.store
        .call("mcp.authorize_forward_target", move |store| {
            store.authorize_node(&network, &device_id)
        })
        .await
        .map(|_| ())
}

pub(super) async fn mcp_post(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let origin = request_origin(&app, &headers);
    let Some(token) = bearer(&headers) else {
        return unauthorized_mcp(&origin);
    };
    let Some(target) = token_device_id_for(token, &["vfm", "vfmo"]) else {
        return unauthorized_mcp(&origin);
    };
    let Ok(self_id) = app.node.identity.device_id() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "node identity unavailable"})),
        )
            .into_response();
    };
    let is_local = target == self_id && !app.node.config.forwarding.any;
    if is_local {
        if !app.node.mcp_token_valid(token) {
            return unauthorized_mcp(&origin);
        }
    } else {
        if app.node.config.forwarding.any && target == self_id {
            return unauthorized_mcp(&origin);
        }
        if authorize_mcp_forward(&app.node, target).await.is_err() {
            return unauthorized_mcp(&origin);
        }
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": "Parse error" }
                })),
            )
                .into_response();
        }
    };
    if is_local {
        let (status, maybe_body) = execute_mcp_jsonrpc(&app.node, request).await;
        return match maybe_body {
            Some(response) => (status, Json(response)).into_response(),
            None => status.into_response(),
        };
    }
    let Ok(network) = app.node.net() else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "target node is unreachable"})),
        )
            .into_response();
    };
    let forward_req = json!({
        "op": "mcp_post",
        "token": token,
        "request": request,
    });
    let Ok(reply) = network
        .request(target, net::MCP, &forward_req, MCP_FORWARD_RPC_TIMEOUT)
        .await
    else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "target node is unreachable"})),
        )
            .into_response();
    };
    match reply["status"].as_u64() {
        Some(401) => unauthorized_mcp(&origin),
        Some(202) => StatusCode::ACCEPTED.into_response(),
        Some(200) if !reply["body"].is_null() => {
            (StatusCode::OK, Json(reply["body"].clone())).into_response()
        }
        _ => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "target node is unreachable"})),
        )
            .into_response(),
    }
}

async fn execute_mcp_jsonrpc(node: &Arc<Runtime>, request: Value) -> (StatusCode, Option<Value>) {
    let Some(obj) = request.as_object() else {
        return (
            StatusCode::OK,
            Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "Invalid Request" }
            })),
        );
    };
    let jsonrpc_ok = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    let method = obj.get("method").and_then(Value::as_str);
    let raw_id = obj.get("id");
    let valid_id = raw_id.is_none_or(|id| id.is_string() || id.is_number());
    if !jsonrpc_ok || method.is_none() || !valid_id {
        let reply_id = raw_id
            .filter(|id| id.is_string() || id.is_number())
            .cloned()
            .unwrap_or(Value::Null);
        return (
            StatusCode::OK,
            Some(json!({
                "jsonrpc": "2.0",
                "id": reply_id,
                "error": { "code": -32600, "message": "Invalid Request" }
            })),
        );
    }
    let method = method.unwrap_or_default();
    if method.starts_with("notifications/") || raw_id.is_none() {
        return (StatusCode::ACCEPTED, None);
    }
    let id = raw_id.cloned().unwrap_or(Value::Null);
    let params = &request["params"];
    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": mcp::PROTOCOL_VERSION,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "vibeface",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": mcp::http_tools_list_value(),
        }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = if params["arguments"].is_object() {
                params["arguments"].clone()
            } else {
                json!({})
            };
            let result = match call_tool(node, name, args).await {
                Ok(value) => mcp::tool_result_ok(&value),
                Err(error) => mcp::tool_result_err(crate::logging::scrub(&error.to_string())),
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };
    (StatusCode::OK, Some(response))
}

impl Runtime {
    pub(crate) async fn serve_mcp_forwarded(
        self: Arc<Self>,
        connection: iroh::endpoint::Connection,
    ) -> anyhow::Result<()> {
        if self.config.forwarding.any {
            anyhow::bail!("public gateway does not execute forwarded MCP requests");
        }
        let peer = self
            .mcp_forward_limits
            .peers
            .for_peer(connection.remote_id());
        let limit = (
            self.mcp_forward_limits.open.clone(),
            peer.slots.clone(),
            MCP_FORWARD_RPC_TIMEOUT,
        );
        net::serve_streams_within_read_timeout(
            connection,
            Some(limit),
            Some(MCP_FORWARD_READ_TIMEOUT),
            MCP_FORWARD_MAX_FRAME,
            move |request: Value| {
                let node = self.clone();
                async move { handle_forwarded_mcp_request(&node, request).await }
            },
        )
        .await;
        Ok(())
    }
}

async fn handle_forwarded_mcp_request(
    node: &Arc<Runtime>,
    request: Value,
) -> anyhow::Result<Value> {
    let self_id = node.identity.device_id()?;
    match request["op"].as_str() {
        Some("oauth_authorize") => {
            let approval_code = request["approval_code"].as_str().unwrap_or_default().trim();
            if token_device_id_for(approval_code, &["vfap"]) != Some(self_id.as_str())
                || !node.mcp_auth.consume_approval_code(approval_code, now_ms())
            {
                return Ok(json!({
                    "status": 401,
                    "message": "valid single-use operator approval code required (run: vibeface mcp approve-code)"
                }));
            }
            let client_id = request["client_id"].as_str().unwrap_or_default();
            let client_name = request["client_name"].as_str().unwrap_or_default();
            let redirect_uris: Vec<String> =
                match serde_json::from_value(request["redirect_uris"].clone()) {
                    Ok(uris) => uris,
                    Err(_) => {
                        return Ok(json!({"status": 400, "message": "invalid redirect_uris"}));
                    }
                };
            let redirect_uri = request["redirect_uri"].as_str().unwrap_or_default();
            let code_challenge = request["code_challenge"].as_str().unwrap_or_default();
            let code_challenge_method = request["code_challenge_method"]
                .as_str()
                .unwrap_or_default();
            if code_challenge_method != "S256" || code_challenge.trim().is_empty() {
                return Ok(json!({
                    "status": 400,
                    "message": "PKCE code_challenge with S256 is required"
                }));
            }
            if !redirect_uris.iter().any(|u| u == redirect_uri) {
                return Ok(json!({
                    "status": 400,
                    "message": "redirect_uri is not registered for this client"
                }));
            }
            let client = match node
                .register_forwarded_oauth_client(client_id, client_name, redirect_uris)
                .await
            {
                Ok(client) => client,
                Err(error) => {
                    return Ok(json!({"status": 400, "message": error.to_string()}));
                }
            };
            let scope = request["scope"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let code = node.mcp_auth.issue_auth_code(
                &self_id,
                PendingAuthCode {
                    client_id: client.client_id,
                    redirect_uri: redirect_uri.to_owned(),
                    code_challenge: code_challenge.to_owned(),
                    scope,
                    expires_at_ms: 0,
                },
                now_ms(),
            )?;
            Ok(json!({"status": 200, "code": code}))
        }
        Some("oauth_token") => {
            let mut params = HashMap::new();
            for key in [
                "grant_type",
                "code",
                "redirect_uri",
                "code_verifier",
                "client_id",
                "refresh_token",
            ] {
                if let Some(value) = request[key].as_str() {
                    params.insert(key.to_owned(), value.to_owned());
                }
            }
            let (status, body) = handle_oauth_token_local(node, &params).await;
            Ok(json!({"status": status.as_u16(), "body": body}))
        }
        Some("mcp_post") => {
            let token = request["token"].as_str().unwrap_or_default();
            if token_device_id_for(token, &["vfm", "vfmo"]) != Some(self_id.as_str())
                || !node.mcp_token_valid(token)
            {
                return Ok(json!({"status": 401}));
            }
            let (status, maybe_body) = execute_mcp_jsonrpc(node, request["request"].clone()).await;
            Ok(match maybe_body {
                Some(body) => json!({"status": status.as_u16(), "body": body}),
                None => json!({"status": status.as_u16()}),
            })
        }
        _ => Ok(json!({"status": 400, "message": "unsupported forwarded MCP operation"})),
    }
}

async fn call_tool(node: &Arc<Runtime>, name: &str, args: Value) -> anyhow::Result<Value> {
    let network_id = node.membership_state().await?.genesis.network_id;
    let access = Access::User {
        network_id: network_id.clone(),
        scope: UserScope::Network,
    };
    match name {
        "vibeface_nodes" => node.rpc_mcp(access, "nodes", args).await,
        "vibeface_list_bots" => node.rpc_mcp(access, "bots", json!({})).await,
        "vibeface_workspace_state" => node.rpc_mcp(access, "workspace_state", args).await,
        "vibeface_open_works" => node.rpc_mcp(access, "open_works", json!({})).await,
        "vibeface_work_status" => node.rpc_mcp(access, "work_detail", args).await,
        "vibeface_conversation_history" => node.rpc_mcp(access, "conversation_history", args).await,
        "vibeface_questions" => node.rpc_mcp(access, "questions", json!({})).await,
        "vibeface_read_logs" => {
            let mut query = json!({});
            if let Some(obj) = args.as_object() {
                for key in [
                    "since_ms",
                    "until_ms",
                    "level",
                    "source",
                    "event",
                    "conversation_id",
                    "trigger",
                    "grep",
                    "cursor",
                    "limit",
                ] {
                    if let Some(val) = obj.get(key) {
                        query[key] = val.clone();
                    }
                }
                if query.get("grep").is_none()
                    && let Some(contains) = obj.get("contains")
                {
                    query["grep"] = contains.clone();
                }
            }
            let dir = node.data_dir.clone();
            tokio::task::spawn_blocking(move || crate::runtime::health::read_logs(&dir, &query))
                .await?
        }
        "vibeface_send_input" | "vibeface_workspace_command" => {
            anyhow::bail!(
                "{name} requires a client-signed Ed25519 attestation; use the CLI stdio MCP server (`vibeface mcp`)"
            );
        }
        "vibeface_answer_question" => {
            let question_id = args["question_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("question_id is required"))?;
            let text = args["text"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("text is required"))?;
            if text.trim() == crate::store::triage::IGNORED_ANSWER {
                let _work = node.maintenance.enter()?;
                if node.close_lost_question(&network_id, question_id).await? {
                    return Ok(json!({"status":"closed","question_id":question_id}));
                }
            }
            let answered = node
                .post_answer(
                    &network_id,
                    question_id,
                    text,
                    None,
                    AnswerAuthority::DecisionToken,
                )
                .await?;
            Ok(json!({
                "status": answered.0,
                "question_id": answered.1.answers,
                "message": answered.1,
                "receipt": answered.2,
            }))
        }
        "vibeface_stop_reply" => node.rpc_mcp(access, "cancel_manager", args).await,
        "vibeface_dispatch_work" => node.dispatch_client_work(&access, &args).await,
        "vibeface_stop_work" => node.rpc_mcp(access, "interrupt_work", args).await,
        "vibeface_create_invite" => {
            let _work = node.maintenance.enter()?;
            node.create_operator_invite().await
        }
        "vibeface_join_requests" => {
            let _work = node.maintenance.enter()?;
            node.operator_pending_joins().await
        }
        _ => anyhow::bail!("unknown tool: {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::{Site, browser_router},
        config::{self, Config},
        crypto::LocalIdentity,
        identity::{Genesis, Member, NetworkState},
        providers::Provider,
        runtime::Runtime,
        scheduling::{Trigger, TriggerTag, client_trigger},
        work::{RequestedWorkKind, WorkRequest, WorkSpec},
    };
    use anyhow::Result;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest as _, Sha256};
    use std::{net::SocketAddr, sync::Arc};
    use tokio::net::TcpListener;

    async fn test_node(
        label: &str,
        roots: Vec<std::path::PathBuf>,
        execution: Vec<Provider>,
    ) -> Result<(
        Arc<Runtime>,
        String,
        std::path::PathBuf,
        String,
        LocalIdentity,
    )> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts/feat-vibeface-mcp")
            .join(format!("{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.parent().unwrap())?;
        config::private_dir(&dir)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let origin = format!("http://{address}");
        let mut cfg = Config::local(address, roots, false);
        cfg.public_url = origin.clone();
        cfg.web_enabled = true;
        cfg.providers.execution = execution.into_iter().collect();
        crate::runtime::test_support::initialize_node(&dir, &cfg, &LocalIdentity::generate())?;
        let node = Arc::new(Runtime::open(&dir).await?);
        let root = LocalIdentity::generate();
        let admin = LocalIdentity::generate();
        let state = NetworkState::new(Genesis::create(
            &root,
            Member::client(&admin, "admin", true)?,
            Member::node(&node.identity, "node")?,
        )?)?;
        let network_id = state.genesis.network_id.clone();
        node.install_membership(state).await?;
        let router = browser_router(node.clone(), vec![Site::parse(&origin)?], false);
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Ok((node, origin, dir, network_id, admin))
    }

    fn pkce_pair() -> (String, String) {
        let verifier = "v".repeat(48);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        (verifier, challenge)
    }

    #[test]
    fn redirect_uri_validation_allows_loopback_http_and_https_only() {
        for ok in [
            "http://127.0.0.1:3333/callback",
            "http://localhost:8080/cb",
            "http://[::1]:9000/cb",
            "https://client.example.com/oauth/callback",
        ] {
            assert!(validate_redirect_uri(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://evil.example.com/cb",
            "javascript:alert(1)",
            "https://user:pass@example.com/cb",
            "https://example.com/cb#frag",
            "ftp://localhost/cb",
        ] {
            assert!(validate_redirect_uri(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn mcp_http_bearer_oauth_pkce_refresh_and_revoke_flow() -> Result<()> {
        let (node, origin, dir, _network_id, _admin) = test_node("oauth", vec![], vec![]).await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;

        // Unauthenticated POST /mcp returns 401 with RFC 9728 WWW-Authenticate header.
        let unauth = client
            .post(format!("{origin}/mcp"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string())
            .send()
            .await?;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let unauth_referrer = unauth
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert_eq!(unauth_referrer, "no-referrer");
        let www = unauth
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            www.contains(&format!("{origin}/.well-known/oauth-protected-resource")),
            "www-authenticate: {www}"
        );

        // GET /mcp -> 405, DELETE /mcp -> 204.
        assert_eq!(
            client.get(format!("{origin}/mcp")).send().await?.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            client
                .delete(format!("{origin}/mcp"))
                .send()
                .await?
                .status(),
            StatusCode::NO_CONTENT
        );

        // Discovery metadata.
        let prm: Value = client
            .get(format!("{origin}/.well-known/oauth-protected-resource"))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(prm["resource"], format!("{origin}/mcp"));
        let asm: Value = client
            .get(format!("{origin}/.well-known/oauth-authorization-server"))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(asm["code_challenge_methods_supported"], json!(["S256"]));

        // DCR rejects non-loopback HTTP redirect URI and accepts loopback.
        let bad_reg = client
            .post(format!("{origin}/oauth/register"))
            .json(&json!({"client_name":"Bad","redirect_uris":["http://evil.example/cb"]}))
            .send()
            .await?;
        assert_eq!(bad_reg.status(), StatusCode::BAD_REQUEST);

        let redirect_uri = "http://127.0.0.1:45678/callback";
        let reg: Value = client
            .post(format!("{origin}/oauth/register"))
            .json(&json!({"client_name":"Test Client","redirect_uris":[redirect_uri]}))
            .send()
            .await?
            .json()
            .await?;
        let client_id = reg["client_id"].as_str().unwrap().to_owned();

        // GET /oauth/authorize yields HTML consent + CSRF cookie.
        let (verifier, challenge) = pkce_pair();
        let auth_get = client
            .get(format!("{origin}/oauth/authorize"))
            .query(&[
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri),
                ("response_type", "code"),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("state", "xyz"),
            ])
            .send()
            .await?;
        assert_eq!(auth_get.status(), StatusCode::OK);
        let csrf_cookie = auth_get
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let auth_csp = auth_get
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let auth_referrer = auth_get
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        assert_eq!(auth_referrer, "same-origin");
        let html = auth_get.text().await?;
        assert!(html.contains("Test Client"));
        assert!(html.contains("name=\"approval_code\""));
        assert!(html.contains("name=\"csrf\""));
        assert!(html.contains("name=\"decision\""));
        let approve_pos = html.find("value=\"approve\"").unwrap();
        let deny_pos = html.find("value=\"deny\"").unwrap();
        assert!(
            approve_pos < deny_pos,
            "Approve must come first in DOM for Enter submit"
        );
        assert!(html.contains("formnovalidate"));

        // POST /oauth/authorize rejects bad CSRF.
        let bad_csrf = client
            .post(format!("{origin}/oauth/authorize"))
            .header(header::ORIGIN, &origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, &csrf_cookie)
            .body(format!(
                "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf=wrong&approval_code=bad&decision=approve",
                redirect_uri.replace(':', "%3A").replace('/', "%2F")
            ))
            .send()
            .await?;
        assert_eq!(bad_csrf.status(), StatusCode::FORBIDDEN);

        // Fresh CSRF + missing/wrong approval code -> 401.
        let auth_get2 = client
            .get(format!("{origin}/oauth/authorize"))
            .query(&[
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri),
                ("response_type", "code"),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
            .send()
            .await?;
        let csrf_cookie2 = auth_get2
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let csrf2 = csrf_cookie2.split_once('=').unwrap().1.to_owned();
        let bad_owner = client
            .post(format!("{origin}/oauth/authorize"))
            .header(header::ORIGIN, &origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, &csrf_cookie2)
            .body(format!(
                "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf={csrf2}&approval_code=wrong&decision=approve",
                redirect_uri.replace(':', "%3A").replace('/', "%2F")
            ))
            .send()
            .await?;
        assert_eq!(bad_owner.status(), StatusCode::UNAUTHORIZED);

        // Valid single-use operator approval code succeeds and redirects with auth code.
        let approval = node.create_mcp_approval_code()?;
        let approval_code = approval["approval_code"].as_str().unwrap();
        let auth_get3 = client
            .get(format!("{origin}/oauth/authorize"))
            .query(&[
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri),
                ("response_type", "code"),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("state", "okstate"),
            ])
            .send()
            .await?;
        let csrf_cookie3 = auth_get3
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let csrf3 = csrf_cookie3.split_once('=').unwrap().1.to_owned();
        let approved = client
            .post(format!("{origin}/oauth/authorize"))
            .header(header::ORIGIN, &origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, &csrf_cookie3)
            .body(format!(
                "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf={csrf3}&approval_code={approval_code}&state=okstate&decision=approve",
                redirect_uri.replace(':', "%3A").replace('/', "%2F")
            ))
            .send()
            .await?;
        assert_eq!(approved.status(), StatusCode::SEE_OTHER);
        let location = approved.headers().get(header::LOCATION).unwrap().to_str()?;
        let parsed = reqwest::Url::parse(location)?;
        let code = parsed
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(
            parsed.query_pairs().find(|(k, _)| k == "state").unwrap().1,
            "okstate"
        );

        // Wrong PKCE verifier fails and consumes the single-use code.
        let bad_pkce = client
            .post(format!("{origin}/oauth/token"))
            .json(&json!({
                "grant_type": "authorization_code",
                "code": code,
                "redirect_uri": redirect_uri,
                "client_id": client_id,
                "code_verifier": "w".repeat(48),
            }))
            .send()
            .await?;
        assert_eq!(bad_pkce.status(), StatusCode::BAD_REQUEST);

        // Mint a fresh code and exchange with valid PKCE verifier.
        let approval2 = node.create_mcp_approval_code()?;
        let auth_get4 = client
            .get(format!("{origin}/oauth/authorize"))
            .query(&[
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri),
                ("response_type", "code"),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
            .send()
            .await?;
        let csrf_cookie4 = auth_get4
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let csrf4 = csrf_cookie4.split_once('=').unwrap().1.to_owned();
        let approved2 = client
            .post(format!("{origin}/oauth/authorize"))
            .header(header::ORIGIN, &origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, &csrf_cookie4)
            .body(format!(
                "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf={csrf4}&approval_code={}&decision=approve",
                redirect_uri.replace(':', "%3A").replace('/', "%2F"),
                approval2["approval_code"].as_str().unwrap(),
            ))
            .send()
            .await?;
        let code2 = reqwest::Url::parse(
            approved2
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()?,
        )?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
        let token_res: Value = client
            .post(format!("{origin}/oauth/token"))
            .json(&json!({
                "grant_type": "authorization_code",
                "code": code2,
                "redirect_uri": redirect_uri,
                "client_id": client_id,
                "code_verifier": verifier,
            }))
            .send()
            .await?
            .json()
            .await?;
        let access_token = token_res["access_token"].as_str().unwrap().to_owned();
        let refresh_token = token_res["refresh_token"].as_str().unwrap().to_owned();
        assert!(access_token.starts_with("vfmo_"));

        // Use access token on /mcp for initialize, tools/list, and tools/call.
        let init_res: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(init_res["result"]["protocolVersion"], mcp::PROTOCOL_VERSION);

        let list_res: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(list_res["result"]["tools"].as_array().unwrap().len(), 14);

        // Consent GET response carries per-response CSP allowing HTTPS redirect chains.
        assert!(
            auth_csp.contains(
                "form-action 'self' https: http://localhost:* http://127.0.0.1:* http://[::1]:*"
            ),
            "unexpected CSP: {auth_csp}"
        );
        assert!(
            auth_csp.contains("frame-ancestors 'none'"),
            "unexpected CSP: {auth_csp}"
        );

        // Invalid JSON-RPC object returns -32600 instead of 202.
        let bad_rpc: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(bad_rpc["error"]["code"], -32600);

        // read_logs maps `contains` -> `grep` cleanly.
        let logs_res: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"vibeface_read_logs","arguments":{"contains":"nonexistent","limit":5}}}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(logs_res["result"]["isError"], false, "{logs_res}");

        // Client-signed-only tools fail clearly on HTTP /mcp.
        for signed_tool in ["vibeface_send_input", "vibeface_workspace_command"] {
            let err_res: Value = client
                .post(format!("{origin}/mcp"))
                .bearer_auth(&access_token)
                .json(&json!({"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":signed_tool,"arguments":{}}}))
                .send()
                .await?
                .json()
                .await?;
            assert_eq!(err_res["result"]["isError"], true, "{signed_tool}");
        }

        let nodes_res: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"vibeface_nodes","arguments":{}}}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(nodes_res["result"]["isError"], false);

        // Create invite over HTTP /mcp, submit a join using the ticket, and list it.
        let invite_res: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"vibeface_create_invite","arguments":{}}}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(invite_res["result"]["isError"], false, "{invite_res}");
        let created = &invite_res["result"]["structuredContent"];
        let invite_link = created["link"].as_str().unwrap();
        assert!(invite_link.starts_with("vibeface://join/vibeface1"));
        assert_eq!(created["single_use"], true);
        assert_eq!(created["expires_in_seconds"], 600);
        let expected_join_id = created["join_id"].as_str().unwrap().to_owned();
        let ticket = vibeface_secure::join::Ticket::from_link(invite_link).unwrap();
        let joiner = LocalIdentity::generate();
        let joiner_id = joiner.device_id()?;
        let join_nonce = crate::crypto::random_hex(32);
        let join = crate::identity::local::Join {
            secret: hex::encode(ticket.secret),
            public_key: joiner_id.clone(),
            kind: crate::identity::IdentityKind::Node,
            name: "mcp-joiner".into(),
            commit: vibeface_secure::join::join_commit(&joiner_id, &join_nonce).unwrap(),
        };
        node.store
            .call("test.mcp_join", move |store| store.join(&join, &joiner_id))
            .await?;
        let requests_res: Value = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&access_token)
            .json(&json!({"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"vibeface_join_requests","arguments":{}}}))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(requests_res["result"]["isError"], false, "{requests_res}");
        let pending = requests_res["result"]["structuredContent"]["requests"]
            .as_array()
            .unwrap();
        let entry = pending
            .iter()
            .find(|r| r["join_id"] == expected_join_id && r["status"] == "pending")
            .unwrap_or_else(|| panic!("pending requests: {pending:?}"));
        for sensitive in ["commit", "admin_nonce", "joiner_nonce", "code"] {
            assert!(
                entry.get(sensitive).is_none(),
                "HTTP MCP summary must omit {sensitive}"
            );
        }

        // Rotate refresh token: old refresh fails, new access token works.
        let rotated: Value = client
            .post(format!("{origin}/oauth/token"))
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "client_id": client_id,
            }))
            .send()
            .await?
            .json()
            .await?;
        let next_access = rotated["access_token"].as_str().unwrap().to_owned();
        let old_refresh = client
            .post(format!("{origin}/oauth/token"))
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "client_id": client_id,
            }))
            .send()
            .await?;
        assert_eq!(old_refresh.status(), StatusCode::BAD_REQUEST);

        // Revoking token immediately rejects /mcp with 401.
        let listed = node.mcp_tokens()?;
        let token_id = listed["tokens"][0]["token_id"].as_str().unwrap().to_owned();
        let revoked = node.revoke_mcp_token(&token_id).await?;
        assert_eq!(revoked["revoked"], true);
        let after_revoke = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(&next_access)
            .json(&json!({"jsonrpc":"2.0","id":4,"method":"ping"}))
            .send()
            .await?;
        assert_eq!(after_revoke.status(), StatusCode::UNAUTHORIZED);

        // Manual token works and plaintext is never stored on disk.
        let manual = node.create_mcp_token("local-test").await?;
        let manual_secret = manual["token"].as_str().unwrap();
        assert!(manual_secret.starts_with("vfm_"));
        let disk = std::fs::read_to_string(dir.join(crate::runtime::mcp_auth::MCP_TOKENS_FILE))?;
        assert!(!disk.contains(manual_secret));
        let manual_ping = client
            .post(format!("{origin}/mcp"))
            .bearer_auth(manual_secret)
            .json(&json!({"jsonrpc":"2.0","id":5,"method":"ping"}))
            .send()
            .await?;
        assert_eq!(manual_ping.status(), StatusCode::OK);

        // Ensure Trigger::Client parses & allows peer delivery.
        assert_eq!(
            Trigger::tag_of(&client_trigger("ref-1")),
            Some(TriggerTag::Client)
        );
        assert!(TriggerTag::Client.allows_peer_delivery());

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn client_dispatch_enforces_roots_and_provider_and_peer_validation() -> Result<()> {
        let allowed_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts/feat-vibeface-mcp")
            .join(format!("root-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&allowed_root)?;
        let (node, _origin, dir, network_id, admin) =
            test_node("dispatch", vec![allowed_root.clone()], vec![Provider::Pi]).await?;
        let conv = "conv-mcp-1";
        let local = node.identity.device_id()?;
        let identity = node.identity.clone();
        let net_id = network_id.clone();
        let signed = admin.attest(
            &network_id,
            conv,
            crate::model::EventBody::ConversationOwner {
                scheduler_node: local.clone(),
                epoch: 1,
                attestation: None,
                cause: None,
            },
        )?;
        let owner = crate::model::FirstOwner {
            scheduler_node: local,
            attestation: signed.attestation().cloned().expect("signed owner"),
        };
        node.store
            .call("test.create_conv", move |store| {
                store.create_conversation(&identity, &net_id, conv, "MCP", owner, 1)
            })
            .await?;

        let access = Access::User {
            network_id: network_id.clone(),
            scope: UserScope::Network,
        };
        // Disallowed root rejected.
        let outside = node
            .dispatch_client_work(
                &access,
                &json!({
                    "conversation_id": conv,
                    "call_ref": "c-outside",
                    "title": "Outside",
                    "prompt": "do work",
                    "agent": "pi",
                    "cwd": "/tmp",
                }),
            )
            .await;
        assert!(outside.is_err());

        // Disabled provider rejected.
        let disabled = node
            .dispatch_client_work(
                &access,
                &json!({
                    "conversation_id": conv,
                    "call_ref": "c-disabled",
                    "title": "Disabled",
                    "prompt": "do work",
                    "agent": "claude",
                    "cwd": allowed_root.to_string_lossy(),
                }),
            )
            .await;
        assert!(disabled.is_err());

        // Remote dispatch rejects unsupported `effort` explicitly rather than dropping it.
        let other_node = LocalIdentity::generate().device_id()?;
        let remote_effort = node
            .dispatch_client_work(
                &access,
                &json!({
                    "conversation_id": conv,
                    "call_ref": "c-effort",
                    "title": "Remote effort",
                    "prompt": "do work",
                    "target_node": other_node,
                    "agent": "pi",
                    "effort": "high",
                }),
            )
            .await;
        assert!(remote_effort.is_err());

        // Mismatched call_ref reuse is rejected by idempotency checks.
        let first_admit = node
            .accept_dispatch(
                &network_id,
                WorkRequest {
                    work_id: WorkSpec::id(conv, &client_trigger("idem-1"), "idem-1"),
                    conversation: conv.into(),
                    trigger: client_trigger("idem-1"),
                    target: node.identity.device_id()?,
                    dispatcher: node.identity.device_id()?,
                    call_ref: "idem-1".into(),
                    kind: RequestedWorkKind::Agent(Some(Provider::Pi)),
                    model: None,
                    cwd: allowed_root.to_string_lossy().into_owned(),
                    title: "First".into(),
                    prompt: "hello".into(),
                    continues: None,
                    parent: None,
                    thread: None,
                },
                &Value::Null,
            )
            .await?;
        assert!(first_admit.created);
        let retry_same = node
            .accept_dispatch(
                &network_id,
                WorkRequest {
                    work_id: WorkSpec::id(conv, &client_trigger("idem-1"), "idem-1"),
                    conversation: conv.into(),
                    trigger: client_trigger("idem-1"),
                    target: node.identity.device_id()?,
                    dispatcher: node.identity.device_id()?,
                    call_ref: "idem-1".into(),
                    kind: RequestedWorkKind::Agent(Some(Provider::Pi)),
                    model: None,
                    cwd: allowed_root.to_string_lossy().into_owned(),
                    title: "First".into(),
                    prompt: "hello".into(),
                    continues: None,
                    parent: None,
                    thread: None,
                },
                &Value::Null,
            )
            .await?;
        assert!(!retry_same.created);
        let retry_diff = node
            .accept_dispatch(
                &network_id,
                WorkRequest {
                    work_id: WorkSpec::id(conv, &client_trigger("idem-1"), "idem-1"),
                    conversation: conv.into(),
                    trigger: client_trigger("idem-1"),
                    target: node.identity.device_id()?,
                    dispatcher: node.identity.device_id()?,
                    call_ref: "idem-1".into(),
                    kind: RequestedWorkKind::Agent(Some(Provider::Pi)),
                    model: None,
                    cwd: allowed_root.to_string_lossy().into_owned(),
                    title: "First".into(),
                    prompt: "changed prompt".into(),
                    continues: None,
                    parent: None,
                    thread: None,
                },
                &Value::Null,
            )
            .await;
        assert!(retry_diff.is_err());

        // Remote PeerEnvelope validation allows Trigger::Client + RequestedWorkKind::Agent(_).
        let peer = LocalIdentity::generate().device_id()?;
        let local_id = node.identity.device_id()?;
        let trigger = client_trigger("remote-1");
        let work_id = WorkSpec::id(conv, &trigger, "remote-1");
        let spec = WorkRequest {
            work_id: work_id.clone(),
            conversation: conv.into(),
            trigger,
            target: local_id.clone(),
            dispatcher: peer.clone(),
            call_ref: "remote-1".into(),
            kind: RequestedWorkKind::Agent(Some(Provider::Pi)),
            model: None,
            cwd: allowed_root.to_string_lossy().into_owned(),
            title: "Remote".into(),
            prompt: "hi".into(),
            continues: None,
            parent: None,
            thread: None,
        };
        let payload = crate::store::admission::PeerCommand::Dispatch {
            spec: Box::new(spec),
        };
        let envelope = crate::store::admission::PeerEnvelope {
            command_id: payload.id(&network_id),
            target: format!("work:{work_id}"),
            owner_epoch: 1,
            revision: None,
            sequence: 0,
            causal_refs: vec![],
            payload,
        };
        envelope.validate(&network_id, &peer, &local_id)?;

        // Same remote Agent dispatch without Trigger::Client is still rejected.
        let bad_trigger = crate::scheduling::message_trigger("msg-1");
        let bad_work_id = WorkSpec::id(conv, &bad_trigger, "remote-2");
        let bad_payload = crate::store::admission::PeerCommand::Dispatch {
            spec: Box::new(WorkRequest {
                work_id: bad_work_id.clone(),
                conversation: conv.into(),
                trigger: bad_trigger,
                target: local_id.clone(),
                dispatcher: peer.clone(),
                call_ref: "remote-2".into(),
                kind: RequestedWorkKind::Agent(Some(Provider::Pi)),
                model: None,
                cwd: allowed_root.to_string_lossy().into_owned(),
                title: "Bad".into(),
                prompt: "hi".into(),
                continues: None,
                parent: None,
                thread: None,
            }),
        };
        let bad_envelope = crate::store::admission::PeerEnvelope {
            command_id: bad_payload.id(&network_id),
            target: format!("work:{bad_work_id}"),
            owner_epoch: 1,
            revision: None,
            sequence: 0,
            causal_refs: vec![],
            payload: bad_payload,
        };
        assert!(
            bad_envelope
                .validate(&network_id, &peer, &local_id)
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&allowed_root);
        Ok(())
    }

    #[test]
    fn token_device_id_validates_prefix_lowercase_device_and_secret() -> Result<()> {
        let device = LocalIdentity::generate().device_id()?;
        for prefix in ["vfm", "vfmo", "vfmr", "vfac", "vfap"] {
            let token = format!("{prefix}_{device}_0123abcdef");
            assert_eq!(
                crate::runtime::mcp_auth::token_device_id(&token),
                Some(device.as_str())
            );
            assert_eq!(
                token_device_id_for(&token, &[prefix]),
                Some(device.as_str())
            );
        }
        let bearer = format!("vfm_{device}_0123abcdef");
        assert_eq!(token_device_id_for(&bearer, &["vfap"]), None);
        assert_eq!(
            token_device_id_for(&format!("vfx_{device}_abcd"), &["vfm"]),
            None
        );
        assert_eq!(
            token_device_id_for(&format!("vfm_{}_abcd", device.to_uppercase()), &["vfm"]),
            None
        );
        assert_eq!(
            token_device_id_for(&format!("vfm_{device}_"), &["vfm"]),
            None
        );
        assert_eq!(token_device_id_for("vfm_short_abcd", &["vfm"]), None);
        assert_eq!(
            token_device_id_for(&format!("vfm_{device}_zz"), &["vfm"]),
            None
        );
        assert_eq!(
            token_device_id_for(&format!("vfm_{device}_{}", "a".repeat(129)), &["vfm"]),
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn public_gateway_forwards_mcp_and_oauth_without_persisting_user_state() -> Result<()> {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts/feat-vibeface-mcp");
        std::fs::create_dir_all(&root)?;

        // Personal node in network A.
        let p_dir = root.join(format!("personal-{}", uuid::Uuid::new_v4()));
        config::private_dir(&p_dir)?;
        let p_id = LocalIdentity::generate();
        let p_device = p_id.device_id()?;
        let p_listener = TcpListener::bind("127.0.0.1:0").await?;
        let p_addr = p_listener.local_addr()?;
        let p_origin = format!("http://{p_addr}");
        let mut p_cfg = Config::local(p_addr, vec![], false);
        p_cfg.public_url = p_origin.clone();
        p_cfg.web_enabled = true;
        p_cfg.network.bind = Some("127.0.0.1:0".parse()?);
        crate::runtime::test_support::initialize_node(&p_dir, &p_cfg, &p_id)?;
        let personal = Arc::new(Runtime::open(&p_dir).await?);
        let p_net_state = NetworkState::new(Genesis::create(
            &LocalIdentity::generate(),
            Member::client(&LocalIdentity::generate(), "admin", true)?,
            Member::node(&personal.identity, "personal")?,
        )?)?;
        personal.install_membership(p_net_state).await?;

        // Public gateway node in network B with forwarding.any = true and https://vibeface.dev allowed.
        let g_dir = root.join(format!("gateway-{}", uuid::Uuid::new_v4()));
        config::private_dir(&g_dir)?;
        let g_id = LocalIdentity::generate();
        let g_listener = TcpListener::bind("127.0.0.1:0").await?;
        let g_addr = g_listener.local_addr()?;
        let g_origin = format!("http://{g_addr}");
        let mut g_cfg = Config::local(g_addr, vec![], false);
        g_cfg.public_url = g_origin.clone();
        g_cfg.allowed_origins = vec!["https://vibeface.dev".into()];
        g_cfg.web_enabled = true;
        g_cfg.forwarding.any = true;
        g_cfg.network.bind = Some("127.0.0.1:0".parse()?);
        crate::runtime::test_support::initialize_node(&g_dir, &g_cfg, &g_id)?;
        let gateway = Arc::new(Runtime::open(&g_dir).await?);
        let g_net_state = NetworkState::new(Genesis::create(
            &LocalIdentity::generate(),
            Member::client(&LocalIdentity::generate(), "gw-admin", true)?,
            Member::node(&gateway.identity, "gateway")?,
        )?)?;
        gateway.install_membership(g_net_state).await?;

        let g_sites = vec![
            Site::parse(&g_origin)?,
            Site::parse("https://vibeface.dev")?,
        ];
        let g_router = browser_router(gateway.clone(), g_sites, false);
        let g_server = tokio::spawn(async move {
            let _ = axum::serve(
                g_listener,
                g_router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;

        // DCR on gateway returns a stateless HMAC-signed vfms_ client_id (no disk state).
        let redirect_uri = "https://grok.example.com/oauth/cb";
        let reg_res = client
            .post(format!("{g_origin}/oauth/register"))
            .header(header::HOST, "vibeface.dev")
            .header(header::ORIGIN, "https://vibeface.dev")
            .json(&json!({"client_name":"Grok Bot","redirect_uris":[redirect_uri]}))
            .send()
            .await?;
        assert_eq!(reg_res.status(), StatusCode::CREATED);
        let reg: Value = reg_res.json().await?;
        let client_id = reg["client_id"].as_str().unwrap().to_owned();
        assert!(
            client_id.starts_with("vfms_"),
            "expected vfms_ prefix: {client_id}"
        );
        assert!(
            !g_dir
                .join(crate::runtime::mcp_auth::MCP_OAUTH_CLIENTS_FILE)
                .exists()
        );

        // Tampered vfms_ client_id is rejected before showing consent.
        let (verifier, challenge) = pkce_pair();
        let tampered = format!("{client_id}x");
        let tampered_get = client
            .get(format!("{g_origin}/oauth/authorize"))
            .header(header::HOST, "vibeface.dev")
            .query(&[
                ("client_id", tampered.as_str()),
                ("redirect_uri", redirect_uri),
                ("response_type", "code"),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
            .send()
            .await?;
        assert_eq!(tampered_get.status(), StatusCode::BAD_REQUEST);

        // Simulate a public gateway restart: previously issued vfms_ client_id must still work.
        g_server.abort();
        gateway.shutdown().await;
        let gateway = Arc::new(Runtime::open(&g_dir).await?);
        let g_listener = TcpListener::bind("127.0.0.1:0").await?;
        let g_addr = g_listener.local_addr()?;
        let g_origin = format!("http://{g_addr}");
        let g_router = browser_router(
            gateway.clone(),
            vec![
                Site::parse(&g_origin)?,
                Site::parse("https://vibeface.dev")?,
            ],
            false,
        );
        let g_server = tokio::spawn(async move {
            let _ = axum::serve(
                g_listener,
                g_router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let result = async {
            personal.start_network().await?;
            gateway.start_network().await?;
            gateway.net()?.learn(&personal.net()?.addr()).await;

            // Discovery with Host: vibeface.dev returns https://vibeface.dev URLs.
            let prm: Value = client
                .get(format!("{g_origin}/.well-known/oauth-protected-resource"))
                .header(header::HOST, "vibeface.dev")
                .send()
                .await?
                .json()
                .await?;
            assert_eq!(prm["resource"], "https://vibeface.dev/mcp");
            assert_eq!(prm["authorization_servers"], json!(["https://vibeface.dev"]));

            // Consent page + approval forwarded to personal node using the pre-restart client_id.
            let auth_get = client
                .get(format!("{g_origin}/oauth/authorize"))
                .header(header::HOST, "vibeface.dev")
                .query(&[
                    ("client_id", client_id.as_str()),
                    ("redirect_uri", redirect_uri),
                    ("response_type", "code"),
                    ("code_challenge", challenge.as_str()),
                    ("code_challenge_method", "S256"),
                    ("state", "gwstate"),
                ])
                .send()
                .await?;
            assert_eq!(auth_get.status(), StatusCode::OK);
            let csrf_cookie = auth_get
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()?
                .split(';')
                .next()
                .unwrap()
                .to_owned();
            let csrf = csrf_cookie.split_once('=').unwrap().1.to_owned();

            let approval = personal.create_mcp_approval_code()?;
            let approval_code = approval["approval_code"].as_str().unwrap();
            assert!(approval_code.starts_with(&format!("vfap_{p_device}_")));

            // Wrong approval code targeting personal node returns 401 (not 502).
            let bad_approval_res = client
                .post(format!("{g_origin}/oauth/authorize"))
                .header(header::HOST, "vibeface.dev")
                .header(header::ORIGIN, "https://vibeface.dev")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, &csrf_cookie)
                .body(format!(
                    "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf={csrf}&approval_code=vfap_{p_device}_{}&state=gwstate&decision=approve",
                    redirect_uri.replace(':', "%3A").replace('/', "%2F"),
                    "0".repeat(32),
                ))
                .send()
                .await?;
            assert_eq!(bad_approval_res.status(), StatusCode::UNAUTHORIZED);

            // Re-fetch CSRF cookie after failed attempt.
            let auth_get_ok = client
                .get(format!("{g_origin}/oauth/authorize"))
                .header(header::HOST, "vibeface.dev")
                .query(&[
                    ("client_id", client_id.as_str()),
                    ("redirect_uri", redirect_uri),
                    ("response_type", "code"),
                    ("code_challenge", challenge.as_str()),
                    ("code_challenge_method", "S256"),
                    ("state", "gwstate"),
                ])
                .send()
                .await?;
            let csrf_cookie_ok = auth_get_ok
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()?
                .split(';')
                .next()
                .unwrap()
                .to_owned();
            let csrf_ok = csrf_cookie_ok.split_once('=').unwrap().1.to_owned();

            let approved = client
                .post(format!("{g_origin}/oauth/authorize"))
                .header(header::HOST, "vibeface.dev")
                .header(header::ORIGIN, "https://vibeface.dev")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, &csrf_cookie_ok)
                .body(format!(
                    "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf={csrf_ok}&approval_code={approval_code}&state=gwstate&decision=approve",
                    redirect_uri.replace(':', "%3A").replace('/', "%2F"),
                ))
                .send()
                .await?;
            assert_eq!(approved.status(), StatusCode::SEE_OTHER);

            // Reusing the consumed approval code returns 401 (not 502).
            let auth_get_replay = client
                .get(format!("{g_origin}/oauth/authorize"))
                .header(header::HOST, "vibeface.dev")
                .query(&[
                    ("client_id", client_id.as_str()),
                    ("redirect_uri", redirect_uri),
                    ("response_type", "code"),
                    ("code_challenge", challenge.as_str()),
                    ("code_challenge_method", "S256"),
                ])
                .send()
                .await?;
            let csrf_cookie_replay = auth_get_replay
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()?
                .split(';')
                .next()
                .unwrap()
                .to_owned();
            let csrf_replay = csrf_cookie_replay.split_once('=').unwrap().1.to_owned();
            let replayed = client
                .post(format!("{g_origin}/oauth/authorize"))
                .header(header::HOST, "vibeface.dev")
                .header(header::ORIGIN, "https://vibeface.dev")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, &csrf_cookie_replay)
                .body(format!(
                    "client_id={client_id}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&csrf={csrf_replay}&approval_code={approval_code}&decision=approve",
                    redirect_uri.replace(':', "%3A").replace('/', "%2F"),
                ))
                .send()
                .await?;
            assert_eq!(replayed.status(), StatusCode::UNAUTHORIZED);
            let location = approved.headers().get(header::LOCATION).unwrap().to_str()?;
            let code = reqwest::Url::parse(location)?
                .query_pairs()
                .find(|(k, _)| k == "code")
                .unwrap()
                .1
                .into_owned();
            assert!(code.starts_with(&format!("vfac_{p_device}_")));

            // Token exchange forwarded to personal node.
            let token_res: Value = client
                .post(format!("{g_origin}/oauth/token"))
                .header(header::HOST, "vibeface.dev")
                .header(header::ORIGIN, "https://vibeface.dev")
                .json(&json!({
                    "grant_type": "authorization_code",
                    "code": code,
                    "redirect_uri": redirect_uri,
                    "client_id": client_id,
                    "code_verifier": verifier,
                }))
                .send()
                .await?
                .json()
                .await?;
            let access_token = token_res["access_token"].as_str().unwrap().to_owned();
            let refresh_token = token_res["refresh_token"].as_str().unwrap().to_owned();
            assert!(access_token.starts_with(&format!("vfmo_{p_device}_")));
            assert!(refresh_token.starts_with(&format!("vfmr_{p_device}_")));

            // Gateway wrote zero user token/client state to disk.
            assert!(!g_dir.join(crate::runtime::mcp_auth::MCP_OAUTH_CLIENTS_FILE).exists());
            assert!(!g_dir.join(crate::runtime::mcp_auth::MCP_TOKENS_FILE).exists());

            // Forwarded POST /mcp calls reach personal node.
            let init_res: Value = client
                .post(format!("{g_origin}/mcp"))
                .header(header::HOST, "vibeface.dev")
                .bearer_auth(&access_token)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
                .send()
                .await?
                .json()
                .await?;
            assert_eq!(init_res["result"]["protocolVersion"], mcp::PROTOCOL_VERSION);

            let nodes_res: Value = client
                .post(format!("{g_origin}/mcp"))
                .header(header::HOST, "vibeface.dev")
                .bearer_auth(&access_token)
                .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"vibeface_nodes","arguments":{}}}))
                .send()
                .await?
                .json()
                .await?;
            assert_eq!(nodes_res["result"]["isError"], false, "{nodes_res}");

            // Rotate refresh token through gateway.
            let rotated: Value = client
                .post(format!("{g_origin}/oauth/token"))
                .header(header::HOST, "vibeface.dev")
                .header(header::ORIGIN, "https://vibeface.dev")
                .json(&json!({
                    "grant_type": "refresh_token",
                    "refresh_token": refresh_token,
                    "client_id": client_id,
                }))
                .send()
                .await?
                .json()
                .await?;
            let next_access = rotated["access_token"].as_str().unwrap().to_owned();
            assert!(next_access.starts_with(&format!("vfmo_{p_device}_")));

            // Revoke on personal node -> gateway returns 401.
            let token_id = personal.mcp_tokens()?["tokens"][0]["token_id"]
                .as_str()
                .unwrap()
                .to_owned();
            personal.revoke_mcp_token(&token_id).await?;
            let after_revoke = client
                .post(format!("{g_origin}/mcp"))
                .header(header::HOST, "vibeface.dev")
                .bearer_auth(&next_access)
                .json(&json!({"jsonrpc":"2.0","id":3,"method":"ping"}))
                .send()
                .await?;
            assert_eq!(after_revoke.status(), StatusCode::UNAUTHORIZED);

            // Manual token minted on personal node works via gateway.
            let manual = personal.create_mcp_token("grok-manual").await?;
            let manual_secret = manual["token"].as_str().unwrap();
            assert!(manual_secret.starts_with(&format!("vfm_{p_device}_")));
            let manual_ping = client
                .post(format!("{g_origin}/mcp"))
                .header(header::HOST, "vibeface.dev")
                .bearer_auth(manual_secret)
                .json(&json!({"jsonrpc":"2.0","id":4,"method":"ping"}))
                .send()
                .await?;
            assert_eq!(manual_ping.status(), StatusCode::OK);

            // A non-public peer node refuses to forward MCP to a node outside its network.
            let stranger_denied = authorize_mcp_forward(&personal, &g_id.device_id()?).await;
            assert!(stranger_denied.is_err());

            Ok::<_, anyhow::Error>(())
        }
        .await;

        g_server.abort();
        for node in [&personal, &gateway] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(&p_dir);
        let _ = std::fs::remove_dir_all(&g_dir);
        result
    }
}
