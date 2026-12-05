//! HTTP API router.
//!
//! Public endpoints (login/setup/health) are mounted unauthenticated. Every
//! other endpoint passes through the session + CSRF middleware and must check
//! object-level permissions in its handler.

use axum::{http::StatusCode, middleware, response::IntoResponse, routing::get, Router};

use crate::{auth::middleware::require_auth, error::AppError, server, state::AppState};

pub mod app_shortcuts;
pub mod appearance;
pub mod apps;
pub mod auth;
pub mod backup;
pub mod casaos_store;
pub mod desktop;
pub mod docker;
pub mod events;
pub mod files;
pub mod groups;
pub mod host_storage;
pub mod host_terminal;
pub mod jobs;
pub mod logs;
pub mod mail;
pub mod monitor;
pub mod network;
pub mod notifications;
pub mod packages;
pub mod security;
pub mod settings;
pub mod studio;
pub mod system;
pub mod terminal;
pub mod update;
pub mod users;
pub mod webstorage;

/// Build the complete application router (API + embedded frontend).
pub fn router(state: AppState) -> Router {
    router_with(state, Router::new())
}

/// The router with more signed-in routes, behind the same sign-in and app
/// access checks as RAST's own: an app package's API served in the same
/// program (RAST AI's tests mount `/api/ai/*` this way).
pub fn router_with(state: AppState, extra: Router<AppState>) -> Router {
    let protected: Router<AppState> = Router::new()
        .merge(auth::routes())
        .merge(users::routes())
        .merge(settings::routes())
        .merge(logs::routes())
        .merge(jobs::routes())
        .merge(system::protected_routes())
        .merge(update::routes())
        .merge(files::routes())
        .merge(host_storage::routes())
        .merge(groups::routes())
        .merge(appearance::routes())
        .merge(notifications::routes())
        .merge(desktop::routes())
        .merge(apps::routes())
        .merge(app_shortcuts::routes())
        .merge(casaos_store::routes())
        .merge(docker::routes())
        .merge(terminal::routes())
        .merge(host_terminal::routes())
        .merge(monitor::routes())
        .merge(backup::routes())
        .merge(security::routes())
        .merge(network::routes())
        .merge(packages::routes())
        .merge(webstorage::routes())
        .merge(studio::routes())
        .merge(mail::routes().route_layer(middleware::from_fn_with_state(
            state.clone(),
            mail::announce_admin_changes,
        )))
        .merge(extra)
        .route("/api/events", get(events::stream))
        // Package Center apps: their windows, and their APIs (any
        // `/api/<segment>` RAST does not answer itself).
        .route("/api/appfiles", get(crate::apphost::proxy::windows))
        .route(
            "/api/appfiles/{app_id}/{version}/{revision}/{*path}",
            get(crate::apphost::proxy::files),
        )
        .route(
            "/api/{segment}",
            axum::routing::any(crate::apphost::proxy::forward),
        )
        .route(
            "/api/{segment}/{*rest}",
            axum::routing::any(crate::apphost::proxy::forward),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::access::middleware::enforce_app_policy,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    Router::new()
        .merge(public_routes())
        .merge(protected)
        .fallback(server::static_files)
        // Control Panel → Security → Protection: blocked addresses get 403.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::security::autoblock::guard,
        ))
        .with_state(state)
}

fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(system::healthz))
        .route("/api/bootstrap", get(system::bootstrap))
        .route("/api/setup/status", get(auth::setup_status))
        .route("/api/setup", axum::routing::post(auth::setup))
        .route("/api/auth/login", axum::routing::post(auth::login))
        .route("/api/auth/login/2fa", axum::routing::post(auth::login_2fa))
        // Web page windows' files: their pages run in an opaque origin, so
        // their requests carry no session; the address's key is the check.
        .route(
            "/api/appweb/{key}/{*path}",
            get(crate::apphost::proxy::web_files),
        )
        .merge(studio::public_routes())
        .merge(mail::public_routes())
}

/// Shared helper: JSON 501 for features not yet available on this host.
pub fn not_implemented(what: &'static str) -> axum::response::Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        axum::Json(serde_json::json!({
            "error": {"code": "not_implemented", "message": format!("{what} is not implemented")}
        })),
    )
        .into_response()
}

/// Convert an optional query parameter into a bounded usize.
pub fn parse_bounded(value: Option<&str>, default: usize, max: usize) -> usize {
    value
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
        .clamp(1, max)
}

/// Reject paths containing traversal or control characters before any
/// filesystem call. Backend handlers still re-check after resolution.
pub fn validate_logical_path(path: &str) -> Result<(), AppError> {
    if path.contains('\0') || path.contains('\\') {
        return Err(AppError::bad_request("invalid path"));
    }
    for segment in path.split('/') {
        if segment == ".." {
            return Err(AppError::bad_request("path traversal is not allowed"));
        }
        if segment.chars().any(|c| c.is_control()) {
            return Err(AppError::bad_request("invalid path"));
        }
    }
    Ok(())
}
