//! Scoped sessions for an app's window on the server (host API 8).
//!
//! RAST AI shows RAST's own app windows to its agents in a headless browser
//! on the server, signed in with a *window session*. Such a session is not
//! the account's session:
//!
//! - **Bound at creation** to one window app ([`WINDOW_APPS`]), the calling
//!   app and the account's role, and only when the account allowed that
//!   calling app to open that app's windows ([`consented`]). The
//!   [`SENSITIVE_APPS`] never get one.
//! - **Scoped on every request** ([`allows`]): that app's routes and the few
//!   reads its window frame needs; every other route answers 403. The event
//!   stream carries only that app's events.
//! - **Checked on every request** ([`still_open`]): the consent, the role,
//!   the account's access to the app and the calling app; when one of them
//!   changed, the session ends.
//! - **12 hours** from its start, never extended
//!   (`session::WINDOW_SESSION_HOURS`), and only from this server.

use axum::http::Method;
use sqlx::SqlitePool;

use crate::{access, auth::AuthUser, error::AppResult, state::AppState};

/// Apps whose windows may be opened with a window session.
pub const WINDOW_APPS: &[&str] = &["files", "mail", "monitor", "logs"];

/// Apps that never get a window session, whatever is asked: administration,
/// root shells, running code, backups and restores, installing software,
/// containers.
pub const SENSITIVE_APPS: &[&str] = &[
    "controlpanel",
    "terminal",
    "studio",
    "backup",
    "packages",
    "applications",
];

/// What a window session is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowScope {
    /// The app whose window it is (one of [`WINDOW_APPS`]).
    pub app: String,
    /// The app that opened it (RAST AI is `agent`).
    pub caller: String,
    /// The account's role when it was opened.
    pub role: String,
}

/// Why `app` gets no window session, if it gets none.
pub fn refusal(app: &str) -> Option<String> {
    if SENSITIVE_APPS.contains(&app) {
        Some(format!(
            "{} windows never open with a window session",
            access::app_label(app)
        ))
    } else if !WINDOW_APPS.contains(&app) {
        Some(
            "only File Station, Mail, Resource Monitor and Activity Logs windows open with a window session"
                .into(),
        )
    } else {
        None
    }
}

fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a window session of `app` may make this request.
pub fn allows(app: &str, method: &Method, path: &str) -> bool {
    let read = *method == Method::GET || *method == Method::HEAD;
    // What the window frame itself reads: who is signed in (with the CSRF
    // token), its events, the look, and the package app list.
    if read
        && (path == "/api/auth/me"
            || path == "/api/events"
            || path == "/api/appfiles"
            || path == "/api/appearance"
            || under(path, "/api/appearance/wallpapers"))
    {
        return true;
    }
    match app {
        "files" => under(path, "/api/files"),
        // Mail's own routes; its administration is Control Panel's.
        "mail" => under(path, "/api/mail") && !under(path, "/api/mail/admin"),
        "monitor" => read && (under(path, "/api/monitor") || path == "/api/system/components"),
        "logs" => read && under(path, "/api/logs"),
        _ => false,
    }
}

/// Whether the account allowed `caller` to open `app` windows as it.
pub async fn consented(
    pool: &SqlitePool,
    user_id: i64,
    caller: &str,
    app: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM window_consents WHERE user_id = ? AND caller = ? AND app_id = ?",
    )
    .bind(user_id)
    .bind(caller)
    .bind(app)
    .fetch_optional(pool)
    .await?
    .is_some())
}

/// Whether a window session bound to `scope` may still be used by `user`
/// (an active account, loaded for this request): `Err` names what changed.
pub async fn still_open(
    state: &AppState,
    user: &AuthUser,
    scope: &WindowScope,
) -> AppResult<Result<(), &'static str>> {
    if refusal(&scope.app).is_some() {
        return Ok(Err("this app's windows take no window session"));
    }
    if user.role.as_str() != scope.role {
        return Ok(Err("the account's role changed"));
    }
    if !consented(&state.db, user.id, &scope.caller, &scope.app).await? {
        return Ok(Err("the account withdrew its consent"));
    }
    if !access::app_access(&state.db, user, &scope.app)
        .await?
        .allowed
    {
        return Ok(Err("the account may no longer open this app"));
    }
    match state.apps.get(&scope.caller) {
        Some(caller) if crate::apphost::proxy::may_open(state, user, &caller).await? => Ok(Ok(())),
        _ => Ok(Err(
            "the app that opened the window is gone or closed to the account",
        )),
    }
}

/// End the window sessions an account's consent covered.
pub async fn end_sessions(
    pool: &SqlitePool,
    user_id: i64,
    caller: &str,
    app: &str,
) -> AppResult<u64> {
    Ok(sqlx::query(
        "UPDATE sessions SET revoked_at = ?
         WHERE user_id = ? AND window_caller = ? AND window_app = ? AND revoked_at IS NULL",
    )
    .bind(crate::db::now_ms())
    .bind(user_id)
    .bind(caller)
    .bind(app)
    .execute(pool)
    .await?
    .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_apps_never_get_a_window_session() {
        for app in SENSITIVE_APPS {
            assert!(refusal(app).is_some(), "{app}");
            assert!(!WINDOW_APPS.contains(app), "{app}");
        }
        for app in WINDOW_APPS {
            assert!(refusal(app).is_none(), "{app}");
        }
        assert!(refusal("agent").is_some());
        assert!(refusal("some-package-app").is_some());
    }

    #[test]
    fn a_window_reaches_its_own_app_only() {
        let get = Method::GET;
        let post = Method::POST;
        assert!(allows("files", &get, "/api/files"));
        assert!(allows("files", &post, "/api/files/mkdir"));
        assert!(!allows("files", &get, "/api/mail/threads"));
        assert!(!allows("files", &get, "/api/filesx"));
        assert!(allows("mail", &post, "/api/mail/send"));
        assert!(!allows("mail", &get, "/api/mail/admin"));
        assert!(!allows("mail", &post, "/api/mail/admin/dkim"));
        assert!(allows("monitor", &get, "/api/system/components"));
        assert!(!allows("monitor", &get, "/api/system/update"));
        assert!(!allows("monitor", &get, "/api/system/info"));
        assert!(!allows("logs", &post, "/api/logs"));
        for app in WINDOW_APPS {
            assert!(allows(app, &get, "/api/auth/me"));
            assert!(allows(app, &get, "/api/events"));
            assert!(!allows(app, &post, "/api/auth/me"));
            assert!(!allows(app, &post, "/api/appearance"));
            for path in [
                "/api/users",
                "/api/users/1",
                "/api/auth/password",
                "/api/auth/2fa",
                "/api/auth/2fa/disable",
                "/api/auth/sessions",
                "/api/auth/sessions/x",
                "/api/auth/window-consents",
                "/api/auth/logout",
                "/api/terminal",
                "/api/terminal/sessions",
                "/api/system/update",
                "/api/system/update/install",
                "/api/packages",
                "/api/packages/install",
                "/api/settings",
                "/api/security/policy",
                "/api/studio/projects",
                "/api/some-package-app/x",
            ] {
                assert!(!allows(app, &get, path), "{app} GET {path}");
                assert!(!allows(app, &post, path), "{app} POST {path}");
            }
        }
    }
}
