//! Server-sent events stream: authenticated, authorization-filtered and
//! gap-signalling.
//!
//! One connection per browser tab. The stream starts with a `hello` snapshot
//! (sequence cursor + identity) so the client can detect gaps, sends `ping`
//! heartbeats for staleness detection, and polls the session every 20 seconds so
//! revocation, expiry or deactivation closes open connections promptly. When
//! the broadcast receiver lags it emits `resync` instead of silently dropping
//! events; the client then refetches authorized snapshots.
//!
//! Frame ids are the process-wide sequence numbers. Events the account may
//! not see are skipped, so ids are *not* contiguous per connection and a new
//! process starts again from 1: clients must treat `hello` as a fresh cursor
//! and rely on `resync` frames (never id jumps) to detect missed events.
//! When the server shuts down every stream ends, so restarts are not held
//! open by connected browsers; clients reconnect and resynchronise.

use std::convert::Infallible;
use std::time::Duration;

use axum::{
    extract::{Extension, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures::StreamExt;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::{
    access,
    auth::{self, session, window::WindowScope, AuthUser},
    db,
    state::AppState,
};

const PING_INTERVAL: Duration = Duration::from_secs(15);
const SESSION_CHECK_INTERVAL: Duration = Duration::from_secs(20);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

struct StreamState {
    rx: tokio::sync::broadcast::Receiver<crate::events::Event>,
    /// An event that arrived after a sequence gap: the `resync` frame goes out
    /// first, then this event is still delivered (it is newer than the gap).
    pending: Option<crate::events::Event>,
    shutdown: tokio::sync::watch::Receiver<bool>,
    user: AuthUser,
    role: String,
    db: sqlx::SqlitePool,
    token: String,
    session_id: String,
    ttl_hours: i64,
    last_seq: u64,
    ping: tokio::time::Interval,
    session_check: tokio::time::Interval,
    /// `session.revoked` went out: the stream ends (the browser reconnects
    /// with whatever session and rights it has now).
    ended: bool,
    /// An app window's session (host API 8): only that app's events, and
    /// the session's binding is checked with the session.
    window: Option<WindowScope>,
    state: AppState,
}

/// Events after which the session is checked at once rather than at the
/// next interval: the account, its rights or its sessions changed.
const RECHECK_KINDS: &[&str] = &["session.changed", "user.changed", "access.changed"];

/// GET /api/events
pub async fn stream(
    State(state): State<AppState>,
    user: AuthUser,
    window: Option<Extension<WindowScope>>,
    headers: HeaderMap,
) -> Sse<impl futures::Stream<Item = Result<Event, Infallible>>> {
    let window = window.map(|Extension(scope)| scope);
    let token = auth::cookie_value(&headers, session::SESSION_COOKIE).unwrap_or_default();
    let role = user.role.as_str().to_string();
    // Read the cursor *before* subscribing: an event published in between is
    // then seen as a gap (-> `resync`) instead of being silently skipped as
    // "already seen".
    let hello_seq = state.events.sequence();
    let rx = state.events.subscribe();

    let monitor_allowed = access::event_allowed(&state.db, &user, "monitor", &json!({})).await
        && window.as_ref().is_none_or(|scope| scope.app == "monitor");
    let initial = {
        let snapshot = state.monitor.latest().unwrap_or_else(
            || json!({"ts": db::now_ms(), "unavailable": true, "reason": "no sample yet"}),
        );
        let hello = Event::default()
            .event("hello")
            .id(hello_seq.to_string())
            .data(
                json!({
                    "seq": hello_seq,
                    "ts": db::now_ms(),
                    "userId": user.id,
                    "admin": user.is_admin(),
                    "sessionId": user.session_id,
                    "version": crate::VERSION,
                })
                .to_string(),
            );
        // Container inventory is limited to administrators and accounts that
        // may use Applications (audit finding F8).
        let can_see_containers = crate::api::monitor::can_see_containers(&state, &user).await;
        let monitor = Event::default()
            .event("monitor")
            .id(hello_seq.to_string())
            .data(crate::monitor::redact_for(can_see_containers, &snapshot).to_string());
        if monitor_allowed {
            futures::stream::iter(vec![Ok::<Event, Infallible>(hello), Ok(monitor)])
        } else {
            futures::stream::iter(vec![Ok::<Event, Infallible>(hello)])
        }
    };

    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut session_check = tokio::time::interval(SESSION_CHECK_INTERVAL);
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first tick fires immediately; consume it so the first heartbeat and
    // revalidation happen after a full interval.
    ping.tick().await;
    session_check.tick().await;

    let session_id = user.session_id.clone();
    let state_data = StreamState {
        rx,
        pending: None,
        shutdown: state.events.shutdown_receiver(),
        user,
        role,
        db: state.db.clone(),
        token,
        session_id,
        ttl_hours: state.config.session_ttl_hours,
        last_seq: hello_seq,
        ping,
        session_check,
        ended: false,
        window,
        state: state.clone(),
    };

    let live = futures::stream::unfold(state_data, move |mut st| {
        async move {
            if st.ended
                || st.shutdown.has_changed().unwrap_or(true)
                || *st.shutdown.borrow_and_update()
            {
                return None;
            }
            loop {
                if let Some(event) = st.pending.take() {
                    if let Some(frame) =
                        deliverable(&st.db, &st.user, st.window.as_ref(), event).await
                    {
                        return Some((Ok(frame), st));
                    }
                    continue;
                }
                tokio::select! {
                    biased;
                    _ = st.shutdown.changed() => {
                        // The flag only ever flips to `true` (or its sender is
                        // gone with the process), so any change means stop.
                        // Server is stopping: end the stream so the process can
                        // exit promptly; the browser reconnects and resyncs.
                        return None;
                    }
                    received = st.rx.recv() => {
                        match received {
                            Ok(event) => {
                                if event.seq <= st.last_seq {
                                    continue; // duplicate / already seen
                                }
                                let gap = event.seq > st.last_seq + 1;
                                st.last_seq = event.seq;
                                if gap {
                                    // Events were lost (slow consumer): ask the client
                                    // to refetch snapshots, then still deliver this one.
                                    let resync = Event::default()
                                        .event("resync")
                                        .data(json!({"reason": "gap", "seq": event.seq}).to_string());
                                    st.pending = Some(event);
                                    return Some((Ok(resync), st));
                                }
                                // The account, its rights or its sessions
                                // changed: check the session now.
                                if RECHECK_KINDS.contains(&event.kind.as_str())
                                    && event.scope.allows(st.user.id, st.user.is_admin())
                                {
                                    if let SessionState::Revoked(reason) = check_session(&st).await {
                                        let sse = Event::default()
                                            .event("session.revoked")
                                            .data(json!({"reason": reason}).to_string());
                                        st.ended = true;
                                        return Some((Ok(sse), st));
                                    }
                                }
                                if let Some(frame) = deliverable(&st.db, &st.user, st.window.as_ref(), event).await {
                                    return Some((Ok(frame), st));
                                }
                            }
                            Err(RecvError::Lagged(skipped)) => {
                                let resync = Event::default()
                                    .event("resync")
                                    .data(json!({"reason": "lag", "skipped": skipped}).to_string());
                                return Some((Ok(resync), st));
                            }
                            Err(RecvError::Closed) => return None,
                        }
                    }
                    _ = st.ping.tick() => {
                        let sse = Event::default()
                            .event("ping")
                            .id(st.last_seq.to_string())
                            .data(json!({"ts": db::now_ms(), "seq": st.last_seq}).to_string());
                        return Some((Ok(sse), st));
                    }
                    _ = st.session_check.tick() => {
                        let valid = check_session(&st).await;
                        match valid {
                            SessionState::Valid => continue,
                            SessionState::Revoked(reason) => {
                                let sse = Event::default()
                                    .event("session.revoked")
                                    .data(json!({"reason": reason}).to_string());
                                st.ended = true;
                                return Some((Ok(sse), st));
                            }
                        }
                    }
                }
            }
        }
    });
    Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(KEEPALIVE_INTERVAL)
            .text("keep-alive"),
    )
}

/// Authorize one event for this stream and render it, or `None` when the
/// account may not receive it.
async fn deliverable(
    db: &sqlx::SqlitePool,
    user: &AuthUser,
    window: Option<&WindowScope>,
    event: crate::events::Event,
) -> Option<Event> {
    // An app window's session hears its own app's events and nothing else
    // of the account's.
    if let Some(scope) = window {
        if access::event_app(&event.kind, &event.data) != Some(scope.app.as_str()) {
            return None;
        }
    }
    let in_scope = match event.scope.share_id() {
        // Shared-folder events reach whoever may read the folder *now*
        // (administrators included), decided by the same cached,
        // generation-aware evaluator that guards the File Station API.
        Some(share_id) => access::folder_access_by_id(db, user, share_id)
            .await
            .map(|access| access.allowed())
            .unwrap_or(false),
        None => event.scope.allows(user.id, user.is_admin()),
    };
    if !in_scope {
        return None;
    }
    // Application policy: only deliver events for apps the account may
    // currently use (cached, generation-aware).
    if !access::event_allowed(db, user, &event.kind, &event.data).await {
        return None;
    }
    // Monitor samples are published once for everyone; redact the container
    // inventory per connection with the account's *current* Applications
    // access (cached, generation-aware), so a revocation applies to the very
    // next sample without reconnecting.
    let payload = if event.kind == "monitor" {
        let can_see = user.is_admin()
            || access::app_access(db, user, "applications")
                .await
                .map(|access| access.allowed)
                .unwrap_or(false);
        crate::monitor::redact_for(can_see, &event.data)
    } else {
        event.data
    };
    Some(
        Event::default()
            .event(event.kind)
            .id(event.seq.to_string())
            .data(serde_json::to_string(&payload).unwrap_or_else(|_| "null".into())),
    )
}

enum SessionState {
    Valid,
    Revoked(&'static str),
}

async fn check_session(st: &StreamState) -> SessionState {
    let record = match session::validate(&st.db, &st.token, st.ttl_hours).await {
        Ok(Some(record)) => record,
        Ok(None) => return SessionState::Revoked("session expired"),
        Err(error) => {
            tracing::warn!(error = %error, "session revalidation failed; keeping stream");
            return SessionState::Valid;
        }
    };
    if record.session_id != st.session_id {
        return SessionState::Revoked("session replaced");
    }
    let row = sqlx::query_as::<_, (bool, String)>("SELECT active, role FROM users WHERE id = ?")
        .bind(st.user.id)
        .fetch_optional(&st.db)
        .await;
    match row {
        Ok(Some((active, role))) => {
            if !active {
                SessionState::Revoked("account disabled")
            } else if role != st.role {
                SessionState::Revoked("permissions changed")
            } else if let Some(scope) = &st.window {
                match auth::window::still_open(&st.state, &st.user, scope).await {
                    Ok(Ok(())) => SessionState::Valid,
                    Ok(Err(reason)) => {
                        let _ = session::revoke(&st.db, &st.session_id).await;
                        SessionState::Revoked(reason)
                    }
                    Err(_) => SessionState::Valid,
                }
            } else {
                SessionState::Valid
            }
        }
        Ok(None) => SessionState::Revoked("account removed"),
        Err(_) => SessionState::Valid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_interval_is_bounded() {
        // Heartbeats must be frequent enough for clients to detect staleness but
        // not so frequent that an idle stream costs measurable CPU.
        assert!(PING_INTERVAL.as_secs() >= 10 && PING_INTERVAL.as_secs() <= 30);
        assert!(SESSION_CHECK_INTERVAL.as_secs() >= 10);
    }
}
