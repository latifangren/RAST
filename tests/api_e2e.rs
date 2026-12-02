//! End-to-end HTTP tests: authentication, sessions, CSRF, roles and the
//! administrative API, exercised through the real Axum router with a temporary
//! database and storage tree (no mocks of the business logic).

use std::net::SocketAddr;

use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use rast::{
    api,
    auth::Role,
    config::{Config, FileConfig},
    db,
    state::AppState,
    users,
};

struct TestServer {
    _dir: tempfile::TempDir,
    state: AppState,
    app: axum::Router,
}

impl TestServer {
    async fn start() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                public_url: Some("https://rast.test".into()),
                secure_cookies: Some(false),
                setup_token_required: Some(true),
                trusted_proxies: Some(vec!["127.0.0.1/32".into()]),
                packages_check_interval_minutes: Some(0),
                ..Default::default()
            },
            |_| None,
        )
        .expect("config");
        let state = AppState::new(cfg).await.expect("state");
        let app = api::router(state.clone());
        Self {
            _dir: dir,
            state,
            app,
        }
    }

    async fn create_user(&self, username: &str, password: &str, role: Role) {
        users::create(
            &self.state.db,
            &self.state.config,
            username,
            password,
            role,
            None,
            None,
        )
        .await
        .expect("create user");
    }

    async fn user_id(&self, username: &str) -> i64 {
        sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
            .bind(username)
            .fetch_one(&self.state.db)
            .await
            .expect("user id")
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: HeaderMap,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        for (key, value) in headers.iter() {
            builder = builder.header(key, value);
        }
        let body = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&value).expect("json"))
            }
            None => Body::empty(),
        };
        let request = builder.body(body).expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
        };
        (status, headers, value)
    }

    async fn login(&self, username: &str, password: &str) -> Session {
        let (status, headers, body) = self
            .request(
                "POST",
                "/api/auth/login",
                Some(json!({"username": username, "password": password})),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "login failed: {body}");
        let cookie = headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .expect("session cookie")
            .split(';')
            .next()
            .expect("cookie pair")
            .to_string();
        let csrf = body["csrfToken"].as_str().expect("csrf token").to_string();
        let user_id = body["user"]["id"].as_i64().expect("user id");
        Session {
            cookie,
            csrf,
            user_id,
        }
    }

    /// Send a raw request body (uploads/downloads) through the real router.
    async fn request_raw(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        content_type: &str,
        headers: HeaderMap,
    ) -> (StatusCode, Vec<u8>) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_LENGTH, body.len());
        for (key, value) in headers.iter() {
            builder = builder.header(key, value);
        }
        let request = builder.body(Body::from(body)).expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec();
        (status, bytes)
    }
}

struct Session {
    cookie: String,
    csrf: String,
    user_id: i64,
}

impl Session {
    fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            self.cookie.parse().expect("valid cookie header"),
        );
        headers
    }

    fn headers_with_csrf(&self) -> HeaderMap {
        let mut headers = self.headers();
        headers.insert("x-csrf-token", self.csrf.parse().expect("csrf header"));
        headers
    }
}

const ADMIN_PASSWORD: &str = "Admin-Password-123!";
const USER_PASSWORD: &str = "User-Password-123!";

#[tokio::test]
async fn public_endpoints_work_without_auth() {
    let server = TestServer::start().await;
    let (status, _, _body) = server
        .request("GET", "/healthz", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = server
        .request("GET", "/api/bootstrap", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["product"], "RAST");
    assert_eq!(body["setupRequired"], true);
    assert_eq!(body["registrationEnabled"], false);

    // Setup is token-gated by default.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"username": "first", "password": "First-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "setup must require a token: {body}"
    );
}

#[tokio::test]
async fn setup_token_flow_creates_admin_once() {
    let server = TestServer::start().await;
    let token = api::auth::issue_setup_token(&server.state.db)
        .await
        .expect("setup token");

    let (status, _, body) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"token": token, "username": "boss", "password": "Boss-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "setup failed: {body}");
    assert_eq!(body["user"]["role"], "admin");

    // One-shot: a second attempt is rejected even with the same token.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"token": token, "username": "boss2", "password": "Boss-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn login_sets_cookie_and_requires_csrf_for_mutations() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;

    let session = server.login("admin", ADMIN_PASSWORD).await;

    // Session cookie works for reads.
    let (status, _, body) = server
        .request("GET", "/api/auth/me", None, session.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["username"], "admin");
    assert_eq!(body["user"]["role"], "admin");
    assert_eq!(body["csrfToken"], session.csrf);

    // The public bootstrap endpoint tells the SPA whether the cookie is valid,
    // so the boot path never has to probe a protected endpoint.
    let (status, _, body) = server
        .request("GET", "/api/bootstrap", None, session.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["authenticated"], true,
        "bootstrap should see the session"
    );
    let (_, _, anon) = server
        .request("GET", "/api/bootstrap", None, HeaderMap::new())
        .await;
    assert_eq!(anon["authenticated"], false);

    // Mutating without the CSRF header is rejected.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/demo"})),
            session.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Mutating with the wrong token is rejected.
    let mut wrong = session.headers();
    wrong.insert("x-csrf-token", "deadbeef".parse().expect("header"));
    let (status, _, _) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/demo"})),
            wrong,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn unauthenticated_api_requests_are_rejected() {
    let server = TestServer::start().await;
    for (method, path) in [
        ("GET", "/api/auth/me"),
        ("GET", "/api/users"),
        ("GET", "/api/logs"),
        ("GET", "/api/settings"),
        ("GET", "/api/system/info"),
        ("GET", "/api/files"),
    ] {
        let (status, _, _) = server.request(method, path, None, HeaderMap::new()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} should require authentication"
        );
    }
}

#[tokio::test]
async fn login_rate_limiting_and_bad_credentials() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;

    // Wrong password returns the same generic error as a missing user.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "admin", "password": "wrong-password-1"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["message"], "invalid username or password");

    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "nobody", "password": "wrong-password-1"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Repeated failures trip the per-account lockout / IP limiter.
    let mut saw_rate_limit = false;
    for _ in 0..12 {
        let (status, _, _) = server
            .request(
                "POST",
                "/api/auth/login",
                Some(json!({"username": "admin", "password": "wrong-password-1"})),
                HeaderMap::new(),
            )
            .await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            saw_rate_limit = true;
            break;
        }
    }
    assert!(saw_rate_limit, "login attempts were not rate limited");
}

#[tokio::test]
async fn logout_revokes_the_session() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;

    let (status, headers, _) = server
        .request(
            "POST",
            "/api/auth/logout",
            Some(json!({})),
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let cookies: Vec<String> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    assert!(
        cookies.iter().any(|c| c.contains("Max-Age=0")),
        "logout must clear the cookie"
    );

    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, session.headers())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn role_enforcement_and_user_management() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;

    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Regular users cannot access admin endpoints.
    for (method, path, body) in [
        ("GET", "/api/users", None),
        ("GET", "/api/settings", None),
        ("GET", "/api/backups", None),
        ("GET", "/api/system/info", None),
    ] {
        let (status, _, _) = server.request(method, path, body, alice.headers()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-admin must be forbidden from {method} {path}"
        );
    }

    // Admin can list users.
    let (status, _, body) = server
        .request("GET", "/api/users?page=1&perPage=10", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);

    // Create a user through the API.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({
                "username": "bob",
                "password": "Bob-Password-123!",
                "role": "user",
                "quotaBytes": 1024 * 1024 * 100
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create user failed: {body}");
    let bob_id = body["id"].as_i64().expect("bob id");
    assert_eq!(body["username"], "bob");
    assert_eq!(body["quotaBytes"], 1024 * 1024 * 100);
    assert!(server.state.config.home_for("bob").is_dir());

    // Duplicate usernames are rejected.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "bob", "password": "Bob-Password-123!", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Weak password is rejected.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "weak", "password": "short", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The last administrator cannot be demoted or disabled.
    let (status, _, _) = server
        .request(
            "PATCH",
            &format!("/api/users/{}", admin.user_id),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/users/{bob_id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Disabled user can no longer sign in.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "bob", "password": "Bob-Password-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn password_change_revokes_other_sessions() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let first = server.login("alice", USER_PASSWORD).await;
    let second = server.login("alice", USER_PASSWORD).await;

    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/password",
            Some(json!({"currentPassword": USER_PASSWORD, "newPassword": "New-Password-456!"})),
            first.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The current session survives; the other one is revoked.
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, first.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, second.headers())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn activity_log_records_actions_without_secrets() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let _ = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "carol", "password": "Carol-Password-123!", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;

    let (status, _, body) = server
        .request("GET", "/api/logs?page=1&perPage=50", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert!(body["total"].as_i64().unwrap_or(0) >= 2);
    let actions: Vec<&str> = items
        .iter()
        .filter_map(|item| item["action"].as_str())
        .collect();
    assert!(actions.contains(&"user.create"), "actions: {actions:?}");
    let serialized = serde_json::to_string(&body).expect("json");
    assert!(!serialized.contains(ADMIN_PASSWORD));
    assert!(!serialized.contains("Carol-Password-123!"));
}

#[tokio::test]
async fn system_info_and_components_report_real_data() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;

    let (status, _, body) = server
        .request("GET", "/api/system/info", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["product"], "RAST");
    assert_eq!(body["counts"]["admins"], 1);
    assert!(body["host"]["hostname"]
        .as_str()
        .is_some_and(|h| !h.is_empty()));
    assert!(body["storage"]["available"].as_bool().is_some());

    let (status, _, body) = server
        .request("GET", "/api/system/components", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let components = body["components"].as_array().expect("components");
    assert!(components
        .iter()
        .any(|c| c["id"] == "database" && c["status"] == "ok"));
}

#[tokio::test]
async fn backup_roundtrip_through_api() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;

    let (status, _, body) = server
        .request(
            "POST",
            "/api/backups",
            Some(json!({"scope": ["db", "config"], "note": "e2e test"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "backup start failed: {body}");
    let job_id = body["jobId"].as_str().expect("job id").to_string();

    // Wait for the background job.
    let mut job = Value::Null;
    for _ in 0..100 {
        let (_, _, value) = server
            .request("GET", &format!("/api/jobs/{job_id}"), None, admin.headers())
            .await;
        job = value;
        match job["status"].as_str() {
            Some("done") => break,
            Some("failed") | Some("cancelled") => panic!("backup job failed: {job}"),
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    assert_eq!(job["status"], "done", "backup job did not finish: {job}");

    let (status, _, list) = server
        .request("GET", "/api/backups", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "backup not listed: {list}");
    let backup_id = items[0]["id"].as_str().expect("backup id").to_string();
    assert!(items[0]["sha256"].as_str().is_some_and(|s| s.len() == 64));

    let (status, _, verify) = server
        .request(
            "POST",
            &format!("/api/backups/{backup_id}/verify"),
            Some(json!({})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{verify}");
    assert_eq!(verify["ok"], true, "verification failed: {verify}");

    let (status, _, guide) = server
        .request(
            "GET",
            &format!("/api/backups/restore-guide?backupId={backup_id}"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(guide["steps"].as_array().is_some_and(|s| s.len() >= 4));

    // Delete removes the row.
    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/backups/{backup_id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, list) = server
        .request("GET", "/api/backups", None, admin.headers())
        .await;
    assert_eq!(list["items"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn setup_is_disabled_after_first_admin() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let (_, _, body) = server
        .request("GET", "/api/bootstrap", None, HeaderMap::new())
        .await;
    assert_eq!(body["setupRequired"], false);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"username": "evil", "password": "Evil-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn terminal_is_for_administrators_and_off_until_enabled() {
    // No helper at this address: the Terminal reads as off.
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    for (method, path) in [
        ("GET", "/api/terminal"),
        ("GET", "/api/terminal/ws"),
        ("DELETE", "/api/terminal/sessions/0123456789abcdef"),
    ] {
        let (status, _, _) = server.request(method, path, None, alice.headers()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} for a user");
        let (status, _, _) = server.request(method, path, None, HeaderMap::new()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} signed out"
        );
    }

    let (status, _, body) = server
        .request("GET", "/api/terminal", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], false);
    assert_eq!(body["reason"], "off");
    assert_eq!(body["enableCommand"], "sudo rast terminal enable");
    // (Cross-site WebSockets: `api::terminal::same_origin`, unit tested.)

    // An administrator grants Terminal to alice: she gets a sandbox, which
    // needs Docker (not running here).
    let alice_id = server.user_id("alice").await;
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"folderRules": [], "appRules": [{"appId": "terminal", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request("GET", "/api/terminal", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "sandbox");
    assert_eq!(body["available"], false);
    assert_eq!(body["reason"], "docker");
    assert_eq!(body.get("enableCommand"), None);
}

#[tokio::test]
async fn metrics_is_not_public() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    // Internal metrics endpoints must never be reachable unauthenticated.
    for path in [
        "/api/monitor/snapshot",
        "/api/monitor/history",
        "/api/monitor/containers",
        "/api/events",
        "/api/system/components",
    ] {
        let (status, _, _) = server.request("GET", path, None, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} leaked data");
    }
}

#[tokio::test]
async fn tls_reverse_proxy_client_ip_is_trusted_only_from_proxy() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;

    // Trusted peer (127.0.0.1) + CF-Connecting-IP: the audit log records the real IP.
    let mut headers = HeaderMap::new();
    headers.insert("cf-connecting-ip", "203.0.113.50".parse().expect("header"));
    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "admin", "password": ADMIN_PASSWORD})),
            headers,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (_, _, body) = server
        .request("GET", "/api/logs?action=auth.login", None, admin.headers())
        .await;
    let ips: Vec<&str> = body["items"]
        .as_array()
        .map(|items| items.iter().filter_map(|i| i["ip"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        ips.contains(&"203.0.113.50"),
        "forwarded client IP not honoured: {ips:?}"
    );
}

#[allow(dead_code)]
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn state_is_send_sync() {
    assert_send_sync::<AppState>();
    assert_send_sync::<SocketAddr>();
    let _ = db::now_ms();
}

// ---------------------------------------------------------------------------
// Appearance axes + realtime event authorization
// ---------------------------------------------------------------------------

#[tokio::test]
async fn appearance_theme_accent_and_wallpaper_are_independent() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Defaults: light mode, Ocean Blue accent, bundled wallpaper.
    let (status, _, body) = server
        .request("GET", "/api/appearance", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["theme"], "light");
    assert_eq!(body["accent"], "ocean");
    assert_eq!(body["wallpaper"]["kind"], "builtin");

    // Change only the accent; theme and wallpaper must be preserved.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": "forest"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accent"], "forest");
    assert_eq!(body["theme"], "light");
    assert_eq!(body["wallpaper"]["builtinId"], "alpine-dawn");

    // Change only the theme; accent stays.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"theme": "dark"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["accent"], "forest");

    // Change only the wallpaper; both axes stay.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"wallpaper": {"kind": "builtin", "builtinId": "coastal-calm", "overlay": 35}})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["wallpaper"]["builtinId"], "coastal-calm");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["accent"], "forest");

    // Invalid accent is rejected.
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": "neon"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Another account keeps its own defaults (isolation).
    let (_, _, other) = server
        .request("GET", "/api/appearance", None, admin.headers())
        .await;
    assert_eq!(other["accent"], "ocean");
    assert_eq!(other["theme"], "light");
    assert_eq!(other["wallpaper"]["builtinId"], "alpine-dawn");

    // Reset restores the wallpaper but keeps the chosen theme/accent.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/appearance/reset",
            Some(json!({})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["wallpaper"]["builtinId"], "alpine-dawn");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["accent"], "forest");
}

#[tokio::test]
async fn concurrent_partial_appearance_updates_keep_every_field() {
    // The tray theme toggle saves only `theme` while an editor in another tab
    // saves only the fields it changed: neither may undo the other's change.
    let server = TestServer::start().await;
    server.create_user("ada", USER_PASSWORD, Role::User).await;
    server.create_user("ben", USER_PASSWORD, Role::User).await;
    let ada = server.login("ada", USER_PASSWORD).await;
    let ben = server.login("ben", USER_PASSWORD).await;

    let rounds = [
        ("dark", "plum", 35),
        ("light", "teal", 10),
        ("system", "amber", 55),
        ("dark", "rose", 0),
    ];
    for (theme, accent, overlay) in rounds {
        let theme_put = server.request(
            "PUT",
            "/api/appearance",
            Some(json!({"theme": theme})),
            ada.headers_with_csrf(),
        );
        let editor_put = server.request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": accent, "wallpaper": {"builtinId": "desert-dusk", "overlay": overlay}})),
            ada.headers_with_csrf(),
        );
        let ((theme_status, _, _), (editor_status, _, _)) = tokio::join!(theme_put, editor_put);
        assert_eq!(theme_status, StatusCode::OK);
        assert_eq!(editor_status, StatusCode::OK);
        let (_, _, body) = server
            .request("GET", "/api/appearance", None, ada.headers())
            .await;
        assert_eq!(body["theme"], theme, "{body}");
        assert_eq!(body["accent"], accent, "{body}");
        assert_eq!(body["wallpaper"]["builtinId"], "desert-dusk", "{body}");
        assert_eq!(body["wallpaper"]["overlay"], overlay, "{body}");
    }

    // A theme-only save never resets the rest of the account's settings.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"theme": "light"})),
            ada.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accent"], "rose");
    assert_eq!(body["wallpaper"]["builtinId"], "desert-dusk");
    assert_eq!(body["wallpaper"]["overlay"], 0);

    // Another account is untouched by all of the above.
    let (_, _, other) = server
        .request("GET", "/api/appearance", None, ben.headers())
        .await;
    assert_eq!(other["theme"], "light");
    assert_eq!(other["accent"], "ocean");
    assert_eq!(other["wallpaper"]["builtinId"], "alpine-dawn");
    assert_eq!(other["wallpaper"]["overlay"], 20);
}

#[tokio::test]
async fn realtime_events_are_authorized_and_ordered() {
    use std::time::Duration;

    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;

    // Subscribe an SSE stream for Alice and collect frames for a short window.
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            alice.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let collector = tokio::spawn(collect_sse(
        response.into_body(),
        Duration::from_millis(1600),
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // One event for Bob only, one global event.
    server
        .state
        .events
        .publish_user("test.private", bob.user_id, json!({"secret": "bob-only"}));
    server
        .state
        .events
        .publish("test.broadcast", json!({"hello": "everyone"}));

    let joined = tokio::time::timeout(Duration::from_secs(5), collector)
        .await
        .expect("SSE collector timed out")
        .expect("SSE collector panicked");
    assert!(
        joined.contains("event: hello"),
        "missing hello frame: {joined}"
    );
    assert!(
        joined.contains("test.broadcast"),
        "missing broadcast frame: {joined}"
    );
    assert!(
        !joined.contains("bob-only"),
        "private event leaked to another user: {joined}"
    );

    // Every frame carries a strictly increasing sequence id.
    let seq_ids: Vec<u64> = joined
        .lines()
        .filter(|line| line.starts_with("id: "))
        .filter_map(|line| line.trim_start_matches("id: ").trim().parse::<u64>().ok())
        .collect();
    assert!(seq_ids.len() >= 2, "expected seq ids: {joined}");
    assert!(
        seq_ids.windows(2).all(|pair| pair[0] <= pair[1]),
        "sequence ids are not monotonic: {seq_ids:?}"
    );
}

/// Read an SSE body for a bounded window and return the raw concatenated text.
async fn collect_sse(body: Body, duration: std::time::Duration) -> String {
    use http_body_util::BodyExt;
    use std::time::Instant;

    let deadline = Instant::now() + duration;
    let mut text = String::new();
    tokio::pin!(body);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    text.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    text
}

#[tokio::test]
async fn domain_mutations_publish_scoped_realtime_events() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let mut rx = server.state.events.subscribe();

    // Appearance changes are user-scoped and carry the new accent.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": "teal"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let appearance = events
        .iter()
        .find(|event| event.kind == "appearance.changed")
        .expect("no appearance.changed event");
    assert_eq!(
        appearance.scope,
        rast::events::EventScope::User(alice.user_id),
        "appearance event must be user-scoped"
    );
    assert_eq!(appearance.data["appearance"]["accent"], "teal");
    let alice_audit = events
        .iter()
        .find(|event| event.kind == "audit.created" && event.data["userId"] == alice.user_id)
        .expect("no audit event for alice's appearance change");
    assert_eq!(
        alice_audit.scope,
        rast::events::EventScope::UserAndAdmin(alice.user_id),
        "audit events must be visible to the actor and admins only"
    );

    // User management events are admin-scoped.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "carol", "password": "Carol-Password-123!", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let user_event = events
        .iter()
        .find(|event| event.kind == "user.changed")
        .expect("no user.changed event");
    assert_eq!(user_event.scope, rast::events::EventScope::Admin);
    assert_eq!(user_event.data["event"], "created");

    // Settings changes are admin-scoped.
    let (status, _, body) = server
        .request(
            "PATCH",
            "/api/settings",
            Some(json!({"siteName": "Realtime Test"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let settings = events
        .iter()
        .find(|event| event.kind == "settings.changed")
        .expect("no settings.changed event");
    assert_eq!(settings.scope, rast::events::EventScope::Admin);
    assert!(settings.data["keys"]
        .as_array()
        .is_some_and(|keys| !keys.is_empty()));
}

/// Collect every event published within a bounded window.
async fn drain_events(
    rx: &mut tokio::sync::broadcast::Receiver<rast::events::Event>,
    window: std::time::Duration,
) -> Vec<rast::events::Event> {
    let deadline = tokio::time::Instant::now() + window;
    let mut events = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(event)) => events.push(event),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    events
}

// ---------------------------------------------------------------------------
// User groups & access policy
// ---------------------------------------------------------------------------

async fn create_share(server: &TestServer, admin: &Session, name: &str) -> Value {
    let (status, _, body) = server
        .request(
            "POST",
            "/api/shares",
            Some(json!({"name": name, "description": format!("{name} share")})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create share {name}: {body}");
    body
}

#[tokio::test]
async fn groups_crud_membership_events_and_delete_retention() {
    use rast::events::EventScope;

    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;
    let _projects = create_share(&server, &admin, "Projects").await;

    let mut rx = server.state.events.subscribe();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "description": "Writes into Projects",
                "members": [alice.user_id, bob.user_id],
                "folderRules": [{"shareName": "Projects", "rule": "write"}],
                "appRules": [{"appId": "files", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create group: {body}");
    let group_id = body["id"].as_i64().expect("group id");
    assert_eq!(body["memberCount"], 2);
    assert_eq!(body["folderRuleCount"], 1);
    assert_eq!(body["appRuleCount"], 1);
    assert_eq!(body["members"][0]["username"], "alice");
    assert_eq!(body["folderRules"][0]["shareName"], "Projects");
    assert_eq!(body["folderRules"][0]["rule"], "write");

    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let group_event = events
        .iter()
        .find(|event| event.kind == "group.changed")
        .expect("group.changed event");
    assert_eq!(
        group_event.scope,
        EventScope::Admin,
        "group changes are admin-scoped"
    );
    let access_event = events
        .iter()
        .find(|event| event.kind == "access.changed" && event.data["userId"] == alice.user_id)
        .expect("access.changed event for alice");
    assert_eq!(
        access_event.scope,
        EventScope::User(alice.user_id),
        "access changes are user-scoped"
    );

    // Search + list.
    let (status, _, list) = server
        .request(
            "GET",
            "/api/groups?page=1&perPage=10&q=Editor",
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["id"], group_id);

    // Rename keeps the stable id and rules.
    let (status, _, renamed) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({
                "name": "Editorial",
                "description": "Renamed group",
                "members": [alice.user_id],
                "folderRules": [{"shareName": "Projects", "rule": "read"}],
                "appRules": [{"appId": "files", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "rename group: {renamed}");
    assert_eq!(renamed["id"], group_id, "group id is stable across rename");
    assert_eq!(renamed["name"], "Editorial");
    assert_eq!(renamed["members"].as_array().unwrap().len(), 1);
    assert_eq!(renamed["folderRules"].as_array().unwrap().len(), 1);

    // Membership endpoints.
    let (status, _, memberships) = server
        .request(
            "GET",
            &format!("/api/users/{}/groups", alice.user_id),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(memberships["groupIds"][0], group_id);
    assert_eq!(memberships["groups"][0]["name"], "Editorial");
    let (status, _, updated) = server
        .request(
            "PUT",
            &format!("/api/users/{}/groups", bob.user_id),
            Some(json!({"groupIds": [group_id]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "set memberships: {updated}");
    assert_eq!(updated["groups"][0]["id"], group_id);
    let (status, _, removed) = server
        .request(
            "PUT",
            &format!("/api/users/{}/groups", bob.user_id),
            Some(json!({"groupIds": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["groups"].as_array().unwrap().len(), 0);

    // Direct user rules.
    let (status, _, direct) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", bob.user_id),
            Some(json!({
                "folderRules": [{"shareName": "Projects", "rule": "none"}],
                "appRules": [{"appId": "backup", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "direct rules: {direct}");
    assert_eq!(direct["folderRules"][0]["rule"], "none");
    assert_eq!(direct["appRules"][0]["appId"], "backup");

    // Invalid policy input is rejected.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "Broken", "folderRules": [{"shareName": "Projects", "rule": "read-write"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "Broken", "appRules": [{"appId": "admin", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Delete reports the impact and keeps users/shares/files.
    let (status, _, deleted) = server
        .request(
            "DELETE",
            &format!("/api/groups/{group_id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "delete group: {deleted}");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["affectedUsers"], 1);
    assert_eq!(deleted["affectedFolderRules"], 1);
    assert_eq!(deleted["affectedAppRules"], 1);
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, users) = server
        .request("GET", "/api/users?page=1&perPage=10", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(users["total"], 3, "users are retained after group deletion");
    let (status, _, shares) = server
        .request("GET", "/api/shares", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shares.as_array().unwrap().len(), 1);
    assert!(server
        .state
        .config
        .shared_dir()
        .join(
            shares[0]["path"]
                .as_str()
                .unwrap()
                .trim_start_matches("/shared/")
        )
        .is_dir());

    // Audit trail.
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_logs WHERE action LIKE 'group.%' OR action LIKE 'user.%'",
    )
    .fetch_all(&server.state.db)
    .await
    .expect("audit rows");
    for expected in [
        "group.create",
        "group.update",
        "group.members_update",
        "group.permissions_update",
        "group.delete",
        "user.groups_update",
        "user.access_update",
    ] {
        assert!(
            actions.iter().any(|action| action == expected),
            "missing audit action {expected}: {actions:?}"
        );
    }
}

/// Fetch the Effective Access explanation for a user as an administrator.
async fn effective_access_for(server: &TestServer, admin: &Session, user_id: i64) -> Value {
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/users/{user_id}/effective-access"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn effective_access_precedence_and_legacy_fallback() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let _alice = server.login("alice", USER_PASSWORD).await;

    let _projects = create_share(&server, &admin, "Projects").await;
    let finance = create_share(&server, &admin, "Finance").await;
    let _archive = create_share(&server, &admin, "Archive").await;
    let finance_id = finance["id"].as_str().unwrap().to_string();

    // Legacy ACL: alice is a read member of Finance (pre-groups behaviour).
    let (status, _, _) = server
        .request(
            "PATCH",
            &format!("/api/shares/{finance_id}"),
            Some(json!({"members": [{"userId": _alice.user_id, "perms": "read"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let alice_id = _alice.user_id;
    // Viewers: read Projects + explicit deny on Finance. Editors: write Projects.
    let (status, _, viewers) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Viewers",
                "members": [alice_id],
                "folderRules": [
                    {"shareName": "Projects", "rule": "read"},
                    {"shareName": "Finance", "rule": "none"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{viewers}");
    let (status, _, editors) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "members": [alice_id],
                "folderRules": [{"shareName": "Projects", "rule": "write"}],
                "appRules": [{"appId": "applications", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editors}");

    let body = effective_access_for(&server, &admin, alice_id).await;
    let folders = body["folders"].as_array().unwrap();
    let find = |name: &str| {
        folders
            .iter()
            .find(|folder| folder["shareName"] == name)
            .unwrap_or_else(|| panic!("missing folder {name}: {folders:?}"))
    };
    // Strongest grant wins: group read + group write => write.
    let projects_row = find("Projects");
    assert_eq!(projects_row["level"], "write", "{projects_row}");
    let sources = projects_row["sources"].as_array().unwrap();
    assert!(sources.iter().any(|source| source["kind"] == "group"
        && source["groupName"] == "Project Editors"
        && source["rule"] == "write"));
    // Explicit No Access from a group beats the legacy read membership.
    let finance_row = find("Finance");
    assert_eq!(finance_row["level"], "none", "{finance_row}");
    assert!(finance_row["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|source| source["rule"] == "none" && source["groupName"] == "Project Viewers"));
    // No rules and no legacy membership on Archive: nothing grants access.
    let archive_row = find("Archive");
    assert_eq!(archive_row["level"], "none");
    assert_eq!(archive_row["fallback"], "none");

    // Direct explicit deny beats a stronger group grant.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"folderRules": [{"shareName": "Projects", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = effective_access_for(&server, &admin, alice_id).await;
    let projects_row = body["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["shareName"] == "Projects")
        .unwrap();
    assert_eq!(projects_row["level"], "none");
    assert!(projects_row["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|source| source["kind"] == "direct" && source["rule"] == "none"));

    // A direct read grant does not downgrade a stronger group write grant.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"folderRules": [{"shareName": "Projects", "rule": "read"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = effective_access_for(&server, &admin, alice_id).await;
    let projects_row = body["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["shareName"] == "Projects")
        .unwrap();
    assert_eq!(projects_row["level"], "write");

    // Application defaults and group grants.
    let apps = body["apps"].as_array().unwrap();
    let app = |id: &str| {
        apps.iter()
            .find(|entry| entry["appId"] == id)
            .unwrap_or_else(|| panic!("missing app {id}: {apps:?}"))
    };
    assert_eq!(app("files")["allowed"], true);
    assert_eq!(app("applications")["allowed"], true);
    assert_eq!(app("applications")["readOnly"], true);
    assert_eq!(app("backup")["allowed"], false);

    // A direct application denial overrides the group allow.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"appRules": [{"appId": "applications", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = effective_access_for(&server, &admin, alice_id).await;
    let apps = body["apps"].as_array().unwrap();
    let applications = apps
        .iter()
        .find(|entry| entry["appId"] == "applications")
        .unwrap();
    assert_eq!(applications["allowed"], false);
}

/// 0021: sign-ins to one plan (same kind, address and owner) become
/// accounts of the oldest; chats, agents, limits and usage that named an
/// account name its provider, and usage keeps which account it was.
#[tokio::test]
async fn migration_0021_makes_plan_sign_ins_accounts_of_one_provider() {
    let dir = tempfile::tempdir().expect("temp dir");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("rast.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.expect("db");
    let old_dir = dir.path().join("old-migrations");
    std::fs::create_dir_all(&old_dir).expect("old migrations dir");
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let version: u32 = name[..4].parse().unwrap();
        if version <= 20 {
            std::fs::copy(&path, old_dir.join(&name)).unwrap();
        }
    }
    sqlx::migrate::Migrator::new(old_dir)
        .await
        .expect("load old migrator")
        .run(&pool)
        .await
        .expect("run old migrations");
    for (id, name) in [(1, "owner"), (2, "other")] {
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, role, active,
                 quota_bytes, must_change_password, created_at, updated_at)
             VALUES (?, ?, ?, 'x', 'admin', 1, 0, 0, 1, 1)",
        )
        .bind(id)
        .bind(name)
        .bind(name)
        .execute(&pool)
        .await
        .expect("user");
    }
    // a and b: one person's two Antigravity sign-ins; c: someone else's;
    // d: an API key provider.
    for (id, kind, owner, sign_in, at) in [
        ("a", "antigravity", Some(1), "sealed-a", 10),
        ("b", "antigravity", Some(1), "sealed-b", 20),
        ("c", "antigravity", Some(2), "sealed-c", 30),
        ("d", "openai", None, "", 40),
    ] {
        sqlx::query(
            "INSERT INTO ai_providers (id, kind, name, owner_id, sign_in, created_at, updated_at)
             VALUES (?, ?, 'P', ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(kind)
        .bind(owner)
        .bind(sign_in)
        .bind(at)
        .bind(at)
        .execute(&pool)
        .await
        .expect("provider");
    }
    sqlx::query(
        "INSERT INTO ai_conversations (id, user_id, provider_id, created_at, updated_at)
         VALUES ('chat', 1, 'b', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("conversation");
    sqlx::query(
        "INSERT INTO ai_agents (id, name, provider_id, created_at, updated_at)
         VALUES ('agent', 'A', 'b', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("agent");
    sqlx::query(
        "INSERT INTO ai_limits (subject, providers, updated_at) VALUES ('default', '[\"b\",\"a\",\"d\"]', 1)",
    )
    .execute(&pool)
    .await
    .expect("limit");
    for provider in ["a", "b", "b", "c"] {
        sqlx::query(
            "INSERT INTO ai_usage (user_id, provider_id, model, input_tokens, created_at)
             VALUES (1, ?, 'm', 5, 1)",
        )
        .bind(provider)
        .execute(&pool)
        .await
        .expect("usage");
    }

    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("upgrade migrations");
    let rows: Vec<(String, Option<String>, i64)> =
        sqlx::query_as("SELECT id, pool_id, position FROM ai_providers ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("a".into(), None, 0),
            ("b".into(), Some("a".into()), 1),
            ("c".into(), None, 0),
            ("d".into(), None, 0),
        ]
    );
    let chat: String = sqlx::query_scalar("SELECT provider_id FROM ai_conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let agent: String = sqlx::query_scalar("SELECT provider_id FROM ai_agents")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((chat.as_str(), agent.as_str()), ("a", "a"));
    let limit: String = sqlx::query_scalar("SELECT providers FROM ai_limits")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut limit: Vec<String> = serde_json::from_str(&limit).unwrap();
    limit.sort();
    assert_eq!(limit, ["a", "d"]);
    let usage: Vec<(String, String)> =
        sqlx::query_as("SELECT provider_id, account_id FROM ai_usage ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let pairs: Vec<(&str, &str)> = usage
        .iter()
        .map(|(p, a)| (p.as_str(), a.as_str()))
        .collect();
    assert_eq!(pairs, [("a", "a"), ("a", "b"), ("a", "b"), ("c", "c")]);
    let (rotation, quota, paused): (String, String, i64) =
        sqlx::query_as("SELECT rotation, quota, paused FROM ai_providers WHERE id = 'a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((rotation.as_str(), quota.as_str(), paused), ("{}", "{}", 0));
}

#[tokio::test]
async fn migration_0004_applies_additively_and_preserves_legacy_access() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_dir = dir.path().join("data");
    std::fs::create_dir_all(&db_dir).expect("data dir");
    let db_path = db_dir.join("rast.db");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.expect("db");

    // Build a v0.1.8 database (migrations 1..3) through the real migrator so
    // the _sqlx_migrations checksums match what the current binary expects.
    let old_dir = dir.path().join("old-migrations");
    std::fs::create_dir_all(&old_dir).expect("old migrations dir");
    for (name, sql) in [
        ("0001_init.sql", include_str!("../migrations/0001_init.sql")),
        (
            "0002_appearance.sql",
            include_str!("../migrations/0002_appearance.sql"),
        ),
        (
            "0003_appearance_accent.sql",
            include_str!("../migrations/0003_appearance_accent.sql"),
        ),
    ] {
        std::fs::write(old_dir.join(name), sql).expect("write migration");
    }
    let old_migrator = sqlx::migrate::Migrator::new(old_dir)
        .await
        .expect("load old migrator");
    old_migrator.run(&pool).await.expect("run old migrations");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("versions");
    assert_eq!(applied, vec![1, 2, 3]);

    // Seed representative pre-upgrade data: a user, a shared folder, a legacy
    // membership and appearance settings.
    sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role, active,
             quota_bytes, must_change_password, created_at, updated_at)
         VALUES ('legacy', 'Legacy User', 'x', 'user', 1, 0, 0, 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("user");
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'legacy'")
        .fetch_one(&pool)
        .await
        .expect("legacy user id");
    sqlx::query(
        "INSERT INTO shares (id, name, description, container_path, created_by, created_at, updated_at)
         VALUES ('share-legacy', 'Legacy Share', '', 'legacy', NULL, 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("share");
    sqlx::query(
        "INSERT INTO share_members (share_id, user_id, perms) VALUES ('share-legacy', ?, 'write')",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("member");
    sqlx::query("INSERT INTO user_appearance (user_id, theme, updated_at) VALUES (?, 'dark', 5)")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("appearance");

    // Upgrade with the current binary's embedded migrations.
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("upgrade migrations");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("versions");
    assert_eq!(
        applied,
        (1..=35).collect::<Vec<i64>>(),
        "0004 to 0035 are the new migrations"
    );
    // Migration 0005 runs on the same upgrade and records rule-mapping stats.
    for (key, expected) in [
        ("migration.0005.orphaned_rules", "0"),
        ("migration.0005.conflicts", "0"),
    ] {
        let value: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_one(&pool)
            .await
            .expect("migration 0005 stats");
        assert_eq!(value, expected, "{key}");
    }

    // Existing rows are intact; the new policy is empty and 0006 gives the
    // saved appearance an empty widget list.
    let (theme, widgets, customized, pins): (String, String, i64, String) = sqlx::query_as(
        "SELECT theme, widgets, widgets_customized, taskbar_pins
         FROM user_appearance WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("appearance row");
    assert_eq!(theme, "dark");
    assert_eq!(widgets, "[]");
    // Never chose widgets: the desktop offers the default set (0007).
    assert_eq!(customized, 0);
    assert_eq!(pins, r#"["files","monitor","controlpanel"]"#);
    let perms: String = sqlx::query_scalar("SELECT perms FROM share_members WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .expect("member row");
    assert_eq!(perms, "write");
    let groups: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM groups")
        .fetch_one(&pool)
        .await
        .expect("groups");
    assert_eq!(groups, 0);

    // Effective access after the upgrade is exactly the legacy ACL.
    let user = rast::auth::AuthUser {
        id: user_id,
        username: "legacy".into(),
        display_name: "Legacy User".into(),
        role: Role::User,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
    };
    let access = rast::access::folder_access_by_name(&pool, &user, "Legacy Share")
        .await
        .expect("folder access");
    assert_eq!(access.level, Some(rast::storage::Perm::Write));
    assert_eq!(access.fallback.as_deref(), Some("legacy-acl"));

    // Invalid legacy share names are hidden, admins still bypass.
    let admin = rast::auth::AuthUser {
        id: 1,
        username: "admin".into(),
        display_name: "Admin".into(),
        role: Role::Admin,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
    };
    let admin_access = rast::access::folder_access_by_name(&pool, &admin, "Legacy Share")
        .await
        .expect("admin access");
    assert_eq!(admin_access.level, Some(rast::storage::Perm::Admin));
    pool.close().await;
}

#[tokio::test]
async fn group_folder_and_app_permissions_are_enforced() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    server
        .create_user("carol", "Carol-Password-123!", Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;
    let carol = server.login("carol", "Carol-Password-123!").await;

    create_share(&server, &admin, "Projects").await;
    create_share(&server, &admin, "Finance").await;

    // Project Editors: write on Projects, read on Finance (alice).
    let (status, _, editors) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "members": [alice.user_id],
                "folderRules": [
                    {"shareName": "Projects", "rule": "write"},
                    {"shareName": "Finance", "rule": "read"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editors}");
    // Project Viewers: read on Projects (bob).
    let (status, _, viewers) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Viewers",
                "members": [bob.user_id],
                "folderRules": [{"shareName": "Projects", "rule": "read"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{viewers}");
    let viewers_id = viewers["id"].as_i64().expect("viewers id");
    // Analytics Readers: read-only Applications + Backup Center (alice).
    let (status, _, analytics) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Analytics Readers",
                "members": [alice.user_id],
                "appRules": [
                    {"appId": "applications", "rule": "allow"},
                    {"appId": "backup", "rule": "allow"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{analytics}");

    // Editor can upload into Projects.
    let (status, bytes) = server
        .request_raw(
            "POST",
            "/api/files/upload?dir=%2Fshared%2FProjects&name=notes.txt",
            b"group-policy-content".to_vec(),
            "text/plain",
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "editor upload: {}",
        String::from_utf8_lossy(&bytes)
    );

    // Viewer can list, search, preview/download.
    let (status, _, listing) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FProjects&page=1&perPage=50",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "viewer listing: {listing}");
    assert!(
        listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "notes.txt"),
        "viewer sees the uploaded file: {listing}"
    );
    let (status, download) = server
        .request_raw(
            "GET",
            "/api/files/download?path=%2Fshared%2FProjects%2Fnotes.txt",
            Vec::new(),
            "application/octet-stream",
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(download, b"group-policy-content");
    let (status, _, search) = server
        .request(
            "GET",
            "/api/files/search?path=%2Fshared%2FProjects&q=notes",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "viewer search: {search}");

    // Viewer cannot mutate.
    for (method, path, body) in [
        (
            "POST",
            "/api/files/rename",
            json!({"path": "/shared/Projects/notes.txt", "newName": "renamed.txt"}),
        ),
        (
            "POST",
            "/api/files/mkdir",
            json!({"path": "/shared/Projects/new"}),
        ),
        (
            "POST",
            "/api/files/delete",
            json!({"paths": ["/shared/Projects/notes.txt"]}),
        ),
    ] {
        let (status, _, denied) = server
            .request(method, path, Some(body), bob.headers_with_csrf())
            .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "viewer must not mutate via {path}: {denied}"
        );
    }
    let (status, _) = server
        .request_raw(
            "POST",
            "/api/files/upload?dir=%2Fshared%2FProjects&name=blocked.txt",
            b"x".to_vec(),
            "text/plain",
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer upload denied");

    // Copy requires write on the destination (viewer only reads both sides).
    let (status, _, copy) = server
        .request(
            "POST",
            "/api/files/copy",
            Some(json!({"paths": ["/shared/Projects/notes.txt"], "destDir": "/shared/Finance"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert!(
        status == StatusCode::FORBIDDEN,
        "editor has read Finance but no write: {status} {copy}"
    );
    // Move requires write on both ends.
    let (status, _, mv) = server
        .request(
            "POST",
            "/api/files/move",
            Some(json!({"paths": ["/shared/Projects/notes.txt"], "destDir": "/shared/Finance"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert!(
        status == StatusCode::FORBIDDEN,
        "move needs write on both sides: {status} {mv}"
    );

    // Carol has no rules: Projects is hidden (roots + direct path 404).
    let (status, _, roots) = server
        .request("GET", "/api/files/roots", None, carol.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !roots
            .as_array()
            .unwrap()
            .iter()
            .any(|root| root["path"] == "/shared/Projects"),
        "hidden share must not be listed: {roots}"
    );
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FProjects&page=1&perPage=50",
            None,
            carol.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "hidden share returns 404");

    // Removing the membership revokes access immediately in the signed-in session.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/groups/{viewers_id}"),
            Some(json!({"name": "Project Viewers", "members": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FProjects&page=1&perPage=50",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "revoked membership applies immediately"
    );

    // Group app grants: read-only Application/Backup access.
    let (status, _, apps) = server
        .request("GET", "/api/apps?page=1&perPage=10", None, alice.headers())
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "read-only application grant lists apps: {apps}"
    );
    let (status, _, apps_denied) = server
        .request("GET", "/api/apps?page=1&perPage=10", None, bob.headers())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "default application access denied: {apps_denied}"
    );
    let (status, _, backups) = server
        .request(
            "GET",
            "/api/backups?page=1&perPage=10",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "read-only backup grant lists backups: {backups}"
    );
    let (status, _, denied) = server
        .request(
            "POST",
            "/api/apps",
            Some(json!({"name": "probe", "compose": "services: {web: {image: nginx}}"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "read-only group cannot deploy: {denied}"
    );

    // Direct app denial blocks the API surface even though the default allows it.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", bob.user_id),
            Some(json!({"appRules": [{"appId": "files", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request("GET", "/api/files/roots", None, bob.headers())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "denied File Station blocks the API"
    );

    // SSE filtering: a denied app receives no events for that app.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", carol.user_id),
            Some(json!({"appRules": [{"appId": "monitor", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            carol.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let seen = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        collect_sse(response.into_body(), std::time::Duration::from_millis(1200)),
    )
    .await
    .expect("sse timeout");
    assert!(seen.contains("event: hello"), "expected hello: {seen}");
    assert!(
        !seen.contains("event: monitor"),
        "denied app must not receive monitor events: {seen}"
    );

    // Allowing the app again re-enables deliveries.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", carol.user_id),
            Some(json!({"appRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            carol.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    let seen = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        collect_sse(response.into_body(), std::time::Duration::from_millis(1200)),
    )
    .await
    .expect("sse timeout");
    assert!(
        seen.contains("event: monitor"),
        "restored app receives monitor events: {seen}"
    );
}

// ---------------------------------------------------------------------------
// Audit hardening regressions (v0.2.0 → v0.3.0)
// ---------------------------------------------------------------------------

async fn sse_frames_for(server: &TestServer, session: &Session, window_ms: u64) -> String {
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            session.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    collect_sse(
        response.into_body(),
        std::time::Duration::from_millis(window_ms),
    )
    .await
}

async fn upload_status(
    server: &TestServer,
    session: &Session,
    dir: &str,
    name: &str,
) -> StatusCode {
    let path = format!(
        "/api/files/upload?dir={}&name={}",
        urlencode(dir),
        urlencode(name)
    );
    let (status, _) = server
        .request_raw(
            "POST",
            &path,
            b"fictional content".to_vec(),
            "text/plain",
            session.headers_with_csrf(),
        )
        .await;
    status
}

fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Effective Access (admin view) must agree with what the API actually lets
/// each fictional account do: hidden ⇔ 404, read ⇔ list 200 + upload 403,
/// write ⇔ list 200 + upload 200 — for every (account, folder) pair, including
/// direct-deny conflicts, legacy ACL rows and a demoted share creator (F6).
#[tokio::test]
async fn effective_access_matches_api_decisions_for_every_account() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    for name in ["ada", "ben", "cara", "dina", "erin"] {
        server.create_user(name, USER_PASSWORD, Role::User).await;
    }
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let mut sessions = Vec::new();
    for name in ["ada", "ben", "cara", "dina", "erin"] {
        sessions.push((name, server.login(name, USER_PASSWORD).await));
    }
    let id = |name: &str| {
        sessions
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.user_id)
            .unwrap()
    };

    let projects = create_share(&server, &admin, "Projects").await;
    let finance = create_share(&server, &admin, "Finance").await;
    let _archive = create_share(&server, &admin, "Archive").await;
    let finance_id = finance["id"].as_str().unwrap().to_string();
    let projects_id = projects["id"].as_str().unwrap().to_string();

    // Legacy ACL: erin is a write member of Finance (no group rules apply).
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/shares/{finance_id}"),
            Some(json!({"members": [{"userId": id("erin"), "perms": "write"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (name, members, folder_rules) in [
        (
            "Project Editors",
            vec![id("ada"), id("dina")],
            json!([{"shareId": projects_id, "rule": "write"}, {"shareName": "Finance", "rule": "read"}]),
        ),
        (
            "Project Viewers",
            vec![id("ben")],
            json!([{"shareName": "Projects", "rule": "read"}, {"shareName": "Finance", "rule": "none"}]),
        ),
    ] {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/groups",
                Some(json!({"name": name, "members": members, "folderRules": folder_rules})),
                admin.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["folderRules"]
                .as_array()
                .unwrap()
                .iter()
                .all(|rule| rule["shareId"].is_string() && rule["shareName"].is_string()),
            "rules return stable ids and current names: {body}"
        );
    }
    // Dina: direct No Access on Projects overrides her group write grant.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", id("dina")),
            Some(
                json!({"folderRules": [{"shareName": "Projects", "rule": "none"}], "appRules": []}),
            ),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let mut checked = 0;
    for (name, session) in &sessions {
        let review = effective_access_for(&server, &admin, session.user_id).await;
        assert_eq!(review["foldersAll"], 3, "{review}");
        for folder in review["folders"].as_array().unwrap() {
            let share = folder["shareName"].as_str().unwrap();
            let level = folder["level"].as_str().unwrap();
            let dir = format!("/shared/{share}");
            let (list_status, _, _) = server
                .request(
                    "GET",
                    &format!("/api/files?path={}&page=1&perPage=10", urlencode(&dir)),
                    None,
                    session.headers(),
                )
                .await;
            let upload = upload_status(&server, session, &dir, &format!("{name}.txt")).await;
            match level {
                "none" => {
                    assert_eq!(list_status, StatusCode::NOT_FOUND, "{name} {share}");
                    assert_eq!(upload, StatusCode::NOT_FOUND, "{name} {share}");
                }
                "read" => {
                    assert_eq!(list_status, StatusCode::OK, "{name} {share}");
                    assert_eq!(upload, StatusCode::FORBIDDEN, "{name} {share}");
                }
                "write" | "admin" => {
                    assert_eq!(list_status, StatusCode::OK, "{name} {share}");
                    assert_eq!(upload, StatusCode::OK, "{name} {share}");
                }
                other => panic!("unexpected level {other}"),
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 15, "5 accounts × 3 folders cross-checked");

    // Spot-check the expected decisions and the conflict explanation.
    let dina = effective_access_for(&server, &admin, id("dina")).await;
    let dina_projects = dina["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["shareName"] == "Projects")
        .unwrap()
        .clone();
    assert_eq!(dina_projects["level"], "none");
    assert_eq!(dina_projects["conflict"]["deniedBy"][0]["kind"], "direct");
    assert_eq!(
        dina_projects["conflict"]["overriddenGrants"][0]["groupName"],
        "Project Editors"
    );
    let erin = effective_access_for(&server, &admin, id("erin")).await;
    let erin_finance = erin["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["shareName"] == "Finance")
        .unwrap()
        .clone();
    assert_eq!(erin_finance["level"], "write");
    assert_eq!(erin_finance["fallback"], "legacy-acl");

    // Search, level filter and pagination use the same evaluator.
    let (status, _, page) = server
        .request(
            "GET",
            &format!(
                "/api/users/{}/effective-access?q=proj&level=all&page=1&perPage=1",
                id("ada")
            ),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["foldersTotal"], 1);
    assert_eq!(page["folders"][0]["shareName"], "Projects");
    assert_eq!(page["folders"][0]["level"], "write");
    assert_eq!(
        page["apps"].as_array().unwrap().len(),
        11,
        "apps always complete (Mail is the eleventh)"
    );
    let (_, _, none_only) = server
        .request(
            "GET",
            &format!(
                "/api/users/{}/effective-access?level=none&perPage=2",
                id("ben")
            ),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(
        none_only["foldersTotal"], 2,
        "Finance + Archive: {none_only}"
    );
    assert_eq!(none_only["levelCounts"]["read"], 1);

    // The caller's own view never lists hidden folders.
    let ben = &sessions.iter().find(|(n, _)| *n == "ben").unwrap().1;
    let (status, _, mine) = server
        .request("GET", "/api/access/me", None, ben.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    let names: Vec<&str> = mine["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["shareName"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Projects"]);
}

/// F6: a former administrator who created a shared folder must not keep an
/// implicit owner grant after demotion (v0.1.8 never had one).
#[tokio::test]
async fn demoted_share_creator_has_no_implicit_access() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("frank", USER_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let frank = server.login("frank", USER_PASSWORD).await;
    let _share = create_share(&server, &frank, "Frank Projects").await;

    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{}", frank.user_id),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let frank = server.login("frank", USER_PASSWORD).await;
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FFrank%20Projects&page=1&perPage=10",
            None,
            frank.headers(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "demoted creator keeps no access"
    );
    let review = effective_access_for(&server, &admin, frank.user_id).await;
    assert_eq!(review["folders"][0]["level"], "none", "{review}");
    assert_ne!(review["folders"][0]["fallback"], "owner");
}

/// F12/F13 support endpoints: searchable member pages (incl. deactivated
/// members) and a deletion impact computed with the real evaluator.
#[tokio::test]
async fn group_members_page_and_deletion_impact() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let mut ids = Vec::new();
    for index in 0..30 {
        let name = format!("member{index:02}");
        server.create_user(&name, USER_PASSWORD, Role::User).await;
        ids.push(
            users::find_by_username(&server.state.db, &name)
                .await
                .unwrap()
                .unwrap()
                .id,
        );
    }
    create_share(&server, &admin, "Projects").await;
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "members": ids,
                "folderRules": [{"shareName": "Projects", "rule": "write"}],
                "appRules": [{"appId": "backup", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();
    // Deactivate one member: it stays listed (flagged) for review/removal.
    let (status, _, _) = server
        .request(
            "PATCH",
            &format!("/api/users/{}", ids[3]),
            Some(json!({"active": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, page1) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/members?page=1&perPage=25"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(page1["total"], 30);
    assert_eq!(page1["inactiveTotal"], 1);
    assert_eq!(page1["items"].as_array().unwrap().len(), 25);
    let (_, _, page2) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/members?page=2&perPage=25"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(page2["items"].as_array().unwrap().len(), 5);
    let inactive: Vec<&Value> = page1["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2["items"].as_array().unwrap().iter())
        .filter(|m| m["active"] == false)
        .collect();
    assert_eq!(inactive.len(), 1);
    assert_eq!(inactive[0]["username"], "member03");
    let (_, _, search) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/members?q=r0"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(search["total"], 10, "two-character search works: {search}");

    // Account search: short queries and the active filter.
    let (_, _, active_users) = server
        .request(
            "GET",
            "/api/users?q=member0&active=active&perPage=100",
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(
        active_users["total"], 9,
        "member00..09 minus the disabled one"
    );

    let (status, _, impact) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/impact"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["members"], 30);
    assert_eq!(impact["folderRules"], 1);
    assert_eq!(impact["appRules"], 1);
    let first = &impact["users"][0];
    let changes = first["changes"].as_array().unwrap();
    assert!(changes.iter().any(|c| c["kind"] == "folder"
        && c["resource"] == "Projects"
        && c["before"] == "write"
        && c["after"] == "none"));
    assert!(changes.iter().any(|c| c["kind"] == "app"
        && c["resourceId"] == "backup"
        && c["before"] == "read-only"
        && c["after"] == "none"));
    // The preview never changes anything.
    let still: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM group_members WHERE group_id = ?")
        .bind(group_id)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(still, 30, "impact preview is read-only");
}

/// F9: a pending forced password change is enforced by the server, not only
/// by the UI dialog.
#[tokio::test]
async fn forced_password_change_is_enforced_server_side() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("gwen", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let gwen = server.login("gwen", USER_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "POST",
            &format!("/api/users/{}/password", gwen.user_id),
            Some(json!({"password": "Temporary-Password-1!", "mustChangePassword": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gwen = server.login("gwen", "Temporary-Password-1!").await;

    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, gwen.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["user"]["mustChangePassword"], true);
    let (status, _, body) = server
        .request(
            "GET",
            "/api/files?path=%2F&page=1&perPage=5",
            None,
            gwen.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("password change required"));

    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/password",
            Some(json!({"currentPassword": "Temporary-Password-1!", "newPassword": "Gwen-New-Password-9!"})),
            gwen.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2F&page=1&perPage=5",
            None,
            gwen.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "access restored after the change");
}

/// F8 + live revocation: monitor samples delivered over SSE carry container
/// inventory only for accounts allowed to use Applications, and a grant or
/// revocation applies to the next sample on an already-open stream.
#[tokio::test]
async fn sse_monitor_container_inventory_follows_current_access() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("hana", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let hana = server.login("hana", USER_PASSWORD).await;
    let sample = json!({
        "ts": 1,
        "containers": [{"id": "c0ffee", "name": "fictional-db", "cpuPercent": 1.0}],
        "components": []
    });

    // Open Hana's stream and read it frame by frame, waiting for specific
    // frames instead of sleeping (deterministic under a loaded test runner).
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            hana.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut buffer = String::new();
    async fn next_frame_matching(
        body: &mut Body,
        buffer: &mut String,
        predicate: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            while let Some(end) = buffer.find("\n\n") {
                let frame = buffer[..end].to_string();
                buffer.drain(..end + 2);
                if predicate(&frame) {
                    return frame;
                }
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for an SSE frame");
            match tokio::time::timeout(remaining, body.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        buffer.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                other => panic!("SSE stream ended early: {:?}", other.is_ok()),
            }
        }
    }
    let is_sample = |frame: &str| {
        frame.contains("event: monitor")
            && (frame.contains("\"ts\":1}") || frame.contains("\"ts\":1,"))
    };
    // The hello frame proves the subscription exists before publishing.
    next_frame_matching(&mut body, &mut buffer, |f| f.contains("event: hello")).await;

    // Restricted: no inventory.
    server.state.events.publish("monitor", sample.clone());
    let restricted = next_frame_matching(&mut body, &mut buffer, is_sample).await;
    assert!(
        !restricted.contains("fictional-db"),
        "restricted sample leaked inventory: {restricted}"
    );
    assert!(restricted.contains("containersRestricted"));

    // Grant Applications while the stream is open; the next sample includes it.
    let (status, _, response_body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", hana.user_id),
            Some(json!({"folderRules": [], "appRules": [{"appId": "applications", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response_body}");
    next_frame_matching(&mut body, &mut buffer, |f| {
        f.contains("event: access.changed")
    })
    .await;
    server.state.events.publish("monitor", sample.clone());
    let granted = next_frame_matching(&mut body, &mut buffer, is_sample).await;
    assert!(
        granted.contains("fictional-db"),
        "grant applies to the next sample: {granted}"
    );
    drop(body);

    // Admin streams are never redacted.
    let admin_frames = sse_frames_for(&server, &admin, 300).await;
    assert!(!admin_frames.contains("containersRestricted"));
}

// ---------------------------------------------------------------------------
// Desktop reliability: shared-folder updates across accounts
// ---------------------------------------------------------------------------

/// Open `/api/events` for a session and return the streaming body; events
/// published after this call are buffered and can be read later.
async fn open_sse(server: &TestServer, session: &Session) -> Body {
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            session.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body()
}

/// `file.changed` frames (parsed JSON payloads) found in raw SSE text.
fn file_changed_frames(raw: &str) -> Vec<Value> {
    raw.split("\n\n")
        .filter(|frame| frame.lines().any(|line| line == "event: file.changed"))
        .filter_map(|frame| {
            let data: String = frame
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .collect();
            serde_json::from_str(&data).ok()
        })
        .collect()
}

async fn chunked_upload(server: &TestServer, session: &Session, dir: &str, name: &str) -> Value {
    let data = b"fictional chunked minutes".to_vec();
    let (status, _, init) = server
        .request(
            "POST",
            "/api/files/upload/init",
            Some(json!({"dir": dir, "name": name, "size": data.len()})),
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "init: {init}");
    let upload_id = init["uploadId"].as_str().expect("upload id").to_string();
    let (status, body) = server
        .request_raw(
            "POST",
            &format!("/api/files/upload/chunk?uploadId={upload_id}&offset=0"),
            data,
            "application/octet-stream",
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, entry) = server
        .request(
            "POST",
            &format!("/api/files/upload/complete?uploadId={upload_id}"),
            None,
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "complete: {entry}");
    entry
}

/// The reported workflow: a regular account with write access uploads into
/// `Projects`; an administrator who can open the folder under the existing
/// policy (admin bypass, no membership) must receive the update on the open
/// stream — for plain and chunked uploads — while an account without access
/// receives nothing, and the payload carries no audience list or the actor's
/// permission flags.
#[tokio::test]
async fn shared_folder_uploads_reach_authorized_admins_over_sse() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("ada", USER_PASSWORD, Role::User).await;
    server.create_user("ben", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let ada = server.login("ada", USER_PASSWORD).await;
    let ben = server.login("ben", USER_PASSWORD).await;
    let share = create_share(&server, &admin, "Projects").await;
    let share_id = share["id"].as_str().expect("share id").to_string();
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", ada.user_id),
            Some(json!({"folderRules": [{"shareId": share_id, "shareName": "Projects", "rule": "write"}], "appRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let admin_stream = open_sse(&server, &admin).await;
    let ben_stream = open_sse(&server, &ben).await;
    let ada_stream = open_sse(&server, &ada).await;

    assert_eq!(
        upload_status(&server, &ada, "/shared/Projects", "plain-notes.txt").await,
        StatusCode::OK
    );
    let entry = chunked_upload(&server, &ada, "/shared/Projects", "chunked-notes.txt").await;
    assert_eq!(entry["path"], "/shared/Projects/chunked-notes.txt");

    let window = std::time::Duration::from_millis(700);
    let (admin_raw, ben_raw, ada_raw) = tokio::join!(
        collect_sse(admin_stream, window),
        collect_sse(ben_stream, window),
        collect_sse(ada_stream, window),
    );
    for (who, raw) in [("admin", &admin_raw), ("ada", &ada_raw)] {
        let frames = file_changed_frames(raw);
        for name in ["plain-notes.txt", "chunked-notes.txt"] {
            let path = format!("/shared/Projects/{name}");
            let frame = frames
                .iter()
                .find(|frame| frame["path"] == path.as_str() && frame["source"] == "api")
                .unwrap_or_else(|| panic!("{who} did not receive {path}: {raw}"));
            assert_eq!(frame["paths"], json!(["/shared/Projects"]));
            assert_eq!(frame["shareId"], share_id.as_str());
            assert_eq!(frame["userId"], ada.user_id);
            assert!(
                frame.get("userIds").is_none(),
                "audience list leaked: {frame}"
            );
            assert!(
                frame["entry"].get("writable").is_none(),
                "actor flags leaked: {frame}"
            );
        }
    }
    assert!(
        file_changed_frames(&ben_raw).is_empty() && !ben_raw.contains("Projects"),
        "an account without access must not receive folder updates: {ben_raw}"
    );

    // A revocation applies to the very next event on an already-open stream.
    let ada_stream = open_sse(&server, &ada).await;
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", ada.user_id),
            Some(json!({"folderRules": [{"shareId": share_id, "rule": "none"}], "appRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let admin_stream = open_sse(&server, &admin).await;
    assert_eq!(
        upload_status(&server, &admin, "/shared/Projects", "after-revoke.txt").await,
        StatusCode::OK
    );
    let (admin_raw, ada_raw) = tokio::join!(
        collect_sse(admin_stream, window),
        collect_sse(ada_stream, window)
    );
    assert!(file_changed_frames(&admin_raw)
        .iter()
        .any(|frame| frame["path"] == "/shared/Projects/after-revoke.txt"));
    assert!(
        !ada_raw.contains("after-revoke.txt"),
        "a revoked account must not receive later folder updates: {ada_raw}"
    );
}

/// A stream opened after the server began shutting down ends immediately,
/// and open streams end on shutdown (restarts are not held by browsers).
#[tokio::test]
async fn event_streams_end_when_the_server_shuts_down() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let body = open_sse(&server, &admin).await;
    server.state.events.begin_shutdown();
    let started = std::time::Instant::now();
    let raw = collect_sse(body, std::time::Duration::from_secs(5)).await;
    assert!(raw.contains("event: hello"), "{raw}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "stream must end promptly on shutdown"
    );
}

#[tokio::test]
async fn create_user_saves_groups_rules_and_options_with_the_account() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let projects = create_share(&server, &admin, "Projects").await;
    let _finance = create_share(&server, &admin, "Finance").await;
    let projects_id = projects["id"].as_str().expect("share id").to_string();
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Designers",
                "folderRules": [{"shareName": "Projects", "rule": "read"}],
                "appRules": [{"appId": "backup", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();

    let user_count = |server: &TestServer| {
        let pool = server.state.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let before = user_count(&server).await;

    // Any invalid selection rejects the request before an account exists.
    for (case, extra) in [
        ("unknown group", json!({"groupIds": [group_id, 987_654]})),
        (
            "unknown share",
            json!({"folderRules": [{"shareName": "Missing", "rule": "read"}]}),
        ),
        (
            "bad folder rule",
            json!({"folderRules": [{"shareId": projects_id, "rule": "everything"}]}),
        ),
        (
            "unknown application",
            json!({"appRules": [{"appId": "rootshell", "rule": "allow"}]}),
        ),
        (
            "bad application rule",
            json!({"appRules": [{"appId": "files", "rule": "write"}]}),
        ),
    ] {
        let mut body = json!({"username": "erin", "password": "Erin-Password-123!"});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, _, response) = server
            .request("POST", "/api/users", Some(body), admin.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {response}");
        assert_eq!(user_count(&server).await, before, "{case} created a user");
        assert!(!server.state.config.home_for("erin").exists(), "{case}");
    }

    let (status, _, created) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({
                "username": "erin",
                "displayName": "Erin Example",
                "password": "Erin-Password-123!",
                "role": "user",
                "quotaBytes": 5 * 1024 * 1024 * 1024_i64,
                "mustChangePassword": true,
                "groupIds": [group_id, group_id],
                "folderRules": [
                    {"shareId": projects_id, "rule": "write"},
                    {"shareName": "Finance", "rule": "none"}
                ],
                "appRules": [
                    {"appId": "monitor", "rule": "none"},
                    {"appId": "files", "rule": "inherit"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let erin_id = created["id"].as_i64().unwrap();
    assert_eq!(created["mustChangePassword"], true);
    assert_eq!(created["active"], true);
    assert_eq!(created["displayName"], "Erin Example");

    let (_, _, membership) = server
        .request(
            "GET",
            &format!("/api/users/{erin_id}/groups"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(membership["groupIds"], json!([group_id]), "{membership}");

    let (_, _, rules) = server
        .request(
            "GET",
            &format!("/api/users/{erin_id}/access-rules"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(
        rules["folderRules"],
        json!([
            {"shareId": rules["folderRules"][0]["shareId"], "shareName": "Finance", "rule": "none"},
            {"shareId": projects_id, "shareName": "Projects", "rule": "write"}
        ]),
        "{rules}"
    );
    assert_eq!(
        rules["appRules"],
        json!([{"appId": "monitor", "rule": "none"}]),
        "inherit rules are not stored: {rules}"
    );

    // The new account's effective access combines the group and its own rules.
    let access = effective_access_for(&server, &admin, erin_id).await;
    let folder = |name: &str| {
        access["folders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["shareName"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("missing {name}: {access}"))
    };
    assert_eq!(folder("Projects")["level"], "write");
    assert_eq!(folder("Finance")["level"], "none");
    let app = |id: &str| {
        access["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["appId"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing app {id}: {access}"))
    };
    assert_eq!(app("monitor")["allowed"], false);
    assert_eq!(app("backup")["allowed"], true, "granted by the group");

    // The forced password change applies at the first sign-in.
    let erin = server.login("erin", "Erin-Password-123!").await;
    let (status, _, _) = server
        .request("GET", "/api/shares", None, erin.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "password change comes first");

    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_logs WHERE action = 'user.create' AND object_id = ?",
    )
    .bind(erin_id.to_string())
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    assert!(detail.contains("mustChangePassword=true"), "{detail}");
    assert!(detail.contains("groups=[Designers]"), "{detail}");
    assert!(detail.contains("Projects=write"), "{detail}");
    assert!(detail.contains("app:monitor=none"), "{detail}");

    // An account can be created disabled; it cannot sign in until enabled.
    let (status, _, dormant) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "dormant", "password": "Dormant-Pass-123!", "active": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dormant}");
    assert_eq!(dormant["active"], false);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "dormant", "password": "Dormant-Pass-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn desktop_sessions_follow_the_account_and_stay_private() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Nothing saved yet.
    let (status, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["session"], Value::Null);

    let session = json!({
        "version": 1,
        "windows": [
            {"key": "w-a", "appId": "files", "params": {"path": "/Documents"},
             "rect": {"x": 40, "y": 30, "w": 900, "h": 600}, "state": "normal", "minimized": false},
            {"key": "w-b", "appId": "monitor", "rect": null, "state": "maximized", "minimized": true}
        ],
        "focused": "w-a",
        "stage": {"w": 1920, "h": 1022}
    });
    // A write needs the CSRF token like every other change.
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(session.clone()),
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut rx = server.state.events.subscribe();
    let mut from_page = alice.headers_with_csrf();
    from_page.insert("x-rast-desktop", "p-tab1".parse().unwrap());
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(session.clone()),
            from_page.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["updatedAt"].as_i64().expect("a version");

    // The account's other open pages are told at once (live sync), with the
    // page that saved, so that page ignores its own save.
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    let saved = events
        .iter()
        .find(|event| event.kind == "desktop.session")
        .expect("no desktop.session event");
    assert_eq!(
        saved.scope,
        rast::events::EventScope::User(alice.user_id),
        "only the owner's pages see where its windows are"
    );
    assert_eq!(saved.data["origin"], "p-tab1");
    assert_eq!(saved.data["updatedAt"], first);
    assert_eq!(saved.data["session"]["windows"][0]["key"], "w-a");
    // Every save is newer than the one before, even within a millisecond.
    let mut last = first;
    for _ in 0..3 {
        let (_, _, body) = server
            .request(
                "PUT",
                "/api/desktop/session",
                Some(session.clone()),
                alice.headers_with_csrf(),
            )
            .await;
        let next = body["updatedAt"].as_i64().expect("a version");
        assert!(next > last, "{next} after {last}");
        last = next;
    }
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    let anonymous = events
        .iter()
        .filter(|event| event.kind == "desktop.session")
        .collect::<Vec<_>>();
    assert_eq!(anonymous.len(), 3);
    assert!(anonymous.iter().all(|event| event.data["origin"].is_null()));

    // Another browser of the same account (a new sign-in) gets it back.
    let alice_elsewhere = server.login("alice", USER_PASSWORD).await;
    let (_, _, body) = server
        .request(
            "GET",
            "/api/desktop/session",
            None,
            alice_elsewhere.headers(),
        )
        .await;
    assert_eq!(
        body["session"]["windows"][0]["params"]["path"],
        "/Documents"
    );
    assert_eq!(body["session"]["windows"][1]["state"], "maximized");
    assert_eq!(body["session"]["windows"][1]["minimized"], true);
    assert_eq!(body["session"]["focused"], "w-a");

    // What is inside a window comes back too: scroll positions, typed text.
    let mut with_view = session.clone();
    with_view["windows"][0]["view"] = json!({
        "scroll": [{"path": "div.app>div.fs-table-wrap", "x": 0, "y": 960, "ratio": 0.6, "width": 868}],
        "fields": [{"field": "input|Search this folder…|0", "value": "draft"}]
    });
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(with_view.clone()),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    let view = &body["session"]["windows"][0]["view"];
    assert_eq!(view["fields"], with_view["windows"][0]["view"]["fields"]);
    assert_eq!(view["scroll"][0]["path"], "div.app>div.fs-table-wrap");
    assert_eq!(view["scroll"][0]["y"].as_f64(), Some(960.0));
    assert_eq!(view["scroll"][0]["ratio"].as_f64(), Some(0.6));
    assert_eq!(view["scroll"][0]["width"].as_f64(), Some(868.0));
    assert!(body["session"]["windows"][1].get("view").is_none());
    // Dialogs open in a window, with what was typed in them.
    let mut with_dialog = with_view.clone();
    with_dialog["windows"][0]["dialogs"] = json!([{
        "name": "new-folder",
        "params": {"folder": "/Documents"},
        "view": {"fields": [{"field": "input|New folder|0", "value": "Reports"}]}
    }]);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(with_dialog.clone()),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(
        body["session"]["windows"][0]["dialogs"],
        with_dialog["windows"][0]["dialogs"]
    );
    // The desktop's own dialogs ("Sign out?").
    let mut signing_out = with_dialog.clone();
    signing_out["dialogs"] = json!([{"name": "sign-out"}]);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(signing_out.clone()),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(body["session"]["dialogs"], json!([{"name": "sign-out"}]));
    let mut bad_dialog = with_dialog.clone();
    bad_dialog["windows"][0]["dialogs"][0]["name"] = json!("new folder!");
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(bad_dialog),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut bad_view = with_view.clone();
    bad_view["windows"][0]["view"]["scroll"][0]["ratio"] = json!(3);
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(bad_view),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Other accounts, administrators included, only ever see their own.
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, admin.headers())
        .await;
    assert_eq!(body["session"], Value::Null);

    // Invalid sessions are refused and leave the saved one alone.
    for bad in [
        json!({"version": 1, "windows": [], "focused": "w-x"}),
        json!({"version": 1, "windows": [
            {"key": "w-a", "appId": "files", "rect": {"x": 0, "y": 0, "w": 0, "h": 10}, "state": "normal"}
        ]}),
        json!({"version": 1, "windows": [
            {"key": "w-a", "appId": "files", "state": "normal"},
            {"key": "w-a", "appId": "logs", "state": "normal"}
        ]}),
    ] {
        let (status, _, body) = server
            .request(
                "PUT",
                "/api/desktop/session",
                Some(bad),
                alice.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(json!({"version": 1, "windows": [], "secret": "x"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert!(status.is_client_error());
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(body["session"]["windows"].as_array().map(Vec::len), Some(2));

    // Deleting the account deletes its session.
    let alice_id = server.user_id("alice").await;
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(alice_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM desktop_sessions")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// Access decisions are cached per process; two servers in one process (as
/// in these tests) each have their own accounts with the same ids, and one
/// server's grant must never answer for the other.
#[tokio::test]
async fn access_decisions_are_not_shared_between_servers() {
    let granted = TestServer::start().await;
    let other = TestServer::start().await;
    for server in [&granted, &other] {
        server
            .create_user("admin", ADMIN_PASSWORD, Role::Admin)
            .await;
        server.create_user("alice", USER_PASSWORD, Role::User).await;
    }
    let id = granted.user_id("alice").await;
    assert_eq!(id, other.user_id("alice").await, "same account id on both");
    sqlx::query("INSERT INTO user_app_rules (user_id, app_id, rule) VALUES (?, 'backup', 'allow')")
        .bind(id)
        .execute(&granted.state.db)
        .await
        .unwrap();
    rast::access::bump_generation();

    let alice = granted.login("alice", USER_PASSWORD).await;
    let (status, _, body) = granted
        .request("GET", "/api/backups", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The decision above is cached; the other server's alice has no grant.
    let alice = other.login("alice", USER_PASSWORD).await;
    let (status, _, _) = other
        .request("GET", "/api/backups", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn host_api_reads_and_writes_files_as_they_are() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let call = |method: &str, uri: String, body: Body| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (status, bytes.to_vec())
        }
    };
    // Bytes that are not text, written and read back as they are.
    let bytes: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
    let (status, answer) = call(
        "PUT",
        format!("/v1/files/bytes?userId={id}&path=%2Fdocs%2Fa.bin"),
        Body::from(bytes.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    let (status, _) = call(
        "POST",
        "/v1/files/mkdir".into(),
        Body::from(json!({"userId": id, "path": "/docs"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = call(
        "PUT",
        format!("/v1/files/bytes?userId={id}&path=%2Fdocs%2Fa.bin"),
        Body::from(bytes.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    let written: Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(written["existed"], false);
    assert_eq!(written["entry"]["path"], "/docs/a.bin");
    let (status, read) = call(
        "POST",
        "/v1/files/bytes".into(),
        Body::from(json!({"userId": id, "path": "/docs/a.bin"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read, bytes);
    let (status, answer) = call(
        "PUT",
        format!("/v1/files/bytes?userId={id}&path=%2Fdocs%2Fa.bin"),
        Body::from(vec![1u8, 2, 3]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&answer).unwrap()["existed"],
        true
    );
    let (_, read) = call(
        "POST",
        "/v1/files/bytes".into(),
        Body::from(json!({"userId": id, "path": "/docs/a.bin"}).to_string()),
    )
    .await;
    assert_eq!(read, vec![1u8, 2, 3]);
    // Outside the account's files: refused.
    let (status, _) = call(
        "POST",
        "/v1/files/bytes".into(),
        Body::from(json!({"userId": id, "path": "/../etc/passwd"}).to_string()),
    )
    .await;
    assert!(status.is_client_error(), "{status}");

    assert_eq!(
        rast::apphost::host_api::local_url("0.0.0.0:8720".parse().unwrap()),
        "http://127.0.0.1:8720"
    );
    assert_eq!(
        rast::apphost::host_api::local_url("[::]:9000".parse().unwrap()),
        "http://[::1]:9000"
    );
    assert_eq!(
        rast::apphost::host_api::local_url("127.0.0.1:18748".parse().unwrap()),
        "http://127.0.0.1:18748"
    );
}

#[tokio::test]
async fn window_sessions_show_one_window_and_end() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let app = agent_app(&server).await;
    allow_agent(&server, id).await;
    force_consent(&server, id, "agent", "files").await;
    let call = |method: &str, uri: String| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .extension(app.clone())
            .body(Body::empty())
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let (status, made) = open_window(&server, &app, id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let session_id = made["sessionId"].as_str().expect("session id").to_string();
    let cookie = format!(
        "{}={}",
        made["cookie"].as_str().expect("cookie name"),
        made["token"].as_str().expect("token")
    );
    let mut window = HeaderMap::new();
    window.insert(header::COOKIE, cookie.parse().unwrap());

    // It signs the window in as the account, and says it is a window's.
    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, window.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["user"]["id"], id);
    assert_eq!(me["window"], true);
    // The person's own sessions are not.
    let alice = server.login("alice", USER_PASSWORD).await;
    let (_, _, mine) = server
        .request("GET", "/api/auth/me", None, alice.headers())
        .await;
    assert!(mine.get("window").is_none(), "{mine}");

    // The window changes things from RAST's own address on the server.
    let mut changing = window.clone();
    changing.insert(
        "x-csrf-token",
        me["csrfToken"].as_str().unwrap().parse().unwrap(),
    );
    let local = rast::apphost::host_api::local_url(server.state.config.bind);
    changing.insert(header::ORIGIN, local.parse().unwrap());
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/from-window"})),
            changing,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Its end ends only window sessions: the person's own stays.
    let own: String = sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = ? AND id != ?")
        .bind(id)
        .bind(&session_id)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let (status, closed) = call("DELETE", format!("/v1/users/{id}/window-sessions/{own}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(closed["closed"], false);
    let (status, closed) = call(
        "DELETE",
        format!("/v1/users/{id}/window-sessions/{session_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(closed["closed"], true);
    let (status, _, _) = server.request("GET", "/api/auth/me", None, window).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK);

    // A turned-off account gets none.
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, _) = open_window(&server, &app, id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn host_api_4_keeps_commands_by_run_id() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let call = |method: &str, uri: &str, body: Value| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    // Run ids are checked before the helper is asked.
    for (path, body) in [
        (
            "/v1/terminal/run",
            json!({"userId": id, "command": "true", "timeoutSecs": 5, "runId": "a b"}),
        ),
        (
            "/v1/sandbox/run",
            json!({"userId": id, "command": "true", "timeoutSecs": 5, "runId": ""}),
        ),
        (
            "/v1/terminal/run-result",
            json!({"userId": id, "runId": "x".repeat(65), "waitSecs": 0}),
        ),
        (
            "/v1/sandbox/run-result",
            json!({"userId": id, "runId": "a/b", "waitSecs": 0}),
        ),
    ] {
        let (status, answer) = call("POST", path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {answer}");
    }
}

/// A group's shared workspace: one switch gives its members a shared folder
/// they read and write, first in File Station, told to apps through the
/// host API; turning it off keeps the folder and its files.
#[tokio::test]
async fn group_shared_workspace_gives_members_one_folder() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;
    let _other = create_share(&server, &admin, "Archive").await;
    let roots = |session: &Session| {
        let headers = session.headers();
        let server = &server;
        async move {
            let (status, _, body) = server
                .request("GET", "/api/files/roots", None, headers)
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body.as_array().cloned().unwrap()
        }
    };

    // On when the group is made: the folder is made, members write in it.
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();
    assert_eq!(group["workspace"]["path"], "/shared/DEVELOPER");
    assert_eq!(group["workspace"]["shareName"], "DEVELOPER");
    let share_id = group["workspace"]["shareId"].as_str().unwrap().to_string();
    assert_eq!(group["folderRules"][0]["shareName"], "DEVELOPER");
    assert_eq!(group["folderRules"][0]["rule"], "write");
    let mine = roots(&alice).await;
    assert_eq!(
        mine[0]["name"], "DEVELOPER",
        "first in File Station: {mine:?}"
    );
    assert_eq!(mine[0]["group"], "DEVELOPER");
    assert_eq!(mine[0]["perms"], "write");
    assert_eq!(mine[1]["kind"], "home");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/shared/DEVELOPER/src"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "a member writes there: {body}");
    assert!(
        !roots(&bob).await.iter().any(|r| r["name"] == "DEVELOPER"),
        "others see none of it"
    );
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let answer = {
        let request = Request::builder()
            .method("GET")
            .uri("/v1/groups")
            .body(Body::empty())
            .unwrap();
        let response = host.clone().oneshot(request).await.unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    assert_eq!(
        answer["groups"][0]["workspace"], "/shared/DEVELOPER",
        "{answer}"
    );

    // Its folder stays Read & Write for members whatever the rules say.
    let (status, _, group) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "folderRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["workspace"]["shareId"], share_id.as_str());
    assert_eq!(group["folderRules"][0]["rule"], "write");

    // Off: the space closes, the folder and its files stay.
    let (status, _, group) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "folderRules": [{"shareName": "DEVELOPER", "rule": "write"}], "sharedWorkspace": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["workspace"], Value::Null);
    let mine = roots(&alice).await;
    assert_eq!(mine[0]["kind"], "home");
    assert!(mine
        .iter()
        .any(|r| r["name"] == "DEVELOPER" && r.get("group").is_none()));
    let (status, _, body) = server
        .request(
            "GET",
            "/api/files/stat?path=%2Fshared%2FDEVELOPER%2Fsrc",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "its files stay: {body}");

    // On again: the same folder.
    let (_, _, group) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(group["workspace"]["shareId"], share_id.as_str());

    // A group named like a shared folder takes that folder.
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "archive", "members": [bob.user_id], "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["workspace"]["shareName"], "Archive");
    // A name no folder can have is refused before anything is saved.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "..", "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, _, list) = server
        .request("GET", "/api/groups?perPage=50", None, admin.headers())
        .await;
    assert_eq!(list["total"], 2, "{list}");
}

/// Control Panel → Update: administrators see this version and the latest
/// release (looked up in the background); installing goes through the root
/// terminal helper, and without one RAST says how to update by hand.
#[tokio::test]
async fn update_center_shows_releases_and_needs_the_root_helper() {
    // No helper at this address (as in the Terminal test).
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    let (status, _, _) = server
        .request("GET", "/api/system/update", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = server
        .request("GET", "/api/system/update", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["current"], rast::VERSION);
    assert_eq!(body["available"], false);
    assert_eq!(body["latest"], Value::Null);
    assert_eq!(body["helper"]["on"], false);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/system/update/install",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // What the background look found (just now: Check now answers from it).
    let latest = json!({
        "release": {"version": "99.0.0", "name": "RAST 99.0.0", "notes": "## Added\n- Mail",
                    "url": "https://github.com/Enricko/rast/releases/tag/v99.0.0",
                    "publishedAt": "2026-11-30T10:00:00Z"},
        "checkedAt": rast::state::now_ms(),
        "error": null
    });
    rast::db::set_setting(&server.state.db, "update.latest", &latest.to_string())
        .await
        .unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/system/update/check",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true);
    assert_eq!(body["latest"]["version"], "99.0.0");
    assert_eq!(body["latest"]["notes"], "## Added\n- Mail");
    assert_eq!(body["running"], Value::Null);

    let (status, _, body) = server
        .request(
            "POST",
            "/api/system/update/install",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("sudo rast update"),
        "{body}"
    );
    let (_, _, body) = server
        .request("GET", "/api/system/update", None, admin.headers())
        .await;
    assert_eq!(body["running"], Value::Null, "nothing started");
    let (status, _, _) = server
        .request(
            "POST",
            "/api/system/update/install",
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A signed post from the Cloudflare Email Worker.
async fn post_inbound(
    server: &TestServer,
    secret: &str,
    from: &str,
    to: &str,
    raw: &[u8],
) -> (StatusCode, Value) {
    let time = (rast::db::now_ms() / 1000).to_string();
    let signature = rast::mail::inbound::sign(secret, &time, from, to, raw);
    let mut headers = HeaderMap::new();
    headers.insert("x-rast-mail-from", from.parse().unwrap());
    headers.insert("x-rast-mail-to", to.parse().unwrap());
    headers.insert("x-rast-mail-time", time.parse().unwrap());
    headers.insert("x-rast-mail-signature", signature.parse().unwrap());
    let (status, bytes) = server
        .request_raw(
            "POST",
            "/api/mail/inbound",
            raw.to_vec(),
            "message/rfc822",
            headers,
        )
        .await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn mail_keeps_personal_and_shared_addresses() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;

    // Before a domain: no addresses; the settings are administrators'.
    let (status, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domain"], Value::Null);
    assert_eq!(body["addresses"], json!([]));
    let (status, _, _) = server
        .request("GET", "/api/mail/admin", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "Lufria.Tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domain"], "lufria.tech");
    let made: Vec<&str> = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["address"].as_str().unwrap())
        .collect();
    for address in ["admin@lufria.tech", "alice@lufria.tech", "bob@lufria.tech"] {
        assert!(made.contains(&address), "{made:?}");
    }

    // dev@ for the DEV group (alice is in it).
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO groups (name, description, created_at, updated_at) VALUES ('DEV', '', 0, 0) RETURNING id",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO group_members (group_id, user_id, added_at) VALUES (?, ?, 0)")
        .bind(group)
        .bind(alice.user_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/addresses",
            Some(json!({"localPart": "dev", "displayName": "Dev Team",
                        "members": [{"kind": "group", "id": group}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/addresses",
            Some(json!({"localPart": "alice"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (_, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    let held: Vec<(String, i64)> = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["address"].as_str().unwrap().to_string(),
                a["id"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        held.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        vec!["alice@lufria.tech", "dev@lufria.tech"]
    );
    let alice_box = held[0].1;
    let dev_box = held[1].1;
    let (_, _, body) = server
        .request("GET", "/api/mail", None, bob.headers())
        .await;
    assert_eq!(body["addresses"].as_array().unwrap().len(), 1);
    let bob_box = body["addresses"][0]["id"].as_i64().unwrap();

    // Receiving: off until a secret is made; signed posts only.
    let raw = "Message-ID: <abc@example.com>\r\n\
From: \"Sari W\" <sari@example.com>\r\n\
To: dev@lufria.tech\r\n\
Subject: Server plan\r\n\
Date: Sat, 28 Nov 2026 10:00:00 +0700\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>The plan is <b>ready</b>.</p><script>alert(1)</script><img src=\"https://tracker.example/p.png\">\r\n\
--b1\r\n\
Content-Type: application/pdf; name=\"plan.pdf\"\r\n\
Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b1--\r\n";
    let (status, _) = post_inbound(
        &server,
        "nothing yet",
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let (status, _) = post_inbound(
        &server,
        "wrong",
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "nobody@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "Dev+alerts@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["id"].as_i64().unwrap();
    // The Worker posting again keeps one copy.
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!((status, body["id"].as_i64()), (StatusCode::OK, Some(first)));

    let (status, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=inbox",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let listed = &body["threads"][0];
    assert_eq!(listed["subject"], "Server plan");
    assert_eq!(listed["unread"], 1);
    assert_eq!(listed["hasAttachments"], true);
    assert_eq!(listed["participants"][0]["name"], "Sari W");
    let thread = listed["threadId"].as_i64().unwrap();
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=inbox",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(body["total"], 0);
    let (_, _, body) = server
        .request("GET", "/api/notifications?limit=5", None, alice.headers())
        .await;
    let items = body["items"].as_array().cloned().unwrap_or_default();
    assert!(
        items
            .iter()
            .any(|n| n["appId"] == "mail" && n["title"] == "Sari W"),
        "{body}"
    );

    // Reading it.
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["messages"][0]["hasHtml"], true);
    assert_eq!(body["messages"][0]["attachments"][0]["name"], "plan.pdf");
    let index = body["messages"][0]["attachments"][0]["index"]
        .as_i64()
        .unwrap();
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    assert_eq!(body["addresses"][1]["counts"].get("inbox"), None, "{body}");
    let (status, headers, page) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{first}/html"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(
        policy.contains("script-src 'none'") && policy.contains("img-src data:;"),
        "{policy}"
    );
    assert!(!policy.contains("allow-scripts"));
    assert_eq!(headers["x-rast-remote-images"], "1");
    assert!(page.as_str().unwrap().contains("The plan is <b>ready</b>"));
    let (_, headers, _) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{first}/html?images=1"),
            None,
            alice.headers(),
        )
        .await;
    assert!(headers[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("img-src data: https: http:"));
    let (status, bytes) = server
        .request_raw(
            "GET",
            &format!("/api/mail/messages/{first}/attachments/{index}"),
            Vec::new(),
            "text/plain",
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"%PDF-1.4\n");

    // Mail to other domains waits for sending to be set up; the server's
    // own addresses get theirs right away.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": dev_box, "to": ["sari@example.com"], "subject": "Re: Server plan", "text": "Thanks", "replyTo": first})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("Control Panel"), "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": bob_box, "to": ["bob@lufria.tech"], "subject": "x", "text": "x"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, bytes) = server
        .request_raw(
            "POST",
            "/api/mail/uploads?name=notes.txt",
            b"hello".to_vec(),
            "text/plain",
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let upload: Value = serde_json::from_slice(&bytes).unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": dev_box, "to": ["Bob <bob@lufria.tech>"], "subject": "Re: Server plan",
                        "text": "Looks good", "html": "<p>Looks <b>good</b></p>", "replyTo": first,
                        "attachments": [upload]})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["threadId"], thread,
        "the answer joins the conversation"
    );
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["direction"], "out");
    assert_eq!(messages[1]["status"], "sent");
    assert_eq!(messages[1]["from"]["name"], "Dev Team");
    assert_eq!(messages[1]["sentBy"]["me"], true);
    assert_eq!(messages[1]["attachments"][0]["name"], "notes.txt");
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=inbox",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(body["total"], 1, "{body}");
    let bob_thread = body["threads"][0]["threadId"].as_i64().unwrap();
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{bob_thread}?folder=inbox"),
            None,
            bob.headers(),
        )
        .await;
    let to_bob = body["messages"][0]["id"].as_i64().unwrap();
    assert_eq!(body["messages"][0]["from"]["address"], "dev@lufria.tech");

    // Bob answers; it lands in dev@'s conversation.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": bob_box, "to": ["dev@lufria.tech"], "subject": "Re: Server plan", "text": "Great", "replyTo": to_bob})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["messages"].as_array().unwrap().len(), 3, "{body}");
    assert_eq!(body["messages"][2]["from"]["address"], "bob@lufria.tech");

    // Search.
    for (query, total) in [
        ("from:sari", 1),
        ("plan", 1),
        ("has:attachment", 1),
        ("nothing-here", 0),
    ] {
        let (_, _, body) = server
            .request(
                "GET",
                &format!("/api/mail/threads?box={dev_box}&folder=all&q={query}"),
                None,
                alice.headers(),
            )
            .await;
        assert_eq!(body["total"], total, "{query}: {body}");
    }

    // Archive, Trash, delete for good.
    let act = |action: &str, folder: &str| json!({"threadIds": [thread], "folder": folder, "action": action});
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("archive", "inbox")),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev_box}&folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 0);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("delete", "all")),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("trash", "all")),
            alice.headers_with_csrf(),
        )
        .await;
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev_box}&folder=trash"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 1);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("delete", "trash")),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], 3);
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{first}/raw"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Drafts.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": alice_box, "to": ["x@example.com"], "subject": "Later", "text": "half"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=drafts",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["threads"][0]["participants"][0]["name"], "Draft");
    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/mail/drafts/{draft}"),
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=drafts",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 0);

    // Turning dev@ off takes it from alice.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/mail/admin/addresses/{dev_box}"),
            Some(json!({"enabled": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    assert_eq!(body["addresses"].as_array().unwrap().len(), 1);
    let (status, _) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        b"Subject: x\r\n\r\ny",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A small SMTP server: takes one message and hands back what it got.
async fn fake_smtp() -> (u16, tokio::task::JoinHandle<(Vec<String>, String)>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut commands = Vec::new();
        let mut data = String::new();
        write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            let upper = line.to_ascii_uppercase();
            commands.push(line.clone());
            let answer: &[u8] = if upper.starts_with("EHLO") {
                b"250-fake\r\n250 8BITMIME\r\n"
            } else if upper.starts_with("DATA") {
                write.write_all(b"354 go on\r\n").await.unwrap();
                while let Ok(Some(body)) = lines.next_line().await {
                    if body == "." {
                        break;
                    }
                    data.push_str(&body);
                    data.push('\n');
                }
                b"250 queued\r\n"
            } else if upper.starts_with("QUIT") {
                write.write_all(b"221 bye\r\n").await.unwrap();
                break;
            } else {
                b"250 ok\r\n"
            };
            write.write_all(answer).await.unwrap();
        }
        (commands, data)
    });
    (port, task)
}

#[tokio::test]
async fn mail_to_other_domains_goes_out_over_smtp() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    let (port, smtp) = fake_smtp().await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/smtp",
            Some(json!({"host": "127.0.0.1", "port": port, "security": "none"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["smtp"]["port"], port);
    let (_, _, body) = server
        .request("GET", "/api/mail", None, admin.headers())
        .await;
    assert_eq!(body["sending"], true);
    let from = body["addresses"][0]["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(
                json!({"from": from, "to": ["Sari <sari@example.com>"], "bcc": ["boss@example.com"],
                        "subject": "Hello from RAST", "text": "Hi Sari"}),
            ),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_i64().unwrap();
    let (commands, data) = tokio::time::timeout(std::time::Duration::from_secs(20), smtp)
        .await
        .expect("the message reached the SMTP server")
        .unwrap();
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("MAIL FROM:<admin@lufria.tech>")),
        "{commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("RCPT TO:<sari@example.com>")),
        "{commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("RCPT TO:<boss@example.com>")),
        "{commands:?}"
    );
    assert!(data.contains("Subject: Hello from RAST"), "{data}");
    assert!(data.contains("Hi Sari"), "{data}");
    assert!(
        !data.to_ascii_lowercase().contains("bcc:"),
        "Bcc stays out of the message: {data}"
    );
    // The sent copy says it went.
    let mut status = String::new();
    for _ in 0..50 {
        status = sqlx::query_scalar("SELECT status FROM mail_messages WHERE id = ?")
            .bind(id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        if status != "sending" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(status, "sent");
}

/// Talk SMTP: the greeting, then one reply per command (a whole multi-line
/// reply each).
async fn smtp_talk(port: u16, commands: &[&str]) -> Vec<String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut replies = Vec::new();
    async fn reply(
        lines: &mut tokio::io::Lines<BufReader<tokio::net::tcp::OwnedReadHalf>>,
    ) -> String {
        let mut text = String::new();
        loop {
            let Ok(Some(line)) = lines.next_line().await else {
                return text;
            };
            text.push_str(&line);
            text.push('\n');
            if line.as_bytes().get(3) != Some(&b'-') {
                return text;
            }
        }
    }
    replies.push(reply(&mut lines).await);
    for command in commands {
        write
            .write_all(format!("{command}\r\n").as_bytes())
            .await
            .unwrap();
        replies.push(reply(&mut lines).await);
    }
    replies
}

/// Control Panel and Mail update live: every change they show is announced
/// on the event stream to the accounts that see it.
#[tokio::test]
async fn control_panel_and_mail_hear_their_changes() {
    use rast::events::EventScope;
    let server = TestServer::start().await;
    let mut rx = server.state.events.subscribe();
    let admin = mail_setup(&server).await;
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    // The domain: Control Panel (administrators) and every Mail window.
    let admin_event = events
        .iter()
        .find(|e| e.kind == "mail.admin")
        .expect("mail.admin");
    assert_eq!(admin_event.scope, EventScope::Admin);
    let everyone = events
        .iter()
        .find(|e| e.kind == "mail.changed" && e.data["reason"] == "settings")
        .expect("mail.changed for every account");
    assert_eq!(everyone.scope, EventScope::Broadcast);
    // Signing in: Profile's session list and Users' last sign-in.
    let signed_in = events
        .iter()
        .find(|e| e.kind == "session.changed" && e.data["userId"] == admin.user_id)
        .expect("session.changed on sign-in");
    assert_eq!(signed_in.scope, EventScope::UserAndAdmin(admin.user_id));
    assert!(events
        .iter()
        .any(|e| e.kind == "user.changed" && e.data["event"] == "signed_in"));

    // A queue action or another admin setting announces mail.admin only.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"hostname": "mail.lufria.tech", "receive": false, "port": 2525, "bind": "", "certPath": "", "keyPath": ""})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    assert!(
        events.iter().any(|e| e.kind == "mail.admin"),
        "{:?}",
        events.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    assert!(!events.iter().any(|e| e.kind == "mail.changed"));
    // Reading is no change.
    let (status, _, _) = server
        .request("GET", "/api/mail/admin", None, admin.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK);
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    assert!(!events.iter().any(|e| e.kind == "mail.admin"));

    // Signing in and out elsewhere reaches Profile and Users.
    let dana = server.login("dana", USER_PASSWORD).await;
    let (status, _, body) = server
        .request("POST", "/api/auth/logout", None, dana.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let dana_sessions = events
        .iter()
        .filter(|e| e.kind == "session.changed" && e.data["userId"] == dana.user_id)
        .count();
    assert_eq!(dana_sessions, 2, "sign-in and sign-out");
}

async fn mail_setup(server: &TestServer) -> Session {
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("dana", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    admin
}

async fn wait_for_status(server: &TestServer, id: i64, not: &str) -> (String, String) {
    let mut found = (String::new(), String::new());
    for _ in 0..200 {
        found = sqlx::query_as("SELECT status, status_detail FROM mail_messages WHERE id = ?")
            .bind(id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        if found.0 != not {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    found
}

#[tokio::test]
async fn mail_server_takes_mail_for_its_own_addresses_only() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["server"]["status"]["running"], true, "{body}");
    assert_eq!(body["server"]["status"]["tls"], true, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    assert_ne!(port, 0);

    let message = "From: Sari <sari@sender.invalid>\r\nTo: dana@lufria.tech\r\nSubject: Over SMTP\r\nMessage-ID: <smtp-1@sender.invalid>\r\n\r\nHello Dana\r\n..dot line\r\n.";
    let replies = smtp_talk(
        port,
        &[
            "EHLO sender.invalid",
            "MAIL FROM:<sari@sender.invalid> SIZE=200",
            "RCPT TO:<nobody@lufria.tech>",
            "RCPT TO:<someone@gmail.com>",
            "RCPT TO:<Dana@Lufria.tech>",
            "DATA",
            message,
            "QUIT",
        ],
    )
    .await;
    assert!(
        replies[0].starts_with("220 mail.lufria.tech"),
        "{replies:?}"
    );
    assert!(
        replies[1].contains("STARTTLS") && replies[1].contains("SIZE"),
        "{replies:?}"
    );
    assert!(replies[2].starts_with("250"), "{replies:?}");
    assert!(replies[3].starts_with("550 5.1.1"), "{replies:?}");
    assert!(
        replies[4].starts_with("550 5.7.1"),
        "never a relay: {replies:?}"
    );
    assert!(replies[5].starts_with("250"), "{replies:?}");
    assert!(replies[6].starts_with("354"), "{replies:?}");
    assert!(replies[7].starts_with("250 2.0.0"), "{replies:?}");
    assert!(replies[8].starts_with("221"), "{replies:?}");

    // Over STARTTLS too, with the certificate RAST made for itself.
    let tls = lettre::transport::smtp::client::TlsParameters::builder("mail.lufria.tech".into())
        .dangerous_accept_invalid_certs(true)
        .build_rustls()
        .unwrap();
    let mailer =
        lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::builder_dangerous("127.0.0.1")
            .port(port)
            .tls(lettre::transport::smtp::client::Tls::Required(tls))
            .build();
    let email = lettre::Message::builder()
        .from("Rina <rina@sender.invalid>".parse().unwrap())
        .to("dana@lufria.tech".parse().unwrap())
        .subject("Over TLS")
        .body("Hi again".to_string())
        .unwrap();
    use lettre::AsyncTransport;
    mailer.send(email).await.expect("sent over STARTTLS");

    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT m.subject, m.folder, m.file FROM mail_messages m
           JOIN mail_addresses a ON a.id = m.address_id
         WHERE a.address = 'dana@lufria.tech' ORDER BY m.id",
    )
    .fetch_all(&server.state.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "Over SMTP");
    assert_eq!(rows[0].1, "inbox");
    assert_eq!(rows[1].0, "Over TLS");
    let raw = std::fs::read_to_string(server.state.config.data_dir.join("mail").join(&rows[0].2))
        .unwrap();
    assert!(
        raw.starts_with("Authentication-Results: mail.lufria.tech"),
        "{raw}"
    );
    assert!(raw.contains("Received: from sender.invalid"), "{raw}");
    assert!(raw.contains("with ESMTP id"), "{raw}");
    assert!(
        raw.contains("\r\n.dot line\r\n"),
        "dots are unstuffed: {raw}"
    );
    let raw = std::fs::read_to_string(server.state.config.data_dir.join("mail").join(&rows[1].2))
        .unwrap();
    assert!(raw.contains("with ESMTPS id"), "{raw}");

    // Turning it off stops it.
    let (_, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": false, "port": 0})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(body["server"]["status"]["running"], false, "{body}");
}

#[tokio::test]
async fn mail_goes_straight_to_other_servers_signed_and_retries_through_a_queue() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/sending",
            Some(json!({"mode": "direct"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sending"]["mode"], "direct");
    let record = body["dkim"]["recordValue"].as_str().unwrap().to_string();
    assert!(record.starts_with("v=DKIM1; k=rsa; p=MIIB"), "{record}");

    let (port, smtp) = fake_smtp().await;
    server
        .state
        .mail
        .set_direct_override(Some(("127.0.0.1".into(), port)));
    let (_, _, body) = server
        .request("GET", "/api/mail", None, admin.headers())
        .await;
    assert_eq!(body["sending"], true);
    let from = body["addresses"][0]["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": from, "to": ["sari@example.com"], "subject": "Direct", "text": "Hi"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_i64().unwrap();
    let (commands, data) = tokio::time::timeout(std::time::Duration::from_secs(20), smtp)
        .await
        .expect("the message reached the other server")
        .unwrap();
    assert!(
        commands
            .iter()
            .any(|c| c.to_ascii_uppercase().starts_with("EHLO MAIL.LUFRIA.TECH")),
        "{commands:?}"
    );
    assert!(
        data.starts_with("DKIM-Signature: v=1; a=rsa-sha256;"),
        "{data}"
    );
    assert!(data.contains("d=lufria.tech"), "{data}");
    assert_eq!(wait_for_status(&server, id, "sending").await.0, "sent");

    // A server that refuses for good: the message fails and says why.
    let (_, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1"})),
            admin.headers_with_csrf(),
        )
        .await;
    let own = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    server
        .state
        .mail
        .set_direct_override(Some(("127.0.0.1".into(), own)));
    let (_, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": from, "to": ["x@elsewhere.test"], "subject": "Refused", "text": "Hi"})),
            admin.headers_with_csrf(),
        )
        .await;
    let id = body["id"].as_i64().unwrap();
    let (status, detail) = wait_for_status(&server, id, "sending").await;
    assert_eq!(status, "failed");
    assert!(detail.contains("Relaying denied"), "{detail}");
    let (_, _, body) = server
        .request("GET", "/api/mail/admin", None, admin.headers())
        .await;
    assert_eq!(body["sending"]["queue"]["waiting"], 0, "{body}");
    assert_eq!(
        body["sending"]["queue"]["items"][0]["status"], "failed",
        "{body}"
    );
}

#[tokio::test]
async fn mail_services_post_to_a_webhook_with_a_key() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/hook/key",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let key = body["key"].as_str().unwrap().to_string();
    let raw = b"From: Mailgun Test <t@sender.invalid>\r\nTo: dana@lufria.tech\r\nSubject: Via hook\r\nMessage-ID: <hook-1@sender.invalid>\r\n\r\nHi\r\n";
    let (status, _) = server
        .request_raw(
            "POST",
            "/api/mail/inbound/hook/not-the-key",
            raw.to_vec(),
            "message/rfc822",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, bytes) = server
        .request_raw(
            "POST",
            &format!("/api/mail/inbound/hook/{key}?to=dana@lufria.tech"),
            raw.to_vec(),
            "message/rfc822",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer["delivered"], 1);
    // Postmark's JSON, and a recipient the server does not have.
    let postmark = json!({
        "OriginalRecipient": "dana@lufria.tech",
        "RawEmail": "From: p@sender.invalid\r\nTo: dana@lufria.tech\r\nSubject: Postmark\r\n\r\nHi\r\n",
    });
    let (_, bytes) = server
        .request_raw(
            "POST",
            &format!("/api/mail/inbound/hook/{key}"),
            serde_json::to_vec(&postmark).unwrap(),
            "application/json",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["delivered"],
        1
    );
    let (status, bytes) = server
        .request_raw(
            "POST",
            &format!("/api/mail/inbound/hook/{key}?to=nobody@lufria.tech"),
            raw.to_vec(),
            "message/rfc822",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["delivered"],
        0
    );
    let subjects: Vec<String> = sqlx::query_scalar(
        "SELECT m.subject FROM mail_messages m JOIN mail_addresses a ON a.id = m.address_id
         WHERE a.address = 'dana@lufria.tech' ORDER BY m.id",
    )
    .fetch_all(&server.state.db)
    .await
    .unwrap();
    assert_eq!(subjects, vec!["Via hook", "Postmark"]);

    // IMAP mailboxes: a sign-in test that cannot connect says so.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/fetch/test",
            Some(json!({"host": "127.0.0.1", "port": port, "security": "none", "username": "me", "password": "pw"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/fetch",
            Some(json!({"host": "imap.example.com", "username": "me", "password": "pw", "enabled": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetch"][0]["port"], 993, "{body}");
    assert!(body["fetch"][0].get("password").is_none());
    let id = body["fetch"][0]["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "DELETE",
            &format!("/api/mail/admin/fetch/{id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetch"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn studio_projects_are_announced_to_their_owner() {
    use rast::events::EventScope;
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/site"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let mut rx = server.state.events.subscribe();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/studio/projects",
            Some(json!({"name": "Site", "folder": "/site", "mode": "static"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["project"]["id"]
        .as_str()
        .expect("project id")
        .to_string();
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    let created = events
        .iter()
        .find(|e| e.kind == "studio.changed")
        .expect("studio.changed on create");
    assert_eq!(created.data["projectId"], id.as_str());
    assert_eq!(created.data["reason"], "created");
    assert_eq!(created.scope, EventScope::UserAndAdmin(admin.user_id));

    let (status, _, body) = server
        .request(
            "DELETE",
            &format!("/api/studio/projects/{id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    assert!(events
        .iter()
        .any(|e| e.kind == "studio.changed" && e.data["reason"] == "deleted"));
}

#[tokio::test]
async fn control_panel_is_always_available_to_users_with_restricted_endpoints() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;

    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Group or direct rule attempting to deny Control Panel is rejected.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "NoControlPanel",
                "appRules": [{"appId": "controlpanel", "rule": "none"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", alice.user_id),
            Some(json!({
                "folderRules": [],
                "appRules": [{"appId": "controlpanel", "rule": "none"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Even if a legacy DB row denied controlpanel, app_access keeps it allowed.
    sqlx::query(
        "INSERT INTO user_app_rules (user_id, app_id, rule) VALUES (?, 'controlpanel', 'none')",
    )
    .bind(alice.user_id)
    .execute(&server.state.db)
    .await
    .unwrap();
    rast::access::bump_generation();

    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["permissions"]["apps"]["controlpanel"]["allowed"], true);

    // Non-admin can read safe basic system summary and redacted component health.
    let (status, _, summary) = server
        .request("GET", "/api/system/summary", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["product"], "RAST");
    assert!(summary.get("database").is_none());
    assert!(summary.get("counts").is_none());
    assert!(summary["server"].get("dataDir").is_none());
    assert!(summary["server"].get("storageDir").is_none());

    let (status, _, comps) = server
        .request("GET", "/api/system/components", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{comps}");
    let storage_comp = comps["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "storage")
        .unwrap();
    assert!(
        !storage_comp["detail"]
            .as_str()
            .unwrap_or("")
            .contains(&server.state.config.storage_dir.display().to_string()),
        "non-admin must not see raw server paths: {storage_comp}"
    );

    // Admin-only Control Panel endpoints remain strictly forbidden to regular users.
    for (method, path) in [
        ("GET", "/api/system/info"),
        ("GET", "/api/settings"),
        ("GET", "/api/settings/storage"),
        ("GET", "/api/users"),
        ("GET", "/api/groups"),
        ("GET", "/api/shares"),
        ("GET", "/api/system/update"),
        ("GET", "/api/mail/admin"),
    ] {
        let (status, _, _) = server.request(method, path, None, alice.headers()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-admin must stay forbidden from {method} {path}"
        );
    }
}

// ---------------------------------------------------------------------------
// Security audit regressions (security-audit-skill/RAST/run-1)
// ---------------------------------------------------------------------------

/// Mail on `lufria.tech` with `dev@` shared by `holders` (through a group).
/// Returns the shared address's id.
async fn mail_with_shared_address(server: &TestServer, admin: &Session, holders: &[i64]) -> i64 {
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO groups (name, description, created_at, updated_at) VALUES ('DEV', '', 0, 0) RETURNING id",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    for holder in holders {
        sqlx::query("INSERT INTO group_members (group_id, user_id, added_at) VALUES (?, ?, 0)")
            .bind(group)
            .bind(holder)
            .execute(&server.state.db)
            .await
            .unwrap();
    }
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/addresses",
            Some(json!({"localPart": "dev", "members": [{"kind": "group", "id": group}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sqlx::query_scalar("SELECT id FROM mail_addresses WHERE address = 'dev@lufria.tech'")
        .fetch_one(&server.state.db)
        .await
        .unwrap()
}

/// frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address
/// — a draft is its author's alone, also in a shared mailbox.
#[tokio::test]
async fn shared_mailbox_drafts_stay_with_their_author() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let dev = mail_with_shared_address(&server, &admin, &[alice.user_id, bob.user_id]).await;

    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": dev, "to": ["x@example.com"], "subject": "Plan", "text": "half", "html": "<p>half</p>"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let thread: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(draft)
        .fetch_one(&server.state.db)
        .await
        .unwrap();

    // The author sees it.
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev}&folder=drafts"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 1, "{body}");

    // The other holder of dev@ never does: not listed, counted, opened,
    // changed, thrown away or moved.
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev}&folder=drafts"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(body["total"], 0, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/mail", None, bob.headers())
        .await;
    let counted = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == dev)
        .map(|a| a["counts"]["drafts"].clone())
        .unwrap_or(Value::Null);
    assert!(counted.is_null() || counted == 0, "{body}");
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=drafts"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{draft}"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": dev, "draftId": draft, "subject": "Plan", "text": "bob was here"})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/mail/drafts/{draft}"),
            None,
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for body in [
        json!({"ids": [draft], "action": "trash"}),
        json!({"threadIds": [thread], "folder": "drafts", "action": "trash"}),
    ] {
        let (status, _, _) = server
            .request(
                "POST",
                "/api/mail/messages/action",
                Some(body),
                bob.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // The draft is untouched.
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=drafts"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["messages"][0]["folder"], "drafts");
    assert_eq!(body["messages"][0]["draft"]["text"], "half");
}

/// Audit: frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address
/// A draft keeps its HTML only when it is plain formatting the compose editor
/// can show inertly; anything else is kept as text alone.
#[tokio::test]
async fn mail_drafts_keep_only_inert_html() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let dev = mail_with_shared_address(&server, &admin, &[alice.user_id]).await;

    let save = |html: &'static str, draft: Option<i64>| {
        let mut body = json!({"from": dev, "to": ["x@example.com"], "subject": "Plan", "text": "half", "html": html});
        if let Some(id) = draft {
            body["draftId"] = json!(id);
        }
        body
    };
    let stored = |id: i64| {
        let pool = server.state.db.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT draft_json FROM mail_messages WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    // The audit's chain: a srcdoc frame that loads a same-origin script.
    let planted = "<p>half</p><iframe srcdoc=\"<script src=/api/mail/messages/1/attachments/0></script>\"></iframe>";
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(save(planted, None)),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let thread: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(draft)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let opened = || async {
        let (status, _, body) = server
            .request(
                "GET",
                &format!("/api/mail/threads/{thread}?folder=drafts"),
                None,
                alice.headers(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["messages"][0]["draft"].clone()
    };
    let body = opened().await;
    assert!(body.is_object(), "{body}");
    let html = body["html"].as_str().unwrap_or_default();
    assert!(
        !html.contains("iframe") && !html.contains("srcdoc"),
        "{body}"
    );
    assert_eq!(body["text"], "half", "{body}");
    assert!(!stored(draft).await.contains("srcdoc"));

    // Updating a draft is checked the same way.
    for planted in [
        "<img src=x onerror=alert(1)>",
        "<a href=\"jav&#x61;script:alert(1)\">x</a>",
        "<span style=\"position:fixed;inset:0\">cover</span>",
    ] {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/mail/drafts",
                Some(save(planted, Some(draft))),
                alice.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let body = opened().await;
        assert_eq!(
            body["html"].as_str().unwrap_or_default(),
            "",
            "{planted}: {body}"
        );
    }

    // The editor's own formatting stays.
    let own = "<div>half <b>bold</b> <a href=\"https://example.com\">link</a></div>";
    server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(save(own, Some(draft))),
            alice.headers_with_csrf(),
        )
        .await;
    let body = opened().await;
    assert_eq!(body["html"], own, "{body}");
}

/// Audit: frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address
/// (second half of the chain: a same-origin `<script src>` pointing at an
/// attachment). Attachments are downloads: always sent as
/// `application/octet-stream`, which a browser with `nosniff` never runs as a
/// script, style or page, whatever type the sender wrote.
#[tokio::test]
async fn mail_attachments_are_sent_as_plain_bytes() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    mail_with_shared_address(&server, &admin, &[alice.user_id]).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let raw = "From: Sari <sari@example.com>\r\n\
To: dev@lufria.tech\r\n\
Subject: Files\r\n\
Message-ID: <files-1@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/plain\r\n\
\r\n\
see attached\r\n\
--b1\r\n\
Content-Type: text/javascript; name=\"x.js\"\r\n\
Content-Disposition: attachment; filename=\"x.js\"\r\n\
\r\n\
parent.hits.push(document.cookie)\r\n\
--b1\r\n\
Content-Type: text/html; name=\"x.html\"\r\n\
Content-Disposition: attachment; filename=\"x.html\"\r\n\
\r\n\
<script>alert(1)</script>\r\n\
--b1\r\n\
Content-Type: text/css; name=\"x.css\"\r\n\
Content-Disposition: attachment; filename=\"x.css\"\r\n\
\r\n\
body{background:red}\r\n\
--b1--\r\n";
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_i64().unwrap();
    for (index, content) in [
        (0, "parent.hits.push(document.cookie)"),
        (1, "<script>alert(1)</script>"),
        (2, "body{background:red}"),
    ] {
        let (status, headers, body) = server
            .request(
                "GET",
                &format!("/api/mail/messages/{id}/attachments/{index}"),
                None,
                alice.headers(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{index}: {body}");
        assert_eq!(
            headers.get("content-type").unwrap(),
            "application/octet-stream",
            "{index}"
        );
        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert!(headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attachment;"));
        assert_eq!(
            body.as_str().unwrap_or_default().trim_end(),
            content,
            "{index}"
        );
    }
}

/// Audit: studio-runner-spawn-inherits-service-uid-data-dir-secrets
/// Studio runs project code as RAST's own service account, so only
/// administrators use it: a direct or group allow rule gives a
/// non-administrator nothing.
#[tokio::test]
async fn studio_is_for_administrators_whatever_a_rule_says() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;

    // alice: a direct allow; bob: a group allow.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", alice.user_id),
            Some(json!({"folderRules": [], "appRules": [{"appId": "studio", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let now = rast::db::now_ms();
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO groups (name, description, created_at, updated_at) VALUES ('Builders', '', ?, ?) RETURNING id",
    )
    .bind(now)
    .bind(now)
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO group_members (group_id, user_id, added_at) VALUES (?, ?, ?)")
        .bind(group)
        .bind(bob.user_id)
        .bind(now)
        .execute(&server.state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO group_app_rules (group_id, app_id, rule) VALUES (?, 'studio', 'allow')",
    )
    .bind(group)
    .execute(&server.state.db)
    .await
    .unwrap();

    for user in [&alice, &bob] {
        let (status, _, body) = server
            .request("GET", "/api/studio/projects", None, user.headers())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, _, body) = server
            .request(
                "POST",
                "/api/studio/projects",
                Some(json!({"name": "x", "folder": "/home/x", "mode": "web"})),
                user.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_projects")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(count, 0);

    // Administrators keep it.
    let (status, _, body) = server
        .request("GET", "/api/studio/projects", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// ---------------------------------------------------------------------------
// Scoped app window sessions (host API 8): Audit apphost/window-session-unbound-user
// ---------------------------------------------------------------------------

const SENSITIVE: [&str; 6] = [
    "controlpanel",
    "terminal",
    "studio",
    "backup",
    "packages",
    "applications",
];

/// RAST AI (`agent`) installed and running, as the host API's token check
/// leaves it for its requests.
async fn agent_app(server: &TestServer) -> std::sync::Arc<rast::apphost::App> {
    rast::access::set_app_installed(&server.state.db, "agent", true)
        .await
        .expect("install agent");
    let spec =
        serde_json::from_value(json!({"id": "agent", "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap();
    let app = rast::apphost::App::for_tests(
        "agent",
        spec,
        server.state.config.data_dir.join("apps/agent"),
    );
    server.state.apps.insert_for_tests(app.clone());
    app
}

/// Let a non-administrator open RAST AI (an explicit allow, as Control
/// Panel gives it).
async fn allow_agent(server: &TestServer, user: i64) {
    sqlx::query(
        "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at) VALUES (?, 'agent', 'allow', 0)",
    )
    .bind(user)
    .execute(&server.state.db)
    .await
    .unwrap();
    rast::access::bump_generation();
}

/// `POST /v1/users/{user}/window-sessions` from `caller`, naming `target`.
async fn open_window(
    server: &TestServer,
    caller: &std::sync::Arc<rast::apphost::App>,
    user: i64,
    target: Option<&str>,
) -> (StatusCode, Value) {
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let body = match target {
        Some(app) => Body::from(json!({ "app": app }).to_string()),
        None => Body::empty(),
    };
    let request = Request::builder()
        .method("POST")
        .uri(format!("/v1/users/{user}/window-sessions"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(caller.clone())
        .body(body)
        .expect("request");
    let response = host.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
    )
}

/// The window session a host API answer made, with the CSRF token its
/// `/api/auth/me` gives.
async fn window_session(server: &TestServer, made: &Value, user_id: i64) -> Session {
    let cookie = format!(
        "{}={}",
        made["cookie"].as_str().expect("cookie name"),
        made["token"].as_str().expect("token")
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let (status, _, me) = server.request("GET", "/api/auth/me", None, headers).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    Session {
        cookie,
        csrf: me["csrfToken"].as_str().expect("csrf").to_string(),
        user_id,
    }
}

/// `POST /api/auth/window-consents` from the account's own session.
async fn allow_window(
    server: &TestServer,
    session: &Session,
    caller: &str,
    app: &str,
    password: &str,
    code: &str,
) -> (StatusCode, Value) {
    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/window-consents",
            Some(json!({"caller": caller, "app": app, "password": password, "code": code})),
            session.headers_with_csrf(),
        )
        .await;
    (status, body)
}

async fn window_session_count(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE window_app IS NOT NULL")
        .fetch_one(&server.state.db)
        .await
        .unwrap()
}

/// A consent row written straight to the database, as if the account had
/// given it: the host API must refuse what it may never open anyway.
async fn force_consent(server: &TestServer, user: i64, caller: &str, app: &str) {
    sqlx::query(
        "INSERT OR IGNORE INTO window_consents (user_id, caller, app_id, created_at) VALUES (?, ?, ?, 0)",
    )
    .bind(user)
    .bind(caller)
    .bind(app)
    .execute(&server.state.db)
    .await
    .unwrap();
}

/// The calling app as the host API's token check leaves it: here Files'
/// id, which every account may open unless a rule denies it.
fn files_app(server: &TestServer) -> std::sync::Arc<rast::apphost::App> {
    let spec =
        serde_json::from_value(json!({"id": "files", "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap();
    rast::apphost::App::for_tests(
        "files",
        spec,
        server.state.config.data_dir.join("apps/files"),
    )
}

/// Audit: apphost/window-session-unbound-user
/// No consent, no window session; a consent needs the password; consent
/// for (RAST AI, File Station) opens nothing else; the sensitive apps never
/// get a window session, even with a consent row in the database.
#[tokio::test]
async fn window_sessions_open_only_with_consent_for_that_app() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    allow_agent(&server, bob.user_id).await;

    // The window's app must be named (host API 8).
    let (status, body) = open_window(&server, &agent, alice.user_id, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // No consent: no session.
    let (status, body) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "consent_required", "{body}");

    // Without the right password: no consent.
    for password in ["", "Not-Her-Password-1!"] {
        let (status, body) = allow_window(&server, &alice, "agent", "files", password, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{password:?}: {body}");
    }
    let consents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM window_consents")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(consents, 0);
    let (status, body) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The sensitive apps: no consent to give, and refused at creation even
    // with a consent row; RAST AI itself and unknown apps too.
    for app in SENSITIVE
        .iter()
        .copied()
        .chain(["agent", "some-package-app"])
    {
        let (status, body) = allow_window(&server, &alice, "agent", app, USER_PASSWORD, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{app}: {body}");
        force_consent(&server, alice.user_id, "agent", app).await;
        force_consent(&server, admin.user_id, "agent", app).await;
        for user in [alice.user_id, admin.user_id] {
            let (status, body) = open_window(&server, &agent, user, Some(app)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{app} for {user}: {body}");
        }
    }
    assert_eq!(window_session_count(&server).await, 0);

    // Consent for (RAST AI, File Station) ...
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["consents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["caller"] == "agent" && c["app"] == "files"));
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["app"], "files");
    // ... opens no Mail window ...
    let (status, body) = open_window(&server, &agent, alice.user_id, Some("mail")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "consent_required", "{body}");
    // ... and lets no other calling app open File Station.
    let other_caller = files_app(&server);
    let (status, body) = open_window(&server, &other_caller, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "consent_required", "{body}");
    assert_eq!(window_session_count(&server).await, 1);

    // An account that may not open File Station gives no consent for it and
    // gets no window of it, whatever the database says.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", bob.user_id),
            Some(json!({"folderRules": [], "appRules": [
                {"appId": "files", "rule": "none"},
                {"appId": "agent", "rule": "allow"},
            ]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = allow_window(&server, &bob, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    force_consent(&server, bob.user_id, "agent", "files").await;
    let (status, body) = open_window(&server, &agent, bob.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(window_session_count(&server).await, 1);
}

/// Audit: apphost/window-session-unbound-user
/// A File Station window session reaches File Station and the few reads its
/// window frame needs: every account, password, 2FA, session, terminal,
/// update and package route answers 403. `/api/auth/me` gives it a CSRF
/// token, which works on its allowed routes only, and CSRF and Origin still
/// hold there. It signs in from this server only.
#[tokio::test]
async fn a_window_session_reaches_only_its_own_app() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let window = window_session(&server, &made, alice.user_id).await;

    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["window"], true);
    assert_eq!(me["windowApp"], "files");
    assert_eq!(me["permissions"]["apps"]["files"]["allowed"], true);
    assert_eq!(me["permissions"]["apps"]["mail"]["allowed"], false);

    // Its own app, with the CSRF token /api/auth/me gave.
    let (status, _, body) = server
        .request("GET", "/api/files/roots", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/from-the-window"})),
            window.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // CSRF and Origin still hold on its own routes.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/no-token"})),
            window.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let mut cross = window.headers_with_csrf();
    cross.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/cross-site"})),
            cross,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Other apps' routes and everything about the account: 403, with the
    // valid CSRF token.
    for (method, path, body) in [
        ("GET", "/api/mail", None),
        ("GET", "/api/mail/threads", None),
        ("GET", "/api/monitor/snapshot", None),
        ("GET", "/api/logs", None),
        ("GET", "/api/users", None),
        (
            "POST",
            "/api/users",
            Some(json!({"username": "eve", "password": USER_PASSWORD})),
        ),
        ("GET", &format!("/api/users/{}", alice.user_id), None),
        (
            "POST",
            "/api/auth/password",
            Some(json!({"currentPassword": USER_PASSWORD, "newPassword": "Taken-Over-123!"})),
        ),
        ("GET", "/api/auth/2fa", None),
        ("POST", "/api/auth/2fa/setup", None),
        (
            "POST",
            "/api/auth/2fa/confirm",
            Some(json!({"code": "000000"})),
        ),
        (
            "POST",
            "/api/auth/2fa/disable",
            Some(json!({"password": USER_PASSWORD})),
        ),
        (
            "POST",
            "/api/auth/2fa/recovery-codes",
            Some(json!({"password": USER_PASSWORD})),
        ),
        ("GET", "/api/auth/sessions", None),
        ("DELETE", "/api/auth/sessions", None),
        ("DELETE", "/api/auth/sessions/some-id", None),
        ("GET", "/api/auth/window-consents", None),
        (
            "POST",
            "/api/auth/window-consents",
            Some(json!({"caller": "agent", "app": "mail", "password": USER_PASSWORD})),
        ),
        ("POST", "/api/auth/logout", None),
        ("GET", "/api/terminal", None),
        ("POST", "/api/terminal/setup", None),
        ("GET", "/api/terminal/ws", None),
        ("GET", "/api/system/update", None),
        ("POST", "/api/system/update", None),
        ("GET", "/api/packages", None),
        ("POST", "/api/packages/check", None),
        ("GET", "/api/settings", None),
        ("GET", "/api/studio/projects", None),
        ("PUT", "/api/appearance", Some(json!({"theme": "dark"}))),
        ("GET", "/api/ai/chats", None),
    ] {
        let (status, _, answer) = server
            .request(method, path, body, window.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
    }
    // ... and her password is unchanged.
    server.login("alice", USER_PASSWORD).await;

    // From anywhere but this server it signs nothing in.
    let mut outside = window.headers();
    outside.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
    let (status, _, body) = server.request("GET", "/api/auth/me", None, outside).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    // The person's own sessions work from anywhere, as before.
    let mut theirs = alice.headers();
    theirs.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
    let (status, _, body) = server.request("GET", "/api/auth/me", None, theirs).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Audit: apphost/window-session-unbound-user
/// An administrator with 2FA gives a consent with the password and a 2FA
/// code; the window session it opens still reaches no administration.
#[tokio::test]
async fn an_administrators_window_reaches_no_administration() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let agent = agent_app(&server).await;
    let (status, _, setup) = server
        .request(
            "POST",
            "/api/auth/2fa/setup",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{setup}");
    let secret = rast::auth::totp::base32_decode(setup["secret"].as_str().unwrap()).unwrap();
    let code = rast::auth::totp::code_for_step(&secret, (rast::db::now_secs() as u64) / 30);
    let (status, _, confirmed) = server
        .request(
            "POST",
            "/api/auth/2fa/confirm",
            Some(json!({"code": code, "password": ADMIN_PASSWORD})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{confirmed}");
    let recovery: Vec<String> = confirmed["recoveryCodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();

    // Password alone, or with a wrong code: no consent.
    for code in ["", "000000", "not-a-recovery-code"] {
        let (status, body) =
            allow_window(&server, &admin, "agent", "files", ADMIN_PASSWORD, code).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{code:?}: {body}");
    }
    let (status, body) = open_window(&server, &agent, admin.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // Password and a 2FA code: consent.
    let (status, body) = allow_window(
        &server,
        &admin,
        "agent",
        "files",
        ADMIN_PASSWORD,
        &recovery[0],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, made) = open_window(&server, &agent, admin.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let window = window_session(&server, &made, admin.user_id).await;

    let (status, _, body) = server
        .request("GET", "/api/files/roots", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (method, path) in [
        ("GET", "/api/users"),
        ("POST", "/api/users"),
        ("GET", "/api/settings"),
        ("GET", "/api/groups"),
        ("GET", "/api/shares"),
        ("GET", "/api/backups"),
        ("GET", "/api/apps"),
        ("GET", "/api/mail/admin"),
        ("GET", "/api/terminal"),
        ("GET", "/api/packages"),
        ("GET", "/api/system/update"),
        ("GET", "/api/auth/sessions"),
    ] {
        let (status, _, answer) = server
            .request(method, path, Some(json!({})), window.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
    }
    // Nor does any consent row open an administration window for them.
    for app in SENSITIVE {
        force_consent(&server, admin.user_id, "agent", app).await;
        let (status, body) = open_window(&server, &agent, admin.user_id, Some(app)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{app}: {body}");
    }
}

/// Read an SSE body until `want` shows up; `None` when the stream ended.
async fn read_sse_until(
    body: &mut Body,
    want: &str,
    within: std::time::Duration,
) -> Option<String> {
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + within;
    while !text.contains(want) {
        match tokio::time::timeout_at(deadline, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    text.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Ok(Some(Err(_))) | Ok(None) => return None,
            Err(_) => panic!("no {want:?} within {within:?}: {text}"),
        }
    }
    Some(text)
}

/// Audit: apphost/window-session-unbound-user
/// A File Station window's event stream carries File Station's events of
/// its account and nothing else: no other app's, no other account's.
#[tokio::test]
async fn a_window_event_stream_carries_its_own_app_only() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.user_id("bob").await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let window = window_session(&server, &made, alice.user_id).await;

    let mut window_stream = open_sse(&server, &window).await;
    let mut own_stream = open_sse(&server, &alice).await;
    let second = std::time::Duration::from_secs(5);
    read_sse_until(&mut window_stream, "event: hello", second)
        .await
        .expect("hello");
    read_sse_until(&mut own_stream, "event: hello", second)
        .await
        .expect("hello");

    let events = &server.state.events;
    events.publish_user("mail.changed", alice.user_id, json!({"mark": "alice-mail"}));
    events.publish_user(
        "notification",
        alice.user_id,
        json!({"mark": "alice-notice"}),
    );
    events.publish_user(
        "desktop.session",
        alice.user_id,
        json!({"mark": "alice-desktop"}),
    );
    events.publish_user("ai.chat", alice.user_id, json!({"mark": "alice-agent"}));
    events.publish_user("file.changed", bob, json!({"mark": "bob-file"}));
    events.publish("notice", json!({"mark": "everyone-notice"}));
    events.publish_user("file.changed", alice.user_id, json!({"mark": "alice-file"}));

    let window_text = read_sse_until(&mut window_stream, "alice-file", second)
        .await
        .expect("the window's own app event");
    for other in [
        "alice-mail",
        "alice-notice",
        "alice-desktop",
        "alice-agent",
        "bob-file",
        "everyone-notice",
    ] {
        assert!(
            !window_text.contains(other),
            "{other} reached the window: {window_text}"
        );
    }
    // Her own session hears them (the filter is the window's).
    let own_text = read_sse_until(&mut own_stream, "alice-file", second)
        .await
        .expect("own stream");
    assert!(own_text.contains("alice-mail"), "{own_text}");
    assert!(own_text.contains("alice-desktop"), "{own_text}");
}

/// Audit: apphost/window-session-unbound-user
/// Withdrawing the consent, a change of the account's role or its access to
/// the app, or turning the account off ends the window session at once
/// (its event stream too, without waiting for the 20-second check).
#[tokio::test]
async fn window_sessions_end_when_consent_role_access_or_account_change() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let id = alice.user_id;
    let agent = agent_app(&server).await;
    allow_agent(&server, id).await;
    let second = std::time::Duration::from_secs(5);
    let open = || async {
        let (status, made) = open_window(&server, &agent, id, Some("files")).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        window_session(&server, &made, id).await
    };
    let works = |window: &Session| {
        let headers = window.headers();
        let server = &server;
        async move {
            server
                .request("GET", "/api/files/roots", None, headers)
                .await
                .0
        }
    };

    // Withdrawing the consent.
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let window = open().await;
    assert_eq!(works(&window).await, StatusCode::OK);
    let mut stream = open_sse(&server, &window).await;
    read_sse_until(&mut stream, "event: hello", second)
        .await
        .expect("hello");
    let (status, _, body) = server
        .request(
            "DELETE",
            "/api/auth/window-consents/agent/files",
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);
    read_sse_until(&mut stream, "event: session.revoked", second)
        .await
        .expect("the stream hears it at once");
    let (status, body) = open_window(&server, &agent, id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A change of her access to the app.
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let window = open().await;
    let mut stream = open_sse(&server, &window).await;
    read_sse_until(&mut stream, "event: hello", second)
        .await
        .expect("hello");
    let rules = |rule: &str| {
        json!({"folderRules": [], "appRules": [
            {"appId": "files", "rule": rule},
            {"appId": "agent", "rule": "allow"},
        ]})
    };
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{id}/access-rules"),
            Some(rules("none")),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);
    read_sse_until(&mut stream, "event: session.revoked", second)
        .await
        .expect("the stream hears it at once");
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{id}/access-rules"),
            Some(json!({"folderRules": [], "appRules": [{"appId": "agent", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A change of her role.
    let window = open().await;
    assert_eq!(works(&window).await, StatusCode::OK);
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{id}"),
            Some(json!({"role": "admin"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{id}"),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Turning the account off.
    let window = open().await;
    assert_eq!(works(&window).await, StatusCode::OK);
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{id}"),
            Some(json!({"active": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);

    let open_windows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE window_app IS NOT NULL AND revoked_at IS NULL",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    assert_eq!(open_windows, 0);
}

/// Audit: apphost/window-session-ttl-not-capped
/// A window session ends 12 hours after it opened, however it is used.
#[tokio::test]
async fn window_sessions_last_twelve_hours_from_their_start() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = rast::db::now_ms();
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let hour = 3_600_000;
    let expires = made["expiresAt"].as_i64().unwrap();
    assert!(
        expires >= before + 12 * hour && expires <= rast::db::now_ms() + 12 * hour,
        "{} h",
        (expires - before) as f64 / hour as f64
    );
    let window = window_session(&server, &made, alice.user_id).await;
    let session_id = made["sessionId"].as_str().unwrap().to_string();

    // Used again an hour on, eleven hours later: the end stays where it was.
    for hours_ago in [1, 11] {
        sqlx::query(
            "UPDATE sessions SET created_at = ?, last_seen_at = ?, expires_at = ? WHERE id = ?",
        )
        .bind(rast::db::now_ms() - hours_ago * hour)
        .bind(rast::db::now_ms() - hours_ago * hour)
        .bind(rast::db::now_ms() - hours_ago * hour + 12 * hour)
        .bind(&session_id)
        .execute(&server.state.db)
        .await
        .unwrap();
        let stored: i64 = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        let (status, _, me) = server
            .request("GET", "/api/auth/me", None, window.headers())
            .await;
        assert_eq!(status, StatusCode::OK, "{me}");
        assert_eq!(me["sessionExpiresAt"].as_i64(), Some(stored));
        let after: i64 = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        assert_eq!(after, stored, "use moved the end of a window session");
    }

    // Twelve hours after it opened it is over, whatever expires_at says.
    sqlx::query(
        "UPDATE sessions SET created_at = ?, last_seen_at = ?, expires_at = ? WHERE id = ?",
    )
    .bind(rast::db::now_ms() - 12 * hour - 1000)
    .bind(rast::db::now_ms() - 1000)
    .bind(rast::db::now_ms() + 24 * hour)
    .bind(&session_id)
    .execute(&server.state.db)
    .await
    .unwrap();
    let (status, _, body) = server
        .request("GET", "/api/auth/me", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

/// One SMTP client connection, read a reply at a time.
struct SmtpClient {
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>>,
    write: tokio::net::tcp::OwnedWriteHalf,
}

impl SmtpClient {
    async fn open(port: u16) -> (Self, String) {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (read, write) = stream.into_split();
        let mut client = Self {
            lines: BufReader::new(read).lines(),
            write,
        };
        let greeting = client.reply().await;
        (client, greeting)
    }

    async fn reply(&mut self) -> String {
        let mut text = String::new();
        loop {
            let Ok(Some(line)) = self.lines.next_line().await else {
                return text;
            };
            text.push_str(&line);
            text.push('\n');
            if line.as_bytes().get(3) != Some(&b'-') {
                return text;
            }
        }
    }

    async fn send(&mut self, text: &str) {
        use tokio::io::AsyncWriteExt;
        self.write.write_all(text.as_bytes()).await.unwrap();
    }

    async fn say(&mut self, command: &str) -> String {
        self.send(&format!("{command}\r\n")).await;
        self.reply().await
    }

    /// EHLO, MAIL and RCPT to dana@, then DATA: its reply.
    async fn start_data(&mut self) -> String {
        assert!(self.say("EHLO sender.invalid").await.starts_with("250"));
        assert!(self
            .say("MAIL FROM:<sari@sender.invalid>")
            .await
            .starts_with("250"));
        assert!(self
            .say("RCPT TO:<dana@lufria.tech>")
            .await
            .starts_with("250"));
        self.say("DATA").await
    }
}

/// Audit: src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion
/// Anonymous SMTP clients cannot hold 25 MiB message buffers in every one
/// of the listener's sessions: only a few messages arrive at once, the
/// others are asked to try again later (4xx) before they send anything.
#[tokio::test]
async fn smtp_messages_arriving_at_once_are_bounded() {
    // smtpd::MAX_DATA_AT_ONCE
    const AT_ONCE: usize = 4;
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;

    let mut held = Vec::new();
    for n in 0..AT_ONCE {
        let (mut client, _) = SmtpClient::open(port).await;
        let reply = client.start_data().await;
        assert!(reply.starts_with("354"), "{n}: {reply}");
        client.send("Subject: held\r\n").await;
        held.push(client);
    }
    let (mut extra, _) = SmtpClient::open(port).await;
    let reply = extra.start_data().await;
    assert!(reply.starts_with("452"), "{reply}");

    // A finished message makes room again.
    let mut first = held.remove(0);
    first
        .send("Message-ID: <held-0@sender.invalid>\r\n\r\nbody\r\n")
        .await;
    assert!(first.say(".").await.starts_with("250"));
    let reply = extra.say("DATA").await;
    assert!(reply.starts_with("354"), "{reply}");
    extra
        .send("Subject: next\r\nMessage-ID: <next@sender.invalid>\r\n\r\nbody\r\n")
        .await;
    assert!(extra.say(".").await.starts_with("250"));
}

/// Audit: src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion
/// (storage half). Anonymous mail never fills the data directory's disk:
/// short of the reserve, SMTP says "try again later" before DATA and the
/// other ways in store nothing.
#[tokio::test]
async fn mail_is_not_stored_when_the_disk_is_short_of_room() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_messages")
            .fetch_one(&server.state.db)
            .await
            .unwrap()
    };
    let before = stored().await;

    // No file system has this much free.
    server.state.mail.set_storage_reserve(Some(u64::MAX / 4));
    let (mut client, _) = SmtpClient::open(port).await;
    let reply = client.start_data().await;
    assert!(reply.starts_with("452 4.3.1"), "{reply}");
    let raw = b"From: Sari <sari@example.com>\r\nTo: dana@lufria.tech\r\nSubject: Full\r\nMessage-ID: <full-1@example.com>\r\n\r\nhi\r\n";
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dana@lufria.tech",
        raw,
    )
    .await;
    assert!(status.is_server_error(), "{status}: {body}");
    assert_eq!(stored().await, before);

    // With room again, mail comes in.
    server.state.mail.set_storage_reserve(None);
    let reply = client.say("DATA").await;
    assert!(reply.starts_with("354"), "{reply}");
    client
        .send("Subject: room\r\nMessage-ID: <room@sender.invalid>\r\n\r\nbody\r\n")
        .await;
    assert!(client.say(".").await.starts_with("250"));
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dana@lufria.tech",
        raw,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored().await, before + 2);
}

/// Audit: mail.thread.read.single-address-check
/// A conversation shows only the messages of addresses the reader holds:
/// a draft moved to the reader's own address does not keep a shared
/// conversation open after the reader leaves that address.
#[tokio::test]
async fn conversations_show_only_held_addresses() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let dev = mail_with_shared_address(&server, &admin, &[alice.user_id, bob.user_id]).await;
    let bob_own: i64 =
        sqlx::query_scalar("SELECT id FROM mail_addresses WHERE kind = 'personal' AND user_id = ?")
            .bind(bob.user_id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    // Dated ahead, so a draft made now sorts before it.
    let date = (chrono::Utc::now() + chrono::Duration::hours(20)).to_rfc2822();
    let raw = format!(
        "From: Sari <sari@example.com>\r\nTo: dev@lufria.tech\r\nSubject: Salaries 2027\r\n\
         Date: {date}\r\nMessage-ID: <salaries@example.com>\r\n\r\nCONFIDENTIAL-FIGURES\r\n"
    );
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let inbound = body["id"].as_i64().unwrap();

    // bob drafts a reply from dev@, then moves the draft to his own address.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": dev, "to": ["sari@example.com"], "subject": "Re", "text": "x", "html": "", "replyTo": inbound})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"draftId": draft, "from": bob_own, "to": ["sari@example.com"], "subject": "Re", "text": "x", "html": "", "replyTo": inbound})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(inbound)
        .fetch_one(&server.state.db)
        .await
        .unwrap();

    // bob leaves dev@.
    sqlx::query("DELETE FROM group_members WHERE user_id = ?")
        .bind(bob.user_id)
        .execute(&server.state.db)
        .await
        .unwrap();

    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            bob.headers(),
        )
        .await;
    assert!(
        !body.to_string().contains("CONFIDENTIAL-FIGURES")
            && !body.to_string().contains("Salaries 2027"),
        "{status}: {body}"
    );
    let (_, _, body) = server
        .request("GET", "/api/mail/threads?folder=inbox", None, bob.headers())
        .await;
    assert!(!body.to_string().contains("Salaries 2027"), "{body}");
    // ... and leaves it unread for those who hold it.
    let seen: bool = sqlx::query_scalar("SELECT seen FROM mail_messages WHERE id = ?")
        .bind(inbound)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert!(!seen);

    // alice still reads it.
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.to_string().contains("CONFIDENTIAL-FIGURES"), "{body}");
}

/// Audit: src/mail/smtpd.rs:check:dmarc-timeout-fail-open
/// A sender cannot slip past DMARC by making its checks slow: many DKIM
/// signatures are refused before any lookup, and checks that do not
/// finish defer the message (451) instead of taking it unchecked.
#[tokio::test]
async fn smtp_checks_that_cannot_finish_never_let_mail_in_unchecked() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    let stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_messages")
            .fetch_one(&server.state.db)
            .await
            .unwrap()
    };
    let before = stored().await;

    // Twenty signatures, each a lookup in the sender's DNS.
    let (mut client, _) = SmtpClient::open(port).await;
    assert!(client.start_data().await.starts_with("354"));
    let mut message = String::new();
    for n in 0..20 {
        message.push_str(&format!(
            "DKIM-Signature: v=1; a=rsa-sha256; d=sender.invalid; s=s{n}; h=from; bh=AAAA; b=AAAA\r\n"
        ));
    }
    message.push_str("From: <ceo@sender.invalid>\r\nSubject: wire\r\nMessage-ID: <dkim@sender.invalid>\r\n\r\npay\r\n");
    client.send(&message).await;
    let reply = client.say(".").await;
    assert!(reply.starts_with("550 5.7.1"), "{reply}");

    // Checks that run out of time defer the message.
    server
        .state
        .mail
        .set_check_timeout(Some(std::time::Duration::ZERO));
    let (mut client, _) = SmtpClient::open(port).await;
    assert!(client.start_data().await.starts_with("354"));
    client
        .send("From: <ceo@sender.invalid>\r\nSubject: slow\r\nMessage-ID: <slow@sender.invalid>\r\n\r\nhi\r\n")
        .await;
    let reply = client.say(".").await;
    assert!(reply.starts_with("451"), "{reply}");
    assert_eq!(stored().await, before);
}

/// Audit: src/api/auth.rs:change-password:unthrottled-current-password-check
/// A signed-in session cannot guess the account's password without limit
/// through the password change: the guesses count against the account's
/// sign-in attempts.
#[tokio::test]
async fn password_change_guesses_are_limited() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let change =
        |current: &str| json!({"currentPassword": current, "newPassword": "a-new-long-password-1"});
    for n in 0..10 {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/auth/password",
                Some(change(&format!("guess-{n}"))),
                alice.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{n}: {body}");
    }
    // Even the right password waits now.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/password",
            Some(change(USER_PASSWORD)),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

/// Audit: src/api/studio.rs:handle_deployed:owner-deactivation-not-revoked
/// A Studio project runs and is served only while its owner is an active
/// administrator: demoting or deactivating the owner stops and undeploys
/// it, and a project whose owner lost those rights any other way is not
/// served.
#[tokio::test]
async fn studio_apps_end_with_their_owners_rights() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("ops", ADMIN_PASSWORD, Role::Admin).await;
    server.create_user("dev", ADMIN_PASSWORD, Role::Admin).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let deploy = |owner: &'static str| {
        let server = &server;
        async move {
            let session = server.login(owner, ADMIN_PASSWORD).await;
            let site = server.state.storage.homes_root.join(owner).join("site");
            std::fs::create_dir_all(&site).unwrap();
            std::fs::write(site.join("index.html"), format!("<p>{owner} app</p>")).unwrap();
            let (status, _, body) = server
                .request(
                    "POST",
                    "/api/studio/projects",
                    Some(json!({"name": owner, "folder": "/site", "mode": "static"})),
                    session.headers_with_csrf(),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let id = body["project"]["id"].as_str().unwrap().to_string();
            let (status, _, body) = server
                .request(
                    "PATCH",
                    &format!("/api/studio/projects/{id}"),
                    Some(json!({"visibility": "public"})),
                    session.headers_with_csrf(),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let (status, _, body) = server
                .request(
                    "POST",
                    &format!("/api/studio/projects/{id}/deploy"),
                    None,
                    session.headers_with_csrf(),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let slug: String = sqlx::query_scalar("SELECT slug FROM sandbox_projects WHERE id = ?")
                .bind(&id)
                .fetch_one(&server.state.db)
                .await
                .unwrap();
            let (status, _, body) = server
                .request("GET", &format!("/app/{slug}/"), None, HeaderMap::new())
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (id, slug)
        }
    };
    let (ops_project, ops_slug) = deploy("ops").await;
    let (_, dev_slug) = deploy("dev").await;

    // Demoted in Control Panel: stopped and undeployed.
    let ops = server.user_id("ops").await;
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{ops}"),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, _) = server
        .request("GET", &format!("/app/{ops_slug}/"), None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let deployed: bool = sqlx::query_scalar("SELECT deployed FROM sandbox_projects WHERE id = ?")
        .bind(&ops_project)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert!(!deployed);

    // Rights lost another way (an older RAST, the CLI): not served either.
    sqlx::query("UPDATE users SET active = 0 WHERE username = 'dev'")
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, _, _) = server
        .request("GET", &format!("/app/{dev_slug}/"), None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Audit: src/apphost/host_api.rs:files-bytes-resolved-path-reopen
/// An account that swaps a file of its own for a link while an app reads
/// it through the host never gets the link's target: the host reads the
/// file it checked, through one descriptor that follows no link.
#[tokio::test]
async fn host_api_bytes_never_follow_a_swapped_link() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let home = server.state.storage.homes_root.join("alice");
    std::fs::create_dir_all(home.join("docs")).unwrap();
    let secret = server
        .state
        .storage
        .homes_root
        .parent()
        .unwrap()
        .join("not-alices.txt");
    std::fs::write(&secret, b"SECRET OUTSIDE ALICE'S FILES").unwrap();
    let target = home.join("docs/swap.txt");
    std::fs::write(&target, b"alice's own text").unwrap();

    // Alice (say, in a sandbox shell) flips the name between her file and
    // a link to the secret, as fast as she can.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flipper = {
        let stop = stop.clone();
        let (target, secret) = (target.clone(), secret.clone());
        let docs = home.join("docs");
        std::thread::spawn(move || {
            let (file, link) = (docs.join(".file"), docs.join(".link"));
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = std::fs::write(&file, b"alice's own text");
                let _ = std::fs::rename(&file, &target);
                let _ = std::os::unix::fs::symlink(&secret, &link);
                let _ = std::fs::rename(&link, &target);
            }
            let _ = std::fs::remove_file(&link);
        })
    };
    let read = |host: axum::Router| async move {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/files/bytes")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"userId": id, "path": "/docs/swap.txt"}).to_string(),
            ))
            .unwrap();
        let response = host.oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, body.to_vec())
    };
    let mut leaked = 0;
    for _ in 0..3000 {
        let (_, body) = read(host.clone()).await;
        if body.windows(6).any(|w| w == b"SECRET") {
            leaked += 1;
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    flipper.join().unwrap();
    assert_eq!(leaked, 0, "the link's target came back {leaked} times");
    // Once the name holds her file again, it reads as before.
    std::fs::remove_file(&target).unwrap();
    std::fs::write(&target, b"alice's own text").unwrap();
    let (status, body) = read(host.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"alice's own text");
}

/// Audit: storage/shares/create-reuses-live-container
/// A new shared folder never takes the folder of a live one: renaming
/// "Team" to "Old Team" and creating a new "Team" gives the new share its
/// own, empty folder, so the new members never see the old share's files.
#[tokio::test]
async fn a_new_share_never_takes_a_live_shares_folder() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let team = create_share(&server, &admin, "Team").await;
    let team_id = team["id"].as_str().unwrap().to_string();
    let container = |id: String| {
        let server = &server;
        async move {
            let path: String = sqlx::query_scalar("SELECT container_path FROM shares WHERE id = ?")
                .bind(id)
                .fetch_one(&server.state.db)
                .await
                .unwrap();
            server.state.storage.shared_container_dir(&path)
        }
    };
    let old_dir = container(team_id.clone()).await;
    std::fs::write(old_dir.join("salaries.txt"), b"private").unwrap();
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/shares/{team_id}"),
            Some(json!({"name": "Old Team"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let new_team = create_share(&server, &admin, "Team").await;
    let new_dir = container(new_team["id"].as_str().unwrap().to_string()).await;
    assert_ne!(new_dir, old_dir);
    assert!(!new_dir.join("salaries.txt").exists());
    assert!(old_dir.join("salaries.txt").exists());
    assert_eq!(new_team["name"], "Team");
}

/// Audit: src/api/events.rs:session-revoked-stream-not-closed
/// Once the event stream tells a browser its session ended, the stream
/// ends too: nothing published for the account afterwards reaches it.
#[tokio::test]
async fn the_event_stream_ends_with_its_session() {
    use http_body_util::BodyExt;
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            alice.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    // Read until `want` shows up; `None` when the stream ended first.
    async fn read_until(
        body: &mut Body,
        want: &str,
        within: std::time::Duration,
    ) -> Option<String> {
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + within;
        while !text.contains(want) {
            match tokio::time::timeout_at(deadline, body.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        text.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                Ok(Some(Err(_))) | Ok(None) => return None,
                Err(_) => panic!("no {want:?} within {within:?}: {text}"),
            }
        }
        Some(text)
    }
    read_until(&mut body, "event: hello", std::time::Duration::from_secs(5))
        .await
        .expect("hello");

    let (status, _, _) = server
        .request("POST", "/api/auth/logout", None, alice.headers_with_csrf())
        .await;
    assert!(status.is_success());
    // The stream looks at its session every 20 s.
    read_until(
        &mut body,
        "event: session.revoked",
        std::time::Duration::from_secs(30),
    )
    .await
    .expect("session.revoked");

    server.state.events.publish_user(
        "user.changed",
        alice.user_id,
        json!({"userId": alice.user_id, "event": "after-revocation"}),
    );
    let mut rest = String::new();
    let ended = loop {
        match tokio::time::timeout(std::time::Duration::from_secs(3), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    rest.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break true,
            Err(_) => break false,
        }
    };
    assert!(!rest.contains("after-revocation"), "{rest}");
    assert!(ended, "the stream stayed open: {rest}");
}

/// Audit: src/api/auth.rs:login:success-resets-ip-limiter
/// Audit: src/security/autoblock.rs:signed_in-address-failure-budget-reset
/// Someone with an account of their own cannot wipe their address's failed
/// sign-ins by signing in between guesses: neither the per-address limit
/// nor Auto Block forgets the failures.
#[tokio::test]
async fn signing_in_never_forgives_an_addresss_failures() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("mallory", USER_PASSWORD, Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let sign_in = |from: &'static str, username: String, password: &'static str| {
        let server = &server;
        async move {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", from.parse().unwrap());
            let (status, _, _) = server
                .request(
                    "POST",
                    "/api/auth/login",
                    Some(json!({"username": username, "password": password})),
                    headers,
                )
                .await;
            status
        }
    };

    // The per-address limit (10 tries in 5 minutes).
    let a = "198.51.100.20";
    for n in 0..9 {
        let status = sign_in(a, format!("ghost{n}"), "guess").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{n}");
    }
    assert_eq!(
        sign_in(a, "mallory".into(), USER_PASSWORD).await,
        StatusCode::OK
    );
    assert_eq!(
        sign_in(a, "ghost9".into(), "guess").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        sign_in(a, "ghost10".into(), "guess").await,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Auto Block after 3 failures.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/security/policy",
            Some(json!({"autoBlock": true, "blockAttempts": 3})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let b = "198.51.100.21";
    for n in 0..2 {
        assert_eq!(
            sign_in(b, format!("ghost{n}"), "guess").await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        sign_in(b, "mallory".into(), USER_PASSWORD).await,
        StatusCode::OK
    );
    sign_in(b, "ghost2".into(), "guess").await;
    // (The block itself is answered by a layer that reads the connection's
    // address, which these in-process requests do not carry.)
    let blocked = rast::security::autoblock::is_blocked(b.parse().unwrap());
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/security/policy",
            Some(json!({"autoBlock": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(blocked, "three failures from {b} must block it");
}

/// Audit: src/api/mail.rs:thread:state-changing-get-bypasses-csrf
/// Another site that sends the reader to a conversation (a link, a new
/// window) does not mark it read; RAST's own page and API clients do.
#[tokio::test]
async fn only_rast_itself_marks_a_conversation_read() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    mail_with_shared_address(&server, &admin, &[alice.user_id]).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let raw = "From: Sari <sari@example.com>\r\nTo: dev@lufria.tech\r\nSubject: Hello\r\n\
               Message-ID: <hello@example.com>\r\n\r\nhi\r\n";
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let message = body["id"].as_i64().unwrap();
    let (thread, seen): (i64, bool) =
        sqlx::query_as("SELECT thread_id, seen FROM mail_messages WHERE id = ?")
            .bind(message)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
    assert!(!seen);
    let open = |site: Option<&'static str>| {
        let server = &server;
        let mut headers = alice.headers();
        if let Some(site) = site {
            headers.insert("sec-fetch-site", site.parse().unwrap());
        }
        async move {
            let (status, _, body) = server
                .request(
                    "GET",
                    &format!("/api/mail/threads/{thread}?folder=inbox"),
                    None,
                    headers,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            sqlx::query_scalar::<_, bool>("SELECT seen FROM mail_messages WHERE id = ?")
                .bind(message)
                .fetch_one(&server.state.db)
                .await
                .unwrap()
        }
    };
    assert!(
        !open(Some("cross-site")).await,
        "a cross-site visit marked it read"
    );
    assert!(
        !open(Some("same-site")).await,
        "a sibling site marked it read"
    );
    assert!(
        open(Some("same-origin")).await,
        "RAST's own page marks it read"
    );
    sqlx::query("UPDATE mail_messages SET seen = 0 WHERE id = ?")
        .bind(message)
        .execute(&server.state.db)
        .await
        .unwrap();
    assert!(open(None).await, "an API client marks it read");
}

/// Audit: src/api/auth.rs:login:account-wide-lockout (#13, owner decision B3)
/// Wrong passwords lock a name from the address they came from, not
/// everywhere: five failures from someone else's address never lock the
/// owner out. Only failures count; guessing from many addresses still meets
/// the per-account limit; and every answer is the same whether or not the
/// name has an account (or the account is disabled).
#[tokio::test]
async fn failed_sign_ins_lock_only_their_own_address() {
    let server = TestServer::start().await;
    server.create_user("sari", USER_PASSWORD, Role::User).await;
    server.create_user("budi", USER_PASSWORD, Role::User).await;
    sqlx::query("UPDATE users SET active = 0 WHERE username = 'budi'")
        .execute(&server.state.db)
        .await
        .unwrap();
    let sign_in = |from: String, username: &'static str, password: &'static str| {
        let server = &server;
        async move {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", from.parse().unwrap());
            let (status, _, body) = server
                .request(
                    "POST",
                    "/api/auth/login",
                    Some(json!({"username": username, "password": password})),
                    headers,
                )
                .await;
            (status, body["error"]["message"].clone())
        }
    };
    let answers = |from: &'static str, username: &'static str, password: &'static str| {
        let sign_in = &sign_in;
        async move {
            let mut out = Vec::new();
            for _ in 0..6 {
                out.push(sign_in(from.into(), username, password).await);
            }
            out
        }
    };

    // Five wrong passwords from the attacker's address lock "sari" there:
    // the fifth answers 429, and so does the next try, even a right one.
    let attacker = answers("198.51.100.40", "sari", "guess").await;
    let statuses: Vec<StatusCode> = attacker.iter().map(|(s, _)| *s).collect();
    assert_eq!(
        statuses,
        [
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS,
        ],
        "{attacker:?}"
    );
    assert_eq!(
        sign_in("198.51.100.40".into(), "sari", USER_PASSWORD)
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // The owner, from her own address, signs in with her password.
    let (status, message) = sign_in("198.51.100.41".into(), "sari", USER_PASSWORD).await;
    assert_eq!(status, StatusCode::OK, "{message}");

    // A name without an account, and a disabled account, answer exactly
    // the same way to the same wrong passwords.
    assert_eq!(answers("198.51.100.42", "nobody", "guess").await, attacker);
    assert_eq!(answers("198.51.100.43", "budi", "guess").await, attacker);
    // (Only the right password learns that an account is disabled.)
    let (status, message) = sign_in("198.51.100.44".into(), "budi", USER_PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(message, "account is disabled");

    // Guessing from many addresses: one try each never locks an address,
    // but the per-account limit (10 tries in 15 minutes) answers 429 from
    // the eleventh, for a real account and an unknown name alike.
    for username in ["sari", "nobody-else"] {
        for n in 0..10 {
            let (status, _) = sign_in(format!("203.0.113.{n}"), username, "guess").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{username} {n}");
        }
        let (status, message) = sign_in("203.0.113.99".into(), username, USER_PASSWORD).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{username}");
        assert_eq!(
            message, "too many login attempts for this account, try again later",
            "{username}"
        );
    }
}

/// Audit: studio/serve.rs:public_dir_symlink_escape (#38)
/// A project's public folder is served only when it resolves inside the
/// project: a `publicDir` that is a link to somewhere else publishes nothing
/// from there on the anonymous /app route.
#[tokio::test]
async fn a_studio_public_folder_stays_inside_its_project() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let home = server.state.storage.homes_root.join("admin");
    let site = home.join("site");
    let private = home.join("private");
    std::fs::create_dir_all(site.join("www")).unwrap();
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(site.join("www/index.html"), "<p>public</p>").unwrap();
    std::fs::write(private.join("index.html"), "<p>private page</p>").unwrap();
    std::fs::write(private.join("secret.txt"), "private bytes").unwrap();
    std::os::unix::fs::symlink(&private, site.join("dist")).unwrap();

    let publish = |name: &'static str, public_dir: &'static str| {
        let (server, session) = (&server, &session);
        async move {
            let (status, _, body) = server
                .request(
                    "POST",
                    "/api/studio/projects",
                    Some(json!({
                        "name": name,
                        "folder": "/site",
                        "mode": "static",
                        "publicDir": public_dir,
                        "visibility": "public",
                    })),
                    session.headers_with_csrf(),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let id = body["project"]["id"].as_str().unwrap().to_string();
            let (status, _, body) = server
                .request(
                    "POST",
                    &format!("/api/studio/projects/{id}/deploy"),
                    None,
                    session.headers_with_csrf(),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let slug: String = sqlx::query_scalar("SELECT slug FROM sandbox_projects WHERE id = ?")
                .bind(&id)
                .fetch_one(&server.state.db)
                .await
                .unwrap();
            slug
        }
    };

    // A real folder inside the project: served.
    let www = publish("www", "www").await;
    let (status, _, body) = server
        .request("GET", &format!("/app/{www}/"), None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A link out of the project: nothing from its target.
    let dist = publish("dist", "dist").await;
    for path in ["", "index.html", "secret.txt"] {
        let (status, _, body) = server
            .request(
                "GET",
                &format!("/app/{dist}/{path}"),
                None,
                HeaderMap::new(),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(!body.to_string().contains("private"), "{path}: {body}");
    }

    // Inside the project, an index.html that links out: neither the page
    // nor the fallback for app routes serves its target.
    std::fs::create_dir_all(site.join("spa")).unwrap();
    std::os::unix::fs::symlink(private.join("secret.txt"), site.join("spa/index.html")).unwrap();
    let spa = publish("spa", "spa").await;
    for path in ["", "index.html", "some/app/route"] {
        let (status, _, body) = server
            .request("GET", &format!("/app/{spa}/{path}"), None, HeaderMap::new())
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(!body.to_string().contains("private"), "{path}: {body}");
    }
}
