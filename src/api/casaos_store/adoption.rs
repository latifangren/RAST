//! Register an existing CasaOS Compose project without taking over lifecycle.

use std::path::Path as FsPath;

use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::{AdminUser, ClientIp},
    casaos_store::{self, template},
    docker::{compose, protocol},
    error::{AppError, AppResult},
    host_storage::{
        client::{HelperError, StorageHelperClient},
        protocol as storage,
    },
    state::AppState,
};

use super::{install_casa_instance, InstallSpec};

/// Open through directory descriptors so renamed paths/symlinks cannot turn
/// adoption into arbitrary file reads. Use the open directory descriptors
/// directly so this check does not require procfs.
fn read_adoption_source(
    root: &FsPath,
    app: &str,
) -> AppResult<(String, String, std::path::PathBuf)> {
    use std::{
        ffi::CString,
        fs::{File, OpenOptions},
        io::{self, Read},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::OpenOptionsExt,
        },
    };
    if !storage::valid_casaos_app_name(app) {
        return Err(AppError::bad_request("invalid CasaOS application name"));
    }
    let open_child = |dir: &File, name: &str, flags| -> io::Result<File> {
        let name = CString::new(name)?;
        // SAFETY: the caller supplies one validated component (or a literal),
        // `dir` keeps its descriptor open, and these flags cannot create a file.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful openat transfers ownership of a new descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    };
    let base = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(root)
        .map_err(|_| AppError::NotFound("CasaOS AppData root unavailable"))?;
    let dir = open_child(&base, app, libc::O_DIRECTORY)
        .map_err(|_| AppError::NotFound("CasaOS application directory unavailable"))?;
    let read = |name: &str| -> AppResult<Option<String>> {
        let file = match open_child(&dir, name, libc::O_NONBLOCK) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(AppError::bad_request(
                    "cannot safely read CasaOS configuration",
                ))
            }
        };
        let metadata = file
            .metadata()
            .map_err(|_| AppError::bad_request("cannot inspect CasaOS configuration"))?;
        if !metadata.is_file() || metadata.len() > compose::MAX_COMPOSE_BYTES as u64 {
            return Err(AppError::bad_request(
                "CasaOS configuration must be a bounded regular file",
            ));
        }
        let mut text = String::new();
        file.take(compose::MAX_COMPOSE_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|_| AppError::bad_request("cannot read CasaOS configuration as UTF-8"))?;
        if text.len() > compose::MAX_COMPOSE_BYTES {
            return Err(AppError::bad_request("CasaOS configuration is too large"));
        }
        Ok(Some(text))
    };
    for filename in crate::host_storage::casaos::COMPOSE_FILENAMES {
        if let Some(text) = read(filename)? {
            return Ok((
                text,
                read(".env")?.unwrap_or_default(),
                root.join(app).join(filename),
            ));
        }
    }
    Err(AppError::NotFound("CasaOS Compose file not found"))
}

async fn load_adoption(
    state: &AppState,
    root: &FsPath,
    app: &str,
) -> AppResult<(
    template::RenderedInstallPlan,
    Option<casaos_store::CasaStoreAppDetail>,
    template::AdoptionMetadata,
    std::path::PathBuf,
)> {
    let (compose, dotenv, compose_path, native) = match read_adoption_source(root, app) {
        Ok((compose, dotenv, path)) => (compose, dotenv, path, false),
        Err(not_found @ AppError::NotFound(_))
            if root == FsPath::new(protocol::CASAOS_APPDATA_ROOT) =>
        {
            let source = match StorageHelperClient::default()
                .casaos_adoption_source(app)
                .await
            {
                Ok(Some(source)) => source,
                Ok(None) => return Err(not_found),
                Err(HelperError::Failed { code, .. }) if code == "unsafe_casaos_source" => {
                    return Err(AppError::bad_request(
                        "cannot safely read native CasaOS configuration",
                    ));
                }
                Err(HelperError::Unavailable(_))
                    if !crate::host_storage::casaos::native_adoption_source(app) =>
                {
                    return Err(not_found);
                }
                Err(_) => {
                    return Err(AppError::unavailable(
                        "cannot read native CasaOS configuration; check that the RAST storage helper is up to date and running",
                    ));
                }
            };
            let path = FsPath::new(storage::CASAOS_INSTALL_ROOT)
                .join(app)
                .join(storage::CASAOS_NATIVE_COMPOSE_FILENAME);
            (source.compose, source.dotenv, path, true)
        }
        Err(error) => return Err(error),
    };
    let dir = compose_path
        .parent()
        .ok_or_else(|| AppError::bad_request("invalid CasaOS directory"))?;
    // Approval is checked separately on POST; GET must show the requirements.
    let mut plan = template::prepare_adoption(&compose, &dotenv, dir, true)?;
    if native {
        // Relative binds resolve next to Compose. AppData is the separate data path.
        plan.appdata_dir = root.join(app).to_string_lossy().into_owned();
    }
    let metadata = template::adoption_metadata(&compose)?;
    let catalog =
        casaos_store::find_catalog_match(&state.db, &[app.to_string(), plan.project_name.clone()])
            .await?;
    Ok((plan, catalog, metadata, compose_path))
}

/// Fail closed when labels do not tie the whole project to the exact source.
fn match_adoption_identity(
    rows: &Value,
    project: &str,
    compose_path: &FsPath,
    services: &std::collections::BTreeSet<&str>,
) -> AppResult<usize> {
    let items = rows["items"]
        .as_array()
        .ok_or_else(|| AppError::unavailable("Docker returned invalid Compose identity data"))?;
    let workdir = compose_path.parent().and_then(FsPath::to_str);
    let source = compose_path.to_str();
    let mut seen = std::collections::BTreeSet::new();
    let mut count = 0;
    for row in items {
        let field = |name: &str| {
            row.get(name)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let (Some(service), Some(dir), Some(config)) =
            (field("service"), field("workingDir"), field("configFiles"))
        else {
            return Err(AppError::conflict(
                "Docker containers lack the required Compose labels",
            ));
        };
        if field("project") != Some(project)
            || Some(dir) != workdir
            || Some(config) != source
            || !services.contains(service)
        {
            return Err(AppError::conflict(
                "Docker project does not uniquely match this CasaOS Compose file and its services",
            ));
        }
        if field("oneoff").is_some_and(|flag| flag.eq_ignore_ascii_case("false")) {
            seen.insert(service);
            count += 1;
        } else if !field("oneoff").is_some_and(|flag| flag.eq_ignore_ascii_case("true")) {
            return Err(AppError::conflict(
                "Docker containers have an unknown Compose one-off status",
            ));
        }
    }
    if count == 0 || &seen != services {
        return Err(AppError::conflict(
            "Docker has no matching non-one-off container for every Compose service",
        ));
    }
    Ok(count)
}

async fn verify_adoption_identity(
    state: &AppState,
    plan: &template::RenderedInstallPlan,
    compose_path: &FsPath,
) -> AppResult<usize> {
    let document = crate::casaos_store::yaml::parse_yaml(&plan.compose_yaml)
        .map_err(|_| AppError::bad_request("cannot read services from staged Compose file"))?;
    let services = document["services"]
        .as_object()
        .ok_or_else(|| AppError::bad_request("Compose services must be a mapping"))?;
    let services = services.keys().map(String::as_str).collect();
    let rows = state
        .docker
        .call(
            protocol::WorkerRequest::new(protocol::WorkerOp::ComposeIdentity)
                .project(&plan.project_name),
        )
        .await?;
    match_adoption_identity(&rows, &plan.project_name, compose_path, &services)
}

pub(super) async fn adoption_plan(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(app): Path<String>,
) -> AppResult<Json<Value>> {
    adoption_plan_at(
        &state,
        FsPath::new(crate::host_storage::casaos::APPDATA_DIR),
        &app,
    )
    .await
}

async fn adoption_plan_at(state: &AppState, root: &FsPath, app: &str) -> AppResult<Json<Value>> {
    let (plan, catalog, _metadata, compose_path) = load_adoption(state, root, app).await?;
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM casa_app_instances WHERE project_name = ? OR appdata_dir = ?)",
    )
    .bind(&plan.project_name)
    .bind(&plan.appdata_dir)
    .fetch_one(&state.db)
    .await?;
    let verified_count = if already {
        None
    } else {
        Some(verify_adoption_identity(state, &plan, &compose_path).await?)
    };
    Ok(Json(json!({
        "projectName": plan.project_name, "appdataDir": plan.appdata_dir,
        "verifiedContainerCount": verified_count,
        "compatibility": plan.compatibility, "alreadyAdopted": already,
        "matchedStoreApp": catalog.as_ref().map(|c| json!({"id": c.id, "title": c.title, "iconUrl": c.icon_url, "category": c.category})),
        "envKeys": plan.env_entries.iter().map(|(key, _, _)| key).collect::<Vec<_>>(),
        "startsContainers": false, "writesOriginalFiles": false,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AdoptCasaBody {
    confirm: bool,
    #[serde(default)]
    approve_overrides: bool,
}

pub(super) async fn adopt_casa_app(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(app): Path<String>,
    Json(body): Json<AdoptCasaBody>,
) -> AppResult<Json<Value>> {
    adopt_casa_app_at(
        &state,
        &admin,
        &ip,
        &app,
        body,
        FsPath::new(crate::host_storage::casaos::APPDATA_DIR),
    )
    .await
}

async fn adopt_casa_app_at(
    state: &AppState,
    admin: &AdminUser,
    ip: &ClientIp,
    app: &str,
    body: AdoptCasaBody,
    root: &FsPath,
) -> AppResult<Json<Value>> {
    if !body.confirm {
        return Err(AppError::bad_request(
            "explicit adoption confirmation required",
        ));
    }
    let (plan, catalog, metadata, compose_path) = load_adoption(state, root, app).await?;
    if plan.compatibility.status == template::CompatibilityStatus::RequiresOverride
        && !body.approve_overrides
    {
        return Err(AppError::bad_request(
            "admin override confirmation required",
        ));
    }
    verify_adoption_identity(state, &plan, &compose_path).await?;
    // Store only the sanitized staged template. The original may contain
    // plaintext credentials and must never reach instance-config responses.
    let spec = InstallSpec {
        store_app_id: catalog.as_ref().map(|c| c.id.clone()),
        raw_app_id: app.to_string(),
        title: catalog
            .as_ref()
            .map(|c| c.title.clone())
            .filter(|value| !value.is_empty())
            .or_else(|| (!metadata.title.is_empty()).then(|| metadata.title.clone()))
            .unwrap_or_else(|| app.to_string()),
        icon_url: catalog
            .as_ref()
            .map(|c| c.icon_url.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or(metadata.icon_url),
        category: catalog
            .as_ref()
            .map(|c| c.category.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                if metadata.category.is_empty() {
                    "Imported".into()
                } else {
                    metadata.category
                }
            }),
        tagline: catalog
            .as_ref()
            .map(|c| c.tagline.clone())
            .unwrap_or_default(),
        source_name: catalog
            .as_ref()
            .map(|c| c.source_name.clone())
            .unwrap_or_else(|| "casaos".into()),
        compose_template: plan.compose_yaml.clone(),
        overrides: template::InstallOverrides {
            project_name: Some(plan.project_name.clone()),
            appdata_dir: Some(plan.appdata_dir.clone()),
            approve_overrides: body.approve_overrides,
            ..Default::default()
        },
        webui_scheme: if metadata.scheme.is_empty() {
            catalog
                .as_ref()
                .map(|c| c.scheme.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "http".into())
        } else {
            metadata.scheme
        },
        // Prefer installed metadata if it agrees with a published port. With
        // no published ports, it may describe a host-networked service.
        // Never use the catalog's fresh-install default for this app.
        webui_port: metadata
            .port
            .filter(|port| plan.host_ports.is_empty() || plan.host_ports.contains(port)),
        webui_index: if metadata.index_path.is_empty() {
            catalog
                .as_ref()
                .map(|c| c.index_path.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/".into())
        } else {
            metadata.index_path
        },
        start: false,
        adoption: Some(plan),
    };
    install_casa_instance(state, admin, ip, spec).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::casaos_store::get_instance_config;
    use sqlx::Row;

    #[test]
    fn adoption_source_refuses_symlinks_and_traversal() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("AppData");
        let app = root.join("demo");
        std::fs::create_dir_all(&app).unwrap();
        let source = "name: demo\nservices:\n  web:\n    image: alpine\n";
        std::fs::write(app.join("docker-compose.yml"), source).unwrap();
        std::fs::write(app.join(".env"), "TOKEN=fixture-secret\n").unwrap();
        let (compose, dotenv, path) = read_adoption_source(&root, "demo").unwrap();
        assert_eq!(compose, source);
        assert_eq!(dotenv, "TOKEN=fixture-secret\n");
        assert_eq!(path, app.join("docker-compose.yml"));
        assert!(read_adoption_source(&root, "../demo").is_err());
        std::os::unix::fs::symlink(&app, root.join("link")).unwrap();
        assert!(read_adoption_source(&root, "link").is_err());
        std::fs::remove_file(app.join(".env")).unwrap();
        std::os::unix::fs::symlink(app.join("docker-compose.yml"), app.join(".env")).unwrap();
        assert!(read_adoption_source(&root, "demo").is_err());
        assert_eq!(
            std::fs::read_to_string(app.join("docker-compose.yml")).unwrap(),
            source
        );
    }

    #[test]
    fn adoption_identity_requires_all_services_and_one_source() {
        let path = FsPath::new("/fixture/compose.yaml");
        let services = ["web", "db"].into_iter().collect();
        let row = |service: &str, oneoff: &str| {
            json!({"project": "demo", "service": service,
            "workingDir": "/fixture", "configFiles": "/fixture/compose.yaml", "oneoff": oneoff})
        };
        let web = row("web", "False");
        let db = row("db", "False");
        let mut wrong_source = db.clone();
        wrong_source["configFiles"] = json!("/fixture/other.yaml");
        let mut missing_label = db.clone();
        missing_label.as_object_mut().unwrap().remove("workingDir");
        let mut wrong_project = db.clone();
        wrong_project["project"] = json!("other");
        for rejected in [
            json!([]),
            json!([web]),
            json!([web, row("db", "True")]),
            json!([web, db, row("orphan", "False")]),
            json!([web, db, wrong_source]),
            json!([web, db, missing_label]),
            json!([web, db, wrong_project]),
        ] {
            assert!(matches!(
                match_adoption_identity(&json!({"items": rejected}), "demo", path, &services),
                Err(AppError::Conflict(_))
            ));
        }
        assert_eq!(
            match_adoption_identity(
                &json!({"items": [web, db, row("web", "false")]}),
                "demo",
                path,
                &services
            )
            .unwrap(),
            3
        );
    }

    #[tokio::test]
    async fn adopts_tempdir_app_with_encrypted_env_and_validation_only_worker() {
        use crate::{
            auth::{AuthUser, Role},
            config::{Config, FileConfig},
        };
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("DATA/AppData");
        let app = root.join("demo");
        std::fs::create_dir_all(&app).unwrap();
        let source = r#"name: original_project
services:
  web:
    image: alpine
    container_name: original-container
    env_file: .env
    ports:
      - "18080:80"
x-casaos:
  title:
    en_us: Original App
  icon: /original-icon.png
  category: Original Category
  scheme: https
  index: /admin
  port_map: "80"
"#;
        std::fs::write(app.join("docker-compose.yml"), source).unwrap();
        std::fs::write(app.join(".env"), "PASSWORD=fixture-secret\n").unwrap();
        let socket = temp.path().join("worker.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let worker_calls = calls.clone();
        let compose_path = app.join("docker-compose.yml");
        let identity_matches = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_matches = identity_matches.clone();
        let worker = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: protocol::WorkerRequest = serde_json::from_str(&line).unwrap();
                worker_calls.lock().unwrap().push(request.op);
                let data = match request.op {
                    protocol::WorkerOp::ComposeIdentity => {
                        assert_eq!(request.project.as_deref(), Some("original_project"));
                        let config = if worker_matches.load(std::sync::atomic::Ordering::SeqCst) {
                            compose_path.to_string_lossy().into_owned()
                        } else {
                            format!("{},other.yml", compose_path.display())
                        };
                        json!({"items": [{"project": "original_project", "service": "web",
                            "workingDir": compose_path.parent().unwrap(), "configFiles": config, "oneoff": "False"}]})
                    }
                    protocol::WorkerOp::Version | protocol::WorkerOp::ComposeValidate => {
                        json!({"rastVersion": crate::VERSION, "valid": true})
                    }
                    op => panic!("adoption must not invoke {op:?}"),
                };
                let response = protocol::WorkerResponse::success(request.id, data);
                let mut response = serde_json::to_vec(&response).unwrap();
                response.push(b'\n');
                write.write_all(&response).await.unwrap();
            }
        });
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(temp.path().join("rast-data")),
                storage_dir: Some(temp.path().join("storage")),
                worker_socket: Some(socket),
                docker_enabled: Some(false),
                packages_check_interval_minutes: Some(0),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        // Keep the background watchers on the disabled manager. Only the
        // request under test can use the enabled manager and mock worker.
        let mut worker_config = cfg.clone();
        worker_config.docker_enabled = true;
        let mut state = AppState::new(cfg).await.unwrap();
        state.docker = crate::docker::DockerManager::new(&worker_config);
        sqlx::query(
            "INSERT INTO casa_store_apps
             (id, source_id, app_id, title, tagline, description, category, developer, author,
              icon_url, thumbnail_url, screenshots_json, architectures_json, main_service,
              port_map, scheme, index_path, tips_json, compose_yaml, raw_metadata_json, featured, updated_at)
             VALUES ('official:demo', 'official', 'demo', 'Fixture App', '', '', 'Tools', '', '',
                     '', '', '[]', '[]', 'web', '8080', 'http', '/', '{}', ?, '{}', 0, 1)"
        ).bind(source).execute(&state.db).await.unwrap();
        let user = crate::users::create(
            &state.db,
            &state.config,
            "admin",
            "AdminPass!1234",
            Role::Admin,
            None,
            None,
        )
        .await
        .unwrap();
        let admin = AdminUser(AuthUser {
            id: user.id,
            username: user.username,
            display_name: user.display_name,
            role: Role::Admin,
            must_change_password: false,
            quota_bytes: user.quota_bytes,
            session_id: "test".into(),
        });
        let ip = ClientIp("127.0.0.1".parse().unwrap());
        let body = || AdoptCasaBody {
            confirm: true,
            approve_overrides: true,
        };
        assert!(matches!(
            adopt_casa_app_at(&state, &admin, &ip, "demo", body(), &root).await,
            Err(AppError::Conflict(_))
        ));
        assert!(!calls
            .lock()
            .unwrap()
            .contains(&protocol::WorkerOp::ComposeValidate));
        use std::sync::atomic::Ordering::SeqCst;
        identity_matches.store(true, SeqCst);
        let Json(preview) = adoption_plan_at(&state, &root, "demo").await.unwrap();
        assert_eq!(preview["verifiedContainerCount"], 1);
        assert!(!preview.to_string().contains("fixture-secret"));
        identity_matches.store(false, SeqCst);
        assert!(matches!(
            adopt_casa_app_at(&state, &admin, &ip, "demo", body(), &root).await,
            Err(AppError::Conflict(_))
        ));
        let registrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM apps")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(registrations, 0);
        assert!(!calls
            .lock()
            .unwrap()
            .contains(&protocol::WorkerOp::ComposeValidate));
        identity_matches.store(true, SeqCst);
        let Json(result) = adopt_casa_app_at(&state, &admin, &ip, "demo", body(), &root)
            .await
            .unwrap();
        assert_eq!(result["projectName"], "original_project");
        assert!(result["jobId"].is_null());
        let row = sqlx::query(
            "SELECT c.store_app_id, c.title, c.icon_url, c.category, c.adopted_from_casaos,
                    c.webui_scheme, c.webui_port, c.webui_index, c.compose_template, c.appdata_dir,
                    a.env_json, a.compose
             FROM casa_app_instances c JOIN apps a ON a.id = c.managed_app_id",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(row.get::<i64, _>("adopted_from_casaos"), 1);
        assert_eq!(row.get::<String, _>("store_app_id"), "official:demo");
        assert_eq!(row.get::<String, _>("title"), "Fixture App");
        assert_eq!(row.get::<String, _>("icon_url"), "/original-icon.png");
        assert_eq!(row.get::<String, _>("category"), "Tools");
        assert_eq!(row.get::<String, _>("webui_scheme"), "https");
        assert_eq!(row.get::<i64, _>("webui_port"), 18080);
        assert_eq!(row.get::<String, _>("webui_index"), "/admin");
        let stored: Value = serde_json::from_str(&row.get::<String, _>("env_json")).unwrap();
        assert_eq!(stored.as_array().unwrap().len(), 1);
        assert_eq!(stored[0]["secret"], true);
        assert_eq!(row.get::<String, _>("appdata_dir"), app.to_string_lossy());
        for column in ["env_json", "compose", "compose_template"] {
            assert!(!row.get::<String, _>(column).contains("fixture-secret"));
        }
        let Json(config) = get_instance_config(
            State(state.clone()),
            admin.clone(),
            Path(result["instanceId"].as_str().unwrap().to_string()),
        )
        .await
        .unwrap();
        assert!(!config.to_string().contains("fixture-secret"));
        assert!(
            adopt_casa_app_at(&state, &admin, &ip, "demo", body(), &root)
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(app.join("docker-compose.yml")).unwrap(),
            source
        );
        assert_eq!(
            std::fs::read_to_string(app.join(".env")).unwrap(),
            "PASSWORD=fixture-secret\n"
        );
        worker.abort();
        assert!(calls
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, protocol::WorkerOp::ComposeValidate)));
    }
}
