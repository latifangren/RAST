//! Static file server + loopback HTTP reverse proxy for Sandbox previews and `/app/<slug>`.

use std::path::{Component, Path};

use axum::{
    body::Body,
    extract::Request,
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use super::{detect_project, resolve_project_dir, SandboxProject};
use crate::state::AppState;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

pub async fn serve_project_request(
    state: &AppState,
    project: &SandboxProject,
    subpath: &str,
    request: Request,
    base_prefix: &str,
) -> Response {
    if let Some(port) = state.studio.active_port(&project.id) {
        return proxy_to_loopback(port, subpath, request).await;
    }

    let dir = match resolve_project_dir(state, project).await {
        Ok(d) => d,
        Err(e) => return e.into_response(),
    };
    let detected = detect_project(&dir);
    let effective_mode = if project.mode == "auto" {
        detected.mode.as_str()
    } else {
        project.mode.as_str()
    };

    if effective_mode == "server" {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!(
                "<!doctype html><meta charset=utf-8><title>{}</title>\
                 <style>body{{font:15px/1.6 system-ui;background:#0e1217;color:#e5ebf3;display:grid;place-items:center;min-height:100vh;margin:0}}\
                 .card{{max-width:460px;padding:24px 28px;border:1px solid #253041;border-radius:14px;background:#141a23}}\
                 code{{background:#1e2633;padding:2px 6px;border-radius:6px}}</style>\
                 <div class=card><h2>{}</h2><p>This project runs in <code>server</code> mode and is currently stopped. \
                 Start it from <strong>Sandbox Studio</strong> to bring it online.</p></div>",
                html_escape(&project.name),
                html_escape(&project.name),
            ),
        )
            .into_response();
    }

    let root = if !project.public_dir.is_empty() {
        dir.join(&project.public_dir)
    } else if !detected.public_dir.is_empty() {
        dir.join(&detected.public_dir)
    } else {
        dir.clone()
    };

    serve_static_from_dir(&dir, &root, subpath, base_prefix).await
}

/// Serve `subpath` from `root`, a folder of the project at `project_dir`.
/// The project folder is the anchor: a public folder (or any part of its
/// path) that is a link out of the project serves nothing.
async fn serve_static_from_dir(
    project_dir: &Path,
    root: &Path,
    subpath: &str,
    base_prefix: &str,
) -> Response {
    let rel = subpath.trim_start_matches('/');
    let mut target = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => target.push(part),
            Component::CurDir => {}
            _ => return (StatusCode::BAD_REQUEST, "invalid path").into_response(),
        }
    }

    let (Ok(canon_project), Ok(canon_root)) = (
        tokio::fs::canonicalize(project_dir).await,
        tokio::fs::canonicalize(root).await,
    ) else {
        return (StatusCode::NOT_FOUND, "project directory not found").into_response();
    };
    if !canon_root.starts_with(&canon_project) {
        return (
            StatusCode::NOT_FOUND,
            "the public folder is outside the project",
        )
            .into_response();
    }

    if target.is_dir() {
        target = target.join("index.html");
    }

    let chosen = match tokio::fs::canonicalize(&target).await {
        Ok(p) if p.starts_with(&canon_root) && p.is_file() => p,
        _ => {
            let looks_like_asset = rel
                .rsplit('/')
                .next()
                .is_some_and(|last| last.contains('.'));
            // The page apps fall back to, held to the same rule: a link
            // named index.html serves nothing from outside.
            match tokio::fs::canonicalize(canon_root.join("index.html")).await {
                Ok(p) if !looks_like_asset && p.starts_with(&canon_root) && p.is_file() => p,
                _ => return (StatusCode::NOT_FOUND, "file not found").into_response(),
            }
        }
    };

    let bytes = match tokio::fs::read(&chosen).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::NOT_FOUND, "cannot read file").into_response(),
    };
    let mime = mime_guess::from_path(&chosen).first_or_octet_stream();
    let is_html =
        mime.type_() == mime_guess::mime::TEXT && mime.subtype() == mime_guess::mime::HTML;

    let body = if is_html {
        let html = String::from_utf8_lossy(&bytes);
        let lower = html.to_ascii_lowercase();
        if !lower.contains("<base ") && !base_prefix.is_empty() {
            let base_tag = format!("<base href=\"{}\">", html_escape(base_prefix));
            if let Some(pos) = lower.find("<head>") {
                let mut out = String::with_capacity(html.len() + base_tag.len());
                out.push_str(&html[..pos + 6]);
                out.push_str(&base_tag);
                out.push_str(&html[pos + 6..]);
                out.into_bytes()
            } else {
                format!("{base_tag}{html}").into_bytes()
            }
        } else {
            bytes
        }
    } else {
        bytes
    };

    let mut resp = body.into_response();
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime.as_ref())
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if is_html {
            "no-cache"
        } else {
            "public, max-age=60"
        }),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    resp
}

async fn proxy_to_loopback(port: u16, subpath: &str, request: Request) -> Response {
    let stream = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("sandbox server on port {port} is not reachable: {e}"),
            )
                .into_response();
        }
    };
    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(pair) => pair,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("upstream handshake failed: {e}"),
            )
                .into_response();
        }
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let query = request
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let forward_path = if subpath.starts_with('/') {
        format!("{subpath}{query}")
    } else {
        format!("/{subpath}{query}")
    };

    let method = request.method().clone();
    let in_headers = request.headers().clone();
    let body = request.into_body();

    let mut builder = hyper::Request::builder()
        .method(method)
        .uri(forward_path)
        .header("host", format!("127.0.0.1:{port}"));
    for (name, value) in &in_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lower.as_str()) || lower == "cookie" {
            continue;
        }
        builder = builder.header(name, value);
    }
    let upstream_req = match builder.body(body) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, format!("bad request: {e}")).into_response(),
    };

    let upstream_resp = match sender.send_request(upstream_req).await {
        Ok(r) => r,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, format!("upstream error: {e}")).into_response();
        }
    };

    let status = upstream_resp.status();
    let resp_headers = upstream_resp.headers().clone();
    let resp_body = Body::new(upstream_resp.into_body());
    let mut out = Response::builder()
        .status(status)
        .body(resp_body)
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "response error").into_response());
    for (name, value) in &resp_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lower.as_str())
            || lower == "x-frame-options"
            || ORIGIN_STATE.contains(&lower.as_str())
        {
            continue;
        }
        out.headers_mut().append(name, value.clone());
    }
    out
}

/// Response headers that would change RAST's own origin for the visitor
/// (its cookies, including `rast_session`, its storage, or the reach of a
/// service worker). The app's answer arrives on RAST's origin, so these
/// never pass, as in the package-app proxy (`apphost::proxy`).
const ORIGIN_STATE: &[&str] = &[
    "set-cookie",
    "set-cookie2",
    "clear-site-data",
    "service-worker-allowed",
];

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Audit: src/studio/serve.rs:proxy_to_loopback:set-cookie-passthrough (#30)
    /// A running project's answer reaches the visitor on RAST's origin
    /// without the headers that would set RAST's cookies (a `rast_session`
    /// of the owner's choosing), clear its storage or widen a service worker.
    #[tokio::test]
    async fn a_project_server_never_sets_rasts_cookies() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\n\
                      Content-Type: text/plain\r\n\
                      Set-Cookie: rast_session=owners-token; Path=/api; HttpOnly\r\n\
                      Set-Cookie: theme=dark\r\n\
                      Clear-Site-Data: \"cookies\", \"storage\"\r\n\
                      Service-Worker-Allowed: /\r\n\
                      X-App: kept\r\n\
                      Content-Length: 5\r\n\
                      Connection: close\r\n\r\nhello",
                )
                .await
                .unwrap();
        });
        let request = Request::builder()
            .uri("/app/demo/")
            .header(header::COOKIE, "rast_session=visitors-token")
            .body(Body::empty())
            .unwrap();
        let response = proxy_to_loopback(port, "/", request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        for name in ["set-cookie", "clear-site-data", "service-worker-allowed"] {
            assert!(headers.get(name).is_none(), "{name}: {headers:?}");
        }
        assert_eq!(headers.get("x-app").unwrap(), "kept");
        assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "text/plain");
    }
}
