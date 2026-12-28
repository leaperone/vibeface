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
pub(crate) const MCP_FORWARD_RPC_TIMEOUT: Duration = Duration::from_secs(120);
const MCP_FORWARD_READ_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const MCP_FORWARD_MAX_FRAME: usize = super::MAX_BODY_BYTES + 4096;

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
        let reply = forward_mcp_rpc(&app.node, target, &forward_req, MCP_FORWARD_OAUTH_TIMEOUT)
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
    let Ok(reply) = forward_mcp_rpc(node, target, &forward_req, MCP_FORWARD_OAUTH_TIMEOUT).await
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
    let forward_req = json!({
        "op": "mcp_post",
        "token": token,
        "request": request,
    });
    let Ok(reply) = forward_mcp_rpc(&app.node, target, &forward_req, MCP_FORWARD_RPC_TIMEOUT).await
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
            let result = match params.get("arguments") {
                None | Some(Value::Null) => match call_tool(node, name, json!({})).await {
                    Ok(value) => mcp::tool_result_ok(&value),
                    Err(error) => {
                        mcp::tool_call_error(&error, crate::logging::scrub(&error.to_string()))
                    }
                },
                Some(value) if value.is_object() => {
                    match call_tool(node, name, value.clone()).await {
                        Ok(value) => mcp::tool_result_ok(&value),
                        Err(error) => {
                            mcp::tool_call_error(&error, crate::logging::scrub(&error.to_string()))
                        }
                    }
                }
                Some(_) => mcp::tool_result_err("tool arguments must be a JSON object"),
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

async fn forward_mcp_rpc(
    node: &Runtime,
    target: &str,
    request: &Value,
    timeout: Duration,
) -> anyhow::Result<Value> {
    if node.gateway_hub.is_attached(target) {
        let (result, sent) = node.gateway_hub.forward_mcp(target, request, timeout).await;
        if result.is_ok() || sent {
            return result;
        }
    }
    node.net()?
        .request(target, net::MCP, request, timeout)
        .await
}

pub(crate) async fn handle_forwarded_mcp_request(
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
    let self_id = node.identity.device_id()?;
    let access = Access::User {
        network_id: network_id.clone(),
        scope: UserScope::Network,
        device_id: self_id,
        can_manage_node: true,
        local_cookie: None,
    };
    match name {
        "vibeface_nodes" => node.rpc_mcp(access, "nodes", args).await,
        "vibeface_node_settings" => node.rpc_mcp(access, "node_settings", args).await,
        "vibeface_configure_node" => node.rpc_mcp(access, "configure_node", args).await,
        "vibeface_configure_provider" => node.rpc_mcp(access, "configure_provider", args).await,
        "vibeface_probe_providers" => node.rpc_mcp(access, "probe_providers", args).await,
        "vibeface_ticket_create" => node.rpc_mcp(access, "ticket_create", args).await,
        "vibeface_ticket_list" => node.rpc_mcp(access, "ticket_list", args).await,
        "vibeface_ticket_get" => node.rpc_mcp(access, "ticket_get", args).await,
        "vibeface_ticket_cancel" => node.rpc_mcp(access, "ticket_cancel", args).await,
        "vibeface_ticket_logs" => node.rpc_mcp(access, "ticket_logs", args).await,
        "vibeface_bot_list"
        | "vibeface_bot_create"
        | "vibeface_bot_update"
        | "vibeface_bot_get"
        | "vibeface_bot_send"
        | "vibeface_bot_decide" => {
            let (method, validated) = mcp::validate_bot_tool_call(name, args)?;
            node.rpc_mcp(access, method, validated).await
        }
        "vibeface_node_chat" => node.rpc_mcp(access, "node_chat", args).await,
        "vibeface_read_logs" => {
            let mut query = json!({});
            if let Some(obj) = args.as_object() {
                for key in [
                    "since_ms", "until_ms", "level", "source", "event", "grep", "cursor", "limit",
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
    use serde_json::json;
    use vibeface_control::mcp;

    #[test]
    fn mcp_catalog_exposes_all_20_ticket_bot_and_remote_control_tools() {
        let tools = mcp::http_tools_list_value();
        let arr = tools["tools"].as_array().expect("tools array");
        assert_eq!(arr.len(), 20);
        let names: Vec<&str> = arr.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "vibeface_nodes",
            "vibeface_node_settings",
            "vibeface_configure_node",
            "vibeface_configure_provider",
            "vibeface_probe_providers",
            "vibeface_ticket_create",
            "vibeface_ticket_list",
            "vibeface_ticket_get",
            "vibeface_ticket_cancel",
            "vibeface_ticket_logs",
            "vibeface_bot_list",
            "vibeface_bot_create",
            "vibeface_bot_update",
            "vibeface_bot_get",
            "vibeface_bot_send",
            "vibeface_bot_decide",
            "vibeface_node_chat",
            "vibeface_read_logs",
            "vibeface_create_invite",
            "vibeface_join_requests",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
        // Confirm conversation_id is completely absent from ticket_create schema
        let create = arr
            .iter()
            .find(|t| t["name"] == "vibeface_ticket_create")
            .unwrap();
        assert!(
            create["inputSchema"]["properties"]
                .get("conversation_id")
                .is_none(),
            "ticket_create must not accept conversation_id"
        );
    }

    #[test]
    fn http_mcp_bot_tool_guards_reject_unknown_fields_and_invalid_decisions() {
        assert!(
            mcp::validate_bot_tool_call("vibeface_bot_list", json!({"unexpected": true})).is_err()
        );
        assert!(
            mcp::validate_bot_tool_call(
                "vibeface_bot_create",
                json!({"call_ref": "ref-1", "name": "Ops", "api_key": "secret"})
            )
            .is_err()
        );
        assert!(
            mcp::validate_bot_tool_call(
                "vibeface_bot_update",
                json!({
                    "bot_id": "bot-1",
                    "revision": "rev-1",
                    "call_ref": "ref-2",
                    "name": "Ops",
                    "agent": "codex"
                })
            )
            .is_err()
        );
        assert!(
            mcp::validate_bot_tool_call(
                "vibeface_bot_send",
                json!({
                    "bot_id": "bot-1",
                    "content": "ping",
                    "call_ref": "ref-3",
                    "intent": "ticket"
                })
            )
            .is_ok()
        );
        assert!(
            mcp::validate_bot_tool_call(
                "vibeface_bot_decide",
                json!({
                    "bot_id": "bot-1",
                    "proposal_id": "prop-1",
                    "call_ref": "ref-4",
                    "decision": "dispatch"
                })
            )
            .is_err()
        );
    }
}
