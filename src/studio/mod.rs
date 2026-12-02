//! Sandbox Studio & `/app/<slug>` deployments + Custom RAST Package Builder.

pub mod package;
pub mod runner;
pub mod serve;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::{
    auth::AuthUser,
    db::now_ms,
    error::{AppError, AppResult},
    state::AppState,
    storage::Access,
};

pub use runner::{Notify, RuntimeStatus, StudioManager};

/// Tell the project's owner and administrators that it changed (Sandbox
/// Studio reloads its list and the open project).
pub fn changed(state: &AppState, project: &SandboxProject, reason: &str) {
    state.events.publish_user_and_admin(
        "studio.changed",
        project.owner_id,
        serde_json::json!({ "projectId": project.id, "reason": reason }),
    );
}

/// What a running project tells its owner: new output (`studio.logs`) and
/// that the process ended by itself (`studio.changed`, reason `exited`).
pub fn notifier(state: &AppState, project: &SandboxProject) -> Notify {
    let events = state.events.clone();
    let owner = project.owner_id;
    let id = project.id.clone();
    std::sync::Arc::new(move |what: runner::Happened| {
        let (kind, reason) = match what {
            runner::Happened::Output => ("studio.logs", "output"),
            runner::Happened::Exited => ("studio.changed", "exited"),
        };
        events.publish_user_and_admin(
            kind,
            owner,
            serde_json::json!({ "projectId": id, "reason": reason }),
        );
    })
}

const MAX_PROJECTS_PER_USER: i64 = 50;
const RESERVED_SLUGS: &[&str] = &[
    "api", "assets", "app", "apps", "healthz", "login", "setup", "static", "favicon", "manifest",
    "robots", "ws",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxProject {
    pub id: String,
    pub owner_id: i64,
    pub name: String,
    pub slug: String,
    pub folder: String,
    pub mode: String,
    pub runtime: String,
    pub command: String,
    pub port: Option<u16>,
    pub public_dir: String,
    pub visibility: String,
    pub deployed: bool,
    pub deployed_at: Option<i64>,
    pub package_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectView {
    #[serde(flatten)]
    pub project: SandboxProject,
    pub status: RuntimeStatus,
    pub preview_url: String,
    pub deploy_url: String,
    pub detected_kind: String,
    pub detected_mode: String,
    pub detected_command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedProject {
    pub kind: String,
    pub mode: String,
    pub runtime: String,
    pub command: String,
    pub public_dir: String,
}

/// Normalize and validate a URL slug for `/app/<slug>`.
pub fn clean_slug(input: &str) -> AppResult<String> {
    let mut out = String::new();
    let mut dash = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.') && !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() < 2 || out.len() > 48 {
        return Err(AppError::bad_request(
            "project slug must be 2-48 lowercase letters, digits or hyphens",
        ));
    }
    if RESERVED_SLUGS.contains(&out.as_str()) {
        return Err(AppError::bad_request(format!(
            "slug '{out}' is reserved by RAST"
        )));
    }
    Ok(out)
}

pub fn validate_mode(mode: &str) -> AppResult<&'static str> {
    match mode.trim() {
        "" | "auto" => Ok("auto"),
        "static" => Ok("static"),
        "server" => Ok("server"),
        _ => Err(AppError::bad_request(
            "mode must be auto, static, or server",
        )),
    }
}

pub fn validate_visibility(v: &str) -> AppResult<&'static str> {
    match v.trim() {
        "" | "public" => Ok("public"),
        "auth" => Ok("auth"),
        "private" => Ok("private"),
        _ => Err(AppError::bad_request(
            "visibility must be public, auth, or private",
        )),
    }
}

pub fn clean_rel_dir(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') || seg.contains('\0') {
            return Err(AppError::bad_request("invalid public directory path"));
        }
    }
    Ok(trimmed.to_string())
}

/// Inspect a project directory and detect stack, mode, start command, and static root.
pub fn detect_project(dir: &Path) -> DetectedProject {
    let has = |rel: &str| dir.join(rel).exists();

    for sub in ["dist", "build", "out", "public"] {
        if dir.join(sub).join("index.html").is_file() && !has("package.json") {
            return DetectedProject {
                kind: "Static Web".into(),
                mode: "static".into(),
                runtime: "static".into(),
                command: String::new(),
                public_dir: sub.into(),
            };
        }
    }

    if has("package.json") {
        let pkg = std::fs::read_to_string(dir.join("package.json")).unwrap_or_default();
        let parsed: serde_json::Value = serde_json::from_str(&pkg).unwrap_or_default();
        let scripts = parsed.get("scripts").and_then(|v| v.as_object());
        let has_script = |k: &str| scripts.is_some_and(|m| m.contains_key(k));
        let deps_text = format!(
            "{} {}",
            parsed
                .get("dependencies")
                .unwrap_or(&serde_json::Value::Null),
            parsed
                .get("devDependencies")
                .unwrap_or(&serde_json::Value::Null)
        );
        if deps_text.contains("\"vite\"") && has_script("dev") {
            let public_dir = if dir.join("dist").join("index.html").is_file() {
                "dist".into()
            } else {
                String::new()
            };
            return DetectedProject {
                kind: "Vite / Node.js".into(),
                mode: if public_dir.is_empty() {
                    "server".into()
                } else {
                    "static".into()
                },
                runtime: "nodejs".into(),
                command: "npm run dev -- --host 127.0.0.1 --port $PORT".into(),
                public_dir,
            };
        }
        if has_script("start") {
            return DetectedProject {
                kind: "Node.js".into(),
                mode: "server".into(),
                runtime: "nodejs".into(),
                command: "npm start".into(),
                public_dir: String::new(),
            };
        }
        if has_script("dev") {
            return DetectedProject {
                kind: "Node.js".into(),
                mode: "server".into(),
                runtime: "nodejs".into(),
                command: "npm run dev".into(),
                public_dir: String::new(),
            };
        }
    }

    if has("index.html") {
        return DetectedProject {
            kind: "Static HTML".into(),
            mode: "static".into(),
            runtime: "static".into(),
            command: String::new(),
            public_dir: String::new(),
        };
    }

    if has("index.php") {
        return DetectedProject {
            kind: "PHP".into(),
            mode: "server".into(),
            runtime: "php".into(),
            command: "php -S 127.0.0.1:$PORT".into(),
            public_dir: String::new(),
        };
    }

    if has("app.py") || has("main.py") || has("server.py") || has("requirements.txt") {
        let entry = if has("app.py") {
            "app.py"
        } else if has("main.py") {
            "main.py"
        } else if has("server.py") {
            "server.py"
        } else {
            ""
        };
        let cmd = if !entry.is_empty() {
            format!("python3 {entry}")
        } else {
            "python3 -m http.server $PORT --bind 127.0.0.1".into()
        };
        return DetectedProject {
            kind: "Python".into(),
            mode: "server".into(),
            runtime: "python".into(),
            command: cmd,
            public_dir: String::new(),
        };
    }

    if has("go.mod") {
        return DetectedProject {
            kind: "Go".into(),
            mode: "server".into(),
            runtime: "go".into(),
            command: "go run .".into(),
            public_dir: String::new(),
        };
    }

    DetectedProject {
        kind: "Static Folder".into(),
        mode: "static".into(),
        runtime: "static".into(),
        command: String::new(),
        public_dir: String::new(),
    }
}

fn row_to_project(row: &sqlx::sqlite::SqliteRow) -> SandboxProject {
    SandboxProject {
        id: row.get("id"),
        owner_id: row.get("owner_id"),
        name: row.get("name"),
        slug: row.get("slug"),
        folder: row.get("folder"),
        mode: row.get("mode"),
        runtime: row.get("runtime"),
        command: row.get("command"),
        port: row.get::<Option<i64>, _>("port").map(|p| p as u16),
        public_dir: row.get("public_dir"),
        visibility: row.get("visibility"),
        deployed: row.get::<i64, _>("deployed") != 0,
        deployed_at: row.get("deployed_at"),
        package_id: row.get("package_id"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub async fn list_projects(pool: &SqlitePool, user: &AuthUser) -> AppResult<Vec<SandboxProject>> {
    let rows = if user.is_admin() {
        sqlx::query("SELECT * FROM sandbox_projects ORDER BY updated_at DESC")
            .fetch_all(pool)
            .await?
    } else {
        sqlx::query("SELECT * FROM sandbox_projects WHERE owner_id = ? ORDER BY updated_at DESC")
            .bind(user.id)
            .fetch_all(pool)
            .await?
    };
    Ok(rows.iter().map(row_to_project).collect())
}

async fn list_projects_owned_by(
    pool: &SqlitePool,
    owner_id: i64,
) -> AppResult<Vec<SandboxProject>> {
    let rows = sqlx::query("SELECT * FROM sandbox_projects WHERE owner_id = ?")
        .bind(owner_id)
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(row_to_project).collect())
}

pub async fn get_project(pool: &SqlitePool, id: &str) -> AppResult<Option<SandboxProject>> {
    let row = sqlx::query("SELECT * FROM sandbox_projects WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(row_to_project))
}

pub async fn get_project_by_slug(
    pool: &SqlitePool,
    slug: &str,
) -> AppResult<Option<SandboxProject>> {
    let row = sqlx::query("SELECT * FROM sandbox_projects WHERE slug = ?")
        .bind(slug)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(row_to_project))
}

pub async fn owned_project(
    pool: &SqlitePool,
    user: &AuthUser,
    id: &str,
) -> AppResult<SandboxProject> {
    let p = get_project(pool, id)
        .await?
        .ok_or(AppError::NotFound("project not found"))?;
    if p.owner_id != user.id && !user.is_admin() {
        return Err(AppError::Forbidden("you do not own this project"));
    }
    Ok(p)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProjectInput {
    pub name: String,
    pub slug: Option<String>,
    pub folder: String,
    pub mode: Option<String>,
    pub command: Option<String>,
    pub public_dir: Option<String>,
    pub visibility: Option<String>,
}

pub async fn create_project(
    state: &AppState,
    user: &AuthUser,
    input: CreateProjectInput,
) -> AppResult<SandboxProject> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_projects WHERE owner_id = ?")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    if count >= MAX_PROJECTS_PER_USER {
        return Err(AppError::bad_request(
            "maximum number of sandbox projects reached",
        ));
    }
    let name = input.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::bad_request(
            "project name must be 1-80 characters",
        ));
    }
    let slug = clean_slug(
        input
            .slug
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(name),
    )?;
    if get_project_by_slug(&state.db, &slug).await?.is_some() {
        return Err(AppError::conflict(format!(
            "a project with slug '{slug}' already exists"
        )));
    }
    let resolved = state
        .storage
        .resolve(&state.db, user, input.folder.trim(), Access::Read)
        .await?;
    if !resolved.physical.is_dir() {
        return Err(AppError::bad_request("project folder must be a directory"));
    }
    let detected = detect_project(&resolved.physical);
    let mode = validate_mode(input.mode.as_deref().unwrap_or("auto"))?;
    let visibility = validate_visibility(input.visibility.as_deref().unwrap_or("public"))?;
    let command = input
        .command
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let public_dir = clean_rel_dir(input.public_dir.as_deref().unwrap_or(&detected.public_dir))?;

    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sandbox_projects (id, owner_id, name, slug, folder, mode, runtime, command, public_dir, visibility, deployed, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
    )
    .bind(&id)
    .bind(user.id)
    .bind(name)
    .bind(&slug)
    .bind(resolved.logical.as_string())
    .bind(mode)
    .bind(&detected.runtime)
    .bind(&command)
    .bind(&public_dir)
    .bind(visibility)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await?;

    get_project(&state.db, &id)
        .await?
        .ok_or_else(|| AppError::internal("failed to load created project"))
}

pub async fn resolve_project_dir(state: &AppState, project: &SandboxProject) -> AppResult<PathBuf> {
    let owner = load_owner(&state.db, project.owner_id).await?;
    let resolved = state
        .storage
        .resolve(&state.db, &owner, &project.folder, Access::Read)
        .await?;
    if !resolved.physical.is_dir() {
        return Err(AppError::NotFound("project folder no longer exists"));
    }
    Ok(resolved.physical)
}

/// Whether a project of this owner may run, deploy and be served: Sandbox
/// Studio is for active administrators only (see `access::app_admin_only`).
pub async fn owner_may_run(pool: &SqlitePool, owner_id: i64) -> AppResult<bool> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM users WHERE id = ? AND active = 1 AND role = 'admin'")
            .bind(owner_id)
            .fetch_optional(pool)
            .await?;
    Ok(found.is_some())
}

/// Stop and undeploy every project of an account that is no longer an
/// active administrator (demoted or deactivated).
pub async fn end_projects_of(state: &AppState, owner_id: i64) {
    let projects = match list_projects_owned_by(&state.db, owner_id).await {
        Ok(projects) => projects,
        Err(e) => {
            tracing::warn!(owner_id, error = %e, "cannot list the Studio projects to end");
            return;
        }
    };
    for mut project in projects {
        let running = state.studio.active_port(&project.id).is_some();
        state.studio.stop(&project.id).await;
        if project.deployed {
            let now = crate::db::now_ms();
            if let Err(e) =
                sqlx::query("UPDATE sandbox_projects SET deployed = 0, updated_at = ? WHERE id = ?")
                    .bind(now)
                    .bind(&project.id)
                    .execute(&state.db)
                    .await
            {
                tracing::warn!(project = %project.id, error = %e, "cannot undeploy a Studio project");
                continue;
            }
            project.deployed = false;
            project.updated_at = now;
            changed(state, &project, "undeployed");
        } else if running {
            changed(state, &project, "stopped");
        }
    }
}

async fn load_owner(pool: &SqlitePool, user_id: i64) -> AppResult<AuthUser> {
    let row = sqlx::query(
        "SELECT id, username, display_name, role, active, quota_bytes, must_change_password FROM users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("project owner not found"))?;
    let role_str: String = row.get("role");
    let role = crate::auth::Role::parse(&role_str).unwrap_or(crate::auth::Role::User);
    if role != crate::auth::Role::Admin || row.get::<i64, _>("active") == 0 {
        return Err(AppError::Forbidden(
            "the project's owner is no longer an active administrator",
        ));
    }
    Ok(AuthUser {
        id: row.get("id"),
        username: row.get("username"),
        display_name: row.get("display_name"),
        role,
        quota_bytes: row.get("quota_bytes"),
        must_change_password: row.get::<i64, _>("must_change_password") != 0,
        session_id: String::new(),
    })
}

pub async fn build_view(state: &AppState, project: SandboxProject) -> ProjectView {
    let detected = match resolve_project_dir(state, &project).await {
        Ok(dir) => detect_project(&dir),
        Err(e) => DetectedProject {
            kind: if matches!(e, AppError::Forbidden(_)) {
                "Owner Not Administrator"
            } else {
                "Missing Folder"
            }
            .into(),
            mode: project.mode.clone(),
            runtime: project.runtime.clone(),
            command: project.command.clone(),
            public_dir: project.public_dir.clone(),
        },
    };
    let status = state.studio.status(&project.id, &detected.kind);
    let preview_url = format!("/api/studio/projects/{}/preview/", project.id);
    let deploy_url = format!("/app/{}/", project.slug);
    ProjectView {
        project,
        status,
        preview_url,
        deploy_url,
        detected_kind: detected.kind,
        detected_mode: detected.mode,
        detected_command: detected.command,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_slug_validates_and_normalizes() {
        assert_eq!(clean_slug("My Profile Site").unwrap(), "my-profile-site");
        assert_eq!(clean_slug("portfolio_2026").unwrap(), "portfolio-2026");
        assert!(clean_slug("api").is_err());
        assert!(clean_slug("a").is_err());
    }

    #[test]
    fn detect_project_identifies_static_and_vite() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<h1>Hi</h1>").unwrap();
        let d = detect_project(dir.path());
        assert_eq!(d.mode, "static");
        assert_eq!(d.kind, "Static HTML");

        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"^6.0.0"}}"#,
        )
        .unwrap();
        let d2 = detect_project(dir.path());
        assert_eq!(d2.runtime, "nodejs");
        assert!(d2.command.contains("npm run dev"));
    }
}
