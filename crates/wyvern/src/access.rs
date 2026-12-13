//! Who may reach the UI when it is served beyond this machine.
//!
//! On a desktop Wyvern listens on 127.0.0.1 and nothing else can reach it. Run headless
//! (in a container, on a server) it listens on the network, and then every request but
//! the health check needs the password: HTTP Basic, so the browser asks once and sends
//! it with every request after, and the UI needs no login page of its own. Any user name
//! is accepted; only the password is checked.
//!
//! Requests that change something must also come from the UI's own page: a browser that
//! has the password cached would otherwise send it with a form posted from any other
//! site.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Clone)]
pub struct Access {
    password: Option<Arc<String>>,
}

impl Access {
    pub fn new(password: Option<String>) -> Self {
        Access { password: password.filter(|p| !p.is_empty()).map(Arc::new) }
    }
    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }
}

/// Refuse to listen beyond this machine with no password, unless told to.
pub fn check_bind(bind: &SocketAddr, access: &Access, no_auth: bool) -> anyhow::Result<()> {
    if bind.ip().is_loopback() || access.has_password() || no_auth {
        return Ok(());
    }
    anyhow::bail!(
        "refusing to serve on {bind} with no password: anyone who can reach it could run the show.\n\
         Set WYVERN_PASSWORD (or WYVERN_PASSWORD_FILE, or --password-file), or pass --no-auth \
         if the network in front of it does the checking."
    )
}

pub async fn guard(State(access): State<Access>, req: Request, next: Next) -> Response {
    if req.uri().path() == "/healthz" {
        return next.run(req).await;
    }
    if let Some(want) = &access.password {
        let given = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Basic ").or_else(|| v.strip_prefix("basic ")))
            .and_then(|b| decode64(b.trim()))
            .and_then(|raw| String::from_utf8(raw).ok())
            .and_then(|s| s.split_once(':').map(|(_, p)| p.to_string()));
        if !given.map(|g| same(g.as_bytes(), want.as_bytes())).unwrap_or(false) {
            // a little friction for anyone guessing
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            return Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(header::WWW_AUTHENTICATE, "Basic realm=\"Wyvern\", charset=\"UTF-8\"")
                .body(Body::from("Wyvern needs its password."))
                .unwrap();
        }
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) && !same_origin(&req) {
        return (StatusCode::FORBIDDEN, "Changes are only taken from Wyvern's own page.").into_response();
    }
    next.run(req).await
}

/// A browser says where a request came from; a change from another site is refused.
/// Tools that send neither header (curl, scripts) are let through: they had to have
/// the password to get here.
fn same_origin(req: &Request) -> bool {
    let h = req.headers();
    if h.get("sec-fetch-site").and_then(|v| v.to_str().ok()).map(|s| s == "cross-site" || s == "same-site").unwrap_or(false) {
        return false;
    }
    let Some(origin) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return true };
    if origin == "null" {
        return false;
    }
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let from = origin.split_once("://").map(|(_, rest)| rest).unwrap_or(origin);
    from.eq_ignore_ascii_case(host)
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut d = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        d |= (*a.get(i).unwrap_or(&0) ^ *b.get(i).unwrap_or(&0)) as usize;
    }
    d == 0
}

fn decode64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in s {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{middleware, routing::get, Router};
    use tower::ServiceExt;

    fn app(pw: Option<&str>) -> Router {
        let access = Access::new(pw.map(String::from));
        Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .route("/api/x", get(|| async { "x" }).post(|| async { "posted" }))
            .layer(middleware::from_fn_with_state(access, guard))
    }

    async fn call(app: Router, method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
        let mut b = Request::builder().method(method).uri(path).header("host", "wyvern.lan:47600");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        app.oneshot(b.body(Body::empty()).unwrap()).await.unwrap().status()
    }

    #[test]
    fn base64_reads_what_a_browser_sends() {
        assert_eq!(decode64("d3l2ZXJuOnMzY3JldA==").unwrap(), b"wyvern:s3cret");
        assert_eq!(decode64("Og").unwrap(), b":");
        assert!(decode64("not*base64").is_none());
    }

    #[tokio::test]
    async fn the_password_is_asked_for_everywhere_but_the_health_check() {
        let ok = [("authorization", "Basic d3l2ZXJuOnMzY3JldA==")]; // wyvern:s3cret
        let wrong = [("authorization", "Basic d3l2ZXJuOndyb25n")]; // wyvern:wrong
        assert_eq!(call(app(Some("s3cret")), "GET", "/healthz", &[]).await, StatusCode::OK);
        assert_eq!(call(app(Some("s3cret")), "GET", "/api/x", &[]).await, StatusCode::UNAUTHORIZED);
        assert_eq!(call(app(Some("s3cret")), "GET", "/api/x", &wrong).await, StatusCode::UNAUTHORIZED);
        assert_eq!(call(app(Some("s3cret")), "GET", "/api/x", &ok).await, StatusCode::OK);
        assert_eq!(call(app(None), "GET", "/api/x", &[]).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_change_from_another_site_is_refused() {
        let pw = ("authorization", "Basic d3l2ZXJuOnMzY3JldA==");
        let app = || app(Some("s3cret"));
        assert_eq!(call(app(), "POST", "/api/x", &[pw, ("origin", "http://wyvern.lan:47600")]).await, StatusCode::OK);
        assert_eq!(call(app(), "POST", "/api/x", &[pw]).await, StatusCode::OK, "a script sends no origin");
        assert_eq!(call(app(), "POST", "/api/x", &[pw, ("origin", "https://evil.example")]).await, StatusCode::FORBIDDEN);
        assert_eq!(call(app(), "POST", "/api/x", &[pw, ("sec-fetch-site", "cross-site")]).await, StatusCode::FORBIDDEN);
        assert_eq!(call(app(), "GET", "/api/x", &[pw, ("origin", "https://evil.example")]).await, StatusCode::OK, "reading is not a change");
    }

    #[test]
    fn the_network_needs_a_password_or_a_deliberate_no() {
        let open = Access::new(None);
        assert!(check_bind(&"127.0.0.1:47600".parse().unwrap(), &open, false).is_ok());
        assert!(check_bind(&"[::1]:47600".parse().unwrap(), &open, false).is_ok());
        assert!(check_bind(&"0.0.0.0:47600".parse().unwrap(), &open, false).is_err());
        assert!(check_bind(&"0.0.0.0:47600".parse().unwrap(), &open, true).is_ok());
        assert!(check_bind(&"0.0.0.0:47600".parse().unwrap(), &Access::new(Some("x".into())), false).is_ok());
        assert!(check_bind(&"0.0.0.0:47600".parse().unwrap(), &Access::new(Some(String::new())), false).is_err(), "an empty password is none");
    }
}
