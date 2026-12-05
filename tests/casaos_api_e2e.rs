//! End-to-end HTTP tests for the CasaOS App Store (separate from Package Center),
//! safe Samba (SMB) share management, and CasaOS migration guardrails.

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
                docker_enabled: Some(false),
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

    async fn request(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        extra_headers: HeaderMap,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-forwarded-for", "127.0.0.1");
        for (k, v) in &extra_headers {
            builder = builder.header(k, v);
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

    async fn login(&self, username: &str, password: &str) -> HeaderMap {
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
        let mut out = HeaderMap::new();
        out.insert(header::COOKIE, cookie.parse().unwrap());
        out.insert("x-csrf-token", csrf.parse().unwrap());
        out
    }
}

/// Shortcuts must work with Docker disabled, nonexistent container references,
/// and no source Compose files. This must never become a second adoption flow.
#[tokio::test]
async fn webui_shortcuts_are_independent_bookmarks_with_audit_and_no_lifecycle() {
    let srv = TestServer::start().await;
    srv.create_user("admin", "AdminPass!1234", Role::Admin)
        .await;
    srv.create_user("alice", "AlicePass!1234", Role::User).await;
    let admin = srv.login("admin", "AdminPass!1234").await;
    let user = srv.login("alice", "AlicePass!1234").await;
    let endpoint = "/api/admin/app-shortcuts";
    let payload = json!({
        "name": "Alist", "iconUrl": "https://example.com/alist.png",
        "url": "http://192.0.2.1:5244/ui", "containerRef": "nonexistent-alist"
    });
    let before = std::fs::read_dir(srv.state.config.data_dir.join("apps"))
        .ok()
        .map(|entries| entries.count());
    for (method, path, body) in [
        ("GET", endpoint, None),
        ("POST", endpoint, Some(payload.clone())),
        ("DELETE", "/api/admin/app-shortcuts/missing", None),
    ] {
        assert_eq!(
            srv.request(method, path, body.clone(), HeaderMap::new())
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            srv.request(method, path, body, user.clone()).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let mut no_csrf = admin.clone();
    no_csrf.remove("x-csrf-token");
    assert_eq!(
        srv.request("POST", endpoint, Some(payload.clone()), no_csrf)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, _, created) = srv
        .request("POST", endpoint, Some(payload.clone()), admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    assert_eq!(
        srv.request("POST", endpoint, Some(payload), admin.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    // Docker/socket/worker and even a container reference are optional.
    let (status, _, second) = srv
        .request(
            "POST",
            endpoint,
            Some(json!({"name":"Dockhand", "url":"https://192.0.2.1:8443/"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let (status, _, listing) = srv.request("GET", endpoint, None, admin.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let items = listing["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let alist = items.iter().find(|x| x["id"] == id).unwrap();
    assert_eq!(alist["url"], "http://192.0.2.1:5244/ui");
    assert_eq!(alist["containerRef"], "nonexistent-alist");
    assert_eq!(alist["iconUrl"], "https://example.com/alist.png");
    assert!(alist.get("projectName").is_none());
    assert!(alist.get("volumes").is_none());
    for bad in [
        json!({"name":"bad", "url":"javascript:alert(1)"}),
        json!({"name":"bad", "url":"http://user:pass@host/"}),
        json!({"name":"bad", "url":"http://host/", "iconUrl":"file:///etc/passwd"}),
        json!({"name":"bad", "url":"http://host/", "composeYaml":"services: {}"}),
        json!({"name":"bad", "url":"http://host/", "volumes":["/:/host"]}),
        json!({"name":"bad", "url":"http://host/", "containerRef":"../socket"}),
    ] {
        assert!(srv
            .request("POST", endpoint, Some(bad), admin.clone())
            .await
            .0
            .is_client_error());
    }
    // No alternate lifecycle endpoints are introduced for bookmarks.
    for suffix in ["start", "stop", "restart", "logs", "adopt", "deploy"] {
        assert_eq!(
            srv.request(
                "POST",
                &format!("{endpoint}/{id}/{suffix}"),
                Some(json!({"confirm":true})),
                admin.clone()
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    for item in items {
        let path = format!("{endpoint}/{}", item["id"].as_str().unwrap());
        assert_eq!(
            srv.request("DELETE", &path, None, user.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            srv.request("DELETE", &path, None, admin.clone()).await.0,
            StatusCode::OK
        );
        assert_eq!(
            srv.request("DELETE", &path, None, admin.clone()).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let counts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT 'app_shortcuts', COUNT(*) FROM app_shortcuts
         UNION ALL SELECT 'apps', COUNT(*) FROM apps
         UNION ALL SELECT 'casa_app_instances', COUNT(*) FROM casa_app_instances
         UNION ALL SELECT 'casaos_app_imports', COUNT(*) FROM casaos_app_imports
         UNION ALL SELECT 'managed_mounts', COUNT(*) FROM managed_mounts
         UNION ALL SELECT 'storage_operations', COUNT(*) FROM storage_operations
         UNION ALL SELECT 'app_deployments', COUNT(*) FROM app_deployments
         UNION ALL SELECT 'jobs', COUNT(*) FROM jobs",
    )
    .fetch_all(&srv.state.db)
    .await
    .unwrap();
    for (table, count) in counts {
        assert_eq!(count, 0, "unexpected side effect in {table}");
    }
    assert_eq!(
        before,
        std::fs::read_dir(srv.state.config.data_dir.join("apps"))
            .ok()
            .map(|entries| entries.count())
    );
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_logs WHERE object_type = 'app_shortcut' ORDER BY rowid",
    )
    .fetch_all(&srv.state.db)
    .await
    .unwrap();
    assert_eq!(
        actions,
        [
            "app_shortcut.register",
            "app_shortcut.register",
            "app_shortcut.remove",
            "app_shortcut.remove"
        ]
    );
    let leaked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE object_type = 'app_shortcut' AND (detail LIKE '%http%' OR object_path LIKE '%http%')")
        .fetch_one(&srv.state.db).await.unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn casa_store_endpoints_enforce_admin_policy_and_stay_separate_from_packages() {
    let srv = TestServer::start().await;
    srv.create_user("admin", "AdminPass!1234", Role::Admin)
        .await;
    srv.create_user("alice", "AlicePass!1234", Role::User).await;
    let admin = srv.login("admin", "AdminPass!1234").await;
    let user = srv.login("alice", "AlicePass!1234").await;

    // Adoption authorization/confirmation checks run before any host reads.
    for (method, path, body) in [
        ("GET", "/api/admin/casa-store/adopt/demo/plan", None),
        (
            "POST",
            "/api/admin/casa-store/adopt/demo",
            Some(json!({"confirm": true})),
        ),
        (
            "POST",
            "/api/admin/casa-store/instances/demo/detach",
            Some(json!({"confirm": true})),
        ),
    ] {
        let (status, _, _) = srv.request(method, path, body, user.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _, _) = srv
        .request(
            "POST",
            "/api/admin/casa-store/adopt/demo",
            Some(json!({"confirm": false})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = srv
        .request(
            "GET",
            "/api/admin/casa-store/adopt/.hidden/plan",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = srv
        .request(
            "POST",
            "/api/admin/casa-store/instances/demo/detach",
            Some(json!({"confirm": false})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Non-admin user is denied access to CasaOS Store and SMB admin APIs.
    let (status, _, _) = srv
        .request("GET", "/api/admin/casa-store/sources", None, user.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = srv
        .request("GET", "/api/admin/smb/shares", None, user)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Pre-seeded CasaOS store sources exist by default.
    let (status, _, sources) = srv
        .request("GET", "/api/admin/casa-store/sources", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{sources}");
    let items = sources.as_array().unwrap();
    assert!(items.iter().any(|s| s["id"] == "official"));
    assert!(items.iter().any(|s| s["id"] == "bigbear"));
    assert!(items.iter().any(|s| s["id"] == "linuxserver"));

    // Custom source URL validation blocks loopback/private/file URLs (SSRF).
    let (status, _, _) = srv
        .request(
            "POST",
            "/api/admin/casa-store/sources",
            Some(json!({"name": "Local", "url": "http://127.0.0.1:8080/store.zip"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Seed a synthetic store app into `casa_store_apps` and verify catalog + schema
    // remain completely separate from Package Center (`/api/packages`).
    let bind_port = srv.state.config.bind.port();
    let compose_yaml = format!(
        r#"
name: demo-vault
services:
  app:
    image: vaultwarden/server:latest
    ports:
      - "{bind_port}:80/tcp"
    volumes:
      - /DATA/AppData/$AppID/data:/data
    environment:
      - ADMIN_TOKEN=initial-secret
"#
    );
    sqlx::query(
        "INSERT INTO casa_store_apps
         (id, source_id, app_id, title, tagline, description, category, developer, author,
          icon_url, thumbnail_url, screenshots_json, architectures_json, main_service,
          port_map, scheme, index_path, tips_json, compose_yaml, raw_metadata_json, featured, updated_at)
         VALUES ('official:demo-vault', 'official', 'demo-vault', 'Demo Vault', 'Password vault',
                 'Test entry', 'Tools', 'Vaultwarden', 'Vaultwarden', '', '', '[]', '[\"amd64\"]',
                 'app', ?, 'http', '/', '{}', ?, '{}', 1, 1)",
    )
    .bind(bind_port.to_string())
    .bind(compose_yaml)
    .execute(&srv.state.db)
    .await
    .unwrap();

    let (status, _, apps_list) = srv
        .request(
            "GET",
            "/api/admin/casa-store/apps?q=vault",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(apps_list["total"], 1);
    assert_eq!(apps_list["items"][0]["id"], "official:demo-vault");

    let (status, _, packages_list) = srv
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !packages_list.to_string().contains("demo-vault"),
        "CasaOS store apps must stay isolated from Package Center: {packages_list}"
    );

    // Schema extraction resolves $AppID, marks ADMIN_TOKEN secret, and flags RAST's bind port conflict.
    let (status, _, schema_res) = srv
        .request(
            "GET",
            "/api/admin/casa-store/apps/official:demo-vault/schema",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{schema_res}");
    assert_eq!(
        schema_res["schema"]["defaultAppdataDir"],
        "/DATA/AppData/demo-vault"
    );
    assert_eq!(schema_res["schema"]["compatibility"]["status"], "supported");
    assert!(schema_res["portConflicts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["port"] == bind_port));

    // Preview + custom-install refuse unsupported templates (`privileged: true`, `docker.sock`).
    let (status, _, preview_bad) = srv
        .request(
            "POST",
            "/api/admin/casa-store/preview-compose",
            Some(json!({
                "appId": "bad-priv",
                "compose": "services:\n  web:\n    image: nginx:alpine\n    privileged: true\n"
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        preview_bad["schema"]["compatibility"]["status"],
        "unsupported"
    );

    // Custom-install returns 400 for unsupported templates and missing override approval even before Docker worker check.
    let (status, _, err_priv) = srv
        .request(
            "POST",
            "/api/admin/casa-store/custom-install",
            Some(json!({
                "title": "Bad Priv",
                "compose": "services:\n  web:\n    image: nginx:alpine\n    privileged: true\n"
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err_priv}");

    let (status, _, err_hostnet) = srv
        .request(
            "POST",
            "/api/admin/casa-store/custom-install",
            Some(json!({
                "title": "Host Net",
                "compose": "services:\n  web:\n    image: nginx:alpine\n    network_mode: host\n"
            })),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err_hostnet}");
}

#[tokio::test]
async fn adopted_app_is_registration_only_and_detach_preserves_source_and_data() {
    let srv = TestServer::start().await;
    srv.create_user("admin", "AdminPass!1234", Role::Admin)
        .await;
    let admin = srv.login("admin", "AdminPass!1234").await;
    let original = srv._dir.path().join("AppData/demo");
    let staged = srv.state.config.apps_dir().join("adopted-demo");
    std::fs::create_dir_all(&original).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(original.join("compose.yaml"), "original compose").unwrap();
    std::fs::write(original.join(".env"), "SOURCE=untouched").unwrap();
    std::fs::write(staged.join("compose.yaml"), "staged compose").unwrap();
    std::fs::write(staged.join(".env"), "STAGING=secret").unwrap();
    std::fs::write(staged.join("keep.txt"), "user data").unwrap();
    sqlx::query(
        "INSERT INTO apps (id, name, slug, compose, status, created_at, updated_at)
                 VALUES ('managed-demo', 'Demo', 'adopted-demo', '', 'stopped', 1, 1),
                        ('managed-normal', 'Normal', 'normal', '', 'stopped', 1, 1)",
    )
    .execute(&srv.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO casa_app_instances
                 (id, managed_app_id, app_id, title, project_name, appdata_dir, adopted_from_casaos, created_at, updated_at)
                 VALUES ('demo', 'managed-demo', 'demo', 'Demo', 'original_demo', ?, 1, 1, 1),
                        ('normal', 'managed-normal', 'normal', 'Normal', 'normal', '', 0, 1, 1)")
        .bind(original.to_str().unwrap()).execute(&srv.state.db).await.unwrap();

    for prefix in [
        "/api/apps/managed-demo",
        "/api/admin/casa-store/instances/demo",
    ] {
        for action in ["start", "stop", "restart"] {
            let (status, _, body) = srv
                .request("POST", &format!("{prefix}/{action}"), None, admin.clone())
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{prefix}/{action}: {body}");
        }
        let (status, _, body) = srv
            .request(
                "DELETE",
                &format!("{prefix}?removeVolumes=true&removeAppData=true"),
                None,
                admin.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{prefix}: {body}");
    }
    let (status, _, body) = srv
        .request(
            "POST",
            "/api/apps/managed-demo/redeploy",
            Some(json!({})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_deployments")
        .fetch_one(&srv.state.db)
        .await
        .unwrap();
    assert_eq!(count, 0);

    for (id, want) in [
        ("normal", StatusCode::NOT_FOUND),
        ("demo", StatusCode::OK),
        ("demo", StatusCode::NOT_FOUND),
    ] {
        let (status, _, body) = srv
            .request(
                "POST",
                &format!("/api/admin/casa-store/instances/{id}/detach"),
                Some(json!({"confirm": true})),
                admin.clone(),
            )
            .await;
        assert_eq!(status, want, "{id}: {body}");
        if status == StatusCode::OK {
            assert_eq!(body["warnings"], json!([]));
        }
    }
    let app_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM apps")
        .fetch_all(&srv.state.db)
        .await
        .unwrap();
    let instance_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM casa_app_instances")
        .fetch_all(&srv.state.db)
        .await
        .unwrap();
    assert_eq!(app_ids, ["managed-normal"]);
    assert_eq!(instance_ids, ["normal"]);
    assert!(!staged.join("compose.yaml").exists());
    assert!(!staged.join(".env").exists());
    assert_eq!(
        std::fs::read_to_string(staged.join("keep.txt")).unwrap(),
        "user data"
    );
    assert_eq!(
        std::fs::read_to_string(original.join("compose.yaml")).unwrap(),
        "original compose"
    );
    assert_eq!(
        std::fs::read_to_string(original.join(".env")).unwrap(),
        "SOURCE=untouched"
    );
}

/// Synthetic DB records only: this test never mounts or writes to host /DATA.
async fn seed_adopted_mount(server: &TestServer, point: &str) {
    let actor: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'mountadmin'")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO managed_mounts (id, filesystem_uuid, last_device_path, mount_point, \
         filesystem_type, mount_options, desired_state, created_by, created_at, updated_at) \
         VALUES (?, 'phase5-test-missing-uuid', '/dev/not-a-real-device', ?, 'ext4', \
         '{\"readOnly\":true,\"options\":[\"nosuid\",\"nodev\",\"noexec\"]}', 'mounted', ?, 1, 1)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(point)
    .bind(actor)
    .execute(&server.state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn adopted_mount_survives_reopen_and_reconciliation_without_rebinding_missing_device() {
    use rast::host_storage::{casaos, jobs};
    let server = TestServer::start().await;
    server
        .create_user("mountadmin", "MountAdmin!234", Role::Admin)
        .await;
    let point = "/DATA/phase5-regression";
    seed_adopted_mount(&server, point).await;
    let config = server.state.config.as_ref().clone();
    drop(server.app);
    server.state.db.close().await;
    drop(server.state);
    let restarted = AppState::new(config).await.unwrap();
    jobs::reconcile_on_startup(restarted.clone()).await;
    let row: (String, String, String, String, String) = sqlx::query_as(
        "SELECT mount_point, filesystem_uuid, desired_state, mount_options, last_error FROM managed_mounts",
    ).fetch_one(&restarted.db).await.unwrap();
    assert_eq!(row.0, point);
    assert_eq!(row.1, "phase5-test-missing-uuid");
    assert_eq!(row.2, "mounted");
    assert_eq!(
        serde_json::from_str::<Value>(&row.3).unwrap()["readOnly"],
        true
    );
    assert_eq!(row.4, "device unavailable");
    assert_eq!(
        casaos::mount_owner(
            point,
            &restarted.config.data_dir,
            &restarted.config.storage_dir,
            std::slice::from_ref(&row.0)
        ),
        "rast"
    );
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM storage_operations")
        .fetch_one(&restarted.db)
        .await
        .unwrap();
    assert_eq!(
        operations, 0,
        "a missing device must not trigger a guessed remount"
    );
}

#[tokio::test]
async fn mount_detach_requires_admin_confirmation_and_only_forgets_casaos_metadata() {
    use rast::host_storage::{casaos, jobs};
    let server = TestServer::start().await;
    server
        .create_user("mountadmin", "MountAdmin!234", Role::Admin)
        .await;
    server
        .create_user("mountuser", "MountUser!234", Role::User)
        .await;
    let admin = server.login("mountadmin", "MountAdmin!234").await;
    let user = server.login("mountuser", "MountUser!234").await;
    let point = "/DATA/phase5-regression";
    seed_adopted_mount(&server, point).await;
    seed_adopted_mount(&server, "/mnt/phase5-unrelated").await;
    // A data sentinel lives only in the temporary test directory, not /DATA.
    let sentinel = server._dir.path().join("sentinel");
    std::fs::write(&sentinel, b"must remain intact").unwrap();
    let endpoint = "/api/admin/storage/casaos/mounts/detach";
    for (headers, body, expected) in [
        (
            HeaderMap::new(),
            json!({"mountPoint":point,"confirm":true}),
            StatusCode::UNAUTHORIZED,
        ),
        (
            user,
            json!({"mountPoint":point,"confirm":true}),
            StatusCode::FORBIDDEN,
        ),
        (
            admin.clone(),
            json!({"mountPoint":point}),
            StatusCode::BAD_REQUEST,
        ),
        (
            admin.clone(),
            json!({"mountPoint":"/DATA","confirm":true}),
            StatusCode::BAD_REQUEST,
        ),
        (
            admin.clone(),
            json!({"mountPoint":"/mnt/phase5-unrelated","confirm":true}),
            StatusCode::BAD_REQUEST,
        ),
        (
            admin.clone(),
            json!({"mountPoint":"/DATA/../etc","confirm":true}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, _, body) = server.request("POST", endpoint, Some(body), headers).await;
        assert_eq!(status, expected, "{body}");
    }
    let actor: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'mountadmin'")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let (operation, _) = jobs::create_operation(
        &server.state.db,
        actor,
        "unmount",
        point,
        &json!({"mountPoint":point}),
    )
    .await
    .unwrap();
    let (status, _, _) = server
        .request(
            "POST",
            endpoint,
            Some(json!({"mountPoint":point,"confirm":true})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    sqlx::query("UPDATE storage_operations SET state = 'cancelled' WHERE id = ?")
        .bind(operation.id)
        .execute(&server.state.db)
        .await
        .unwrap();
    for expected_detached in [true, false] {
        let (status, _, body) = server
            .request(
                "POST",
                endpoint,
                Some(json!({"mountPoint":point,"confirm":true})),
                admin.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["mountPoint"], point);
        assert_eq!(body["detached"], expected_detached);
    }
    jobs::reconcile_on_startup(server.state.clone()).await;
    let points: Vec<String> = sqlx::query_scalar("SELECT mount_point FROM managed_mounts")
        .fetch_all(&server.state.db)
        .await
        .unwrap();
    assert_eq!(points, vec!["/mnt/phase5-unrelated"]);
    assert_eq!(
        casaos::mount_owner(
            point,
            &server.state.config.data_dir,
            &server.state.config.storage_dir,
            &points
        ),
        "casaos"
    );
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"must remain intact");
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM storage_operations")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(operations, 1, "detach must not enqueue a mount or unmount");
    let audits: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE action = 'casaos.mount.detach'")
            .fetch_one(&server.state.db)
            .await
            .unwrap();
    assert_eq!(audits, 2);
}

#[tokio::test]
async fn smb_and_casaos_migration_gates_behave_safely() {
    let srv = TestServer::start().await;
    srv.create_user("admin", "AdminPass!1234", Role::Admin)
        .await;
    let admin = srv.login("admin", "AdminPass!1234").await;

    // SMB status degrades cleanly when storage helper is not running.
    let (status, _, smb_status) = srv
        .request("GET", "/api/admin/smb/status", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{smb_status}");
    assert_eq!(smb_status["helperAvailable"], false);

    // Register a safe temporary directory as a read-write host root and create a subfolder for SMB sharing.
    let root_dir = tempfile::tempdir().unwrap();
    let share_dir = root_dir.path().join("Media");
    std::fs::create_dir_all(&share_dir).unwrap();
    let (status, _, root_res) = srv
        .request(
            "POST",
            "/api/admin/files/roots",
            Some(json!({
                "label": "TestPool",
                "path": root_dir.path().to_string_lossy(),
                "mode": "read-write"
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{root_res}");
    let root_id = root_res["id"].as_str().unwrap().to_string();

    // Non-guest SMB share without validUsers is rejected.
    let (status, _, bad_smb) = srv
        .request(
            "POST",
            "/api/admin/smb/shares",
            Some(json!({
                "shareName": "Media",
                "hostRootId": root_id,
                "relativePath": "/Media",
                "readOnly": true,
                "guestOk": false,
                "validUsers": []
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_smb}");

    // Valid least-privilege SMB share is stored in DB cleanly and flags `applied: false` while helper is off.
    let (status, _, created_smb) = srv
        .request(
            "POST",
            "/api/admin/smb/shares",
            Some(json!({
                "shareName": "Media",
                "hostRootId": root_id,
                "relativePath": "/Media",
                "comment": "Family media",
                "readOnly": true,
                "guestOk": false,
                "validUsers": ["ubuntu"]
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created_smb}");
    assert_eq!(created_smb["share"]["shareName"], "Media");
    assert_eq!(created_smb["applied"], false);
    let share_id = created_smb["share"]["id"].as_str().unwrap().to_string();

    let (status, _, list_smb) = srv
        .request("GET", "/api/admin/smb/shares", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_smb["shares"].as_array().unwrap().len(), 1);

    let (status, _, del_smb) = srv
        .request(
            "DELETE",
            &format!("/api/admin/smb/shares/{share_id}"),
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{del_smb}");

    // CasaOS SMB migration preview stays read-only & opt-in; smb-import refuses unknown shares cleanly.
    let (status, _, smb_preview) = srv
        .request(
            "GET",
            "/api/admin/storage/casaos/smb-preview",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{smb_preview}");
    assert_eq!(smb_preview["migrationIsOptIn"], true);
    assert_eq!(smb_preview["writesConfig"], false);

    let (status, _, missing_import) = srv
        .request(
            "POST",
            "/api/admin/storage/casaos/smb-import",
            Some(json!({
                "casaShareName": "__nonexistent_casa_share__",
                "hostRootId": root_id,
                "validUsers": ["ubuntu"]
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing_import}");

    // CasaOS removal readiness and remove endpoint stay safely blocked until backup/rollback gates pass.
    let (status, _, readiness) = srv
        .request(
            "GET",
            "/api/admin/storage/casaos/removal-readiness",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{readiness}");
    assert_eq!(readiness["ready"], false);

    let (status, _, remove_res) = srv
        .request(
            "POST",
            "/api/admin/storage/casaos/remove",
            Some(json!({"confirm": true, "typed": "casaos"})),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{remove_res}");
}
