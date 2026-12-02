//! Mail's API: the account's mailboxes, conversations, sending and drafts;
//! administrators set the domain, sending and receiving and the shared
//! addresses (Control Panel → Mail). Two routes are public: `POST
//! /api/mail/inbound` (the Cloudflare Email Worker signs what it posts,
//! [`crate::mail::inbound`]) and `POST /api/mail/inbound/hook/{key}` (mail
//! services, [`crate::mail::hooks`]).

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, AuthUser, ClientIp},
    db,
    error::{AppError, AppResult},
    mail::{
        self, dkim, dns, fetch, hooks, inbound, outbox,
        send::{self, Compose},
        smtpd,
        store::{self, Search},
        Security, SendMode, Server, Smtp,
    },
    state::AppState,
};

/// Mail windows show these administrator settings (the domain, whether
/// mail can be sent and received), so a change reaches every account.
const SHOWN_TO_EVERYONE: [&str; 4] = [
    "/api/mail/admin/domain",
    "/api/mail/admin/smtp",
    "/api/mail/admin/sending",
    "/api/mail/admin/inbound/secret",
];

/// After an administrator changes something in Control Panel → Mail, tell
/// every Control Panel showing it (`mail.admin`), and every Mail window
/// when it is a setting they show (`mail.changed`).
pub async fn announce_admin_changes(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let changes = !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) && request.uri().path().starts_with("/api/mail/admin/");
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    if changes && response.status().is_success() {
        mail::admin_changed(&state);
        if SHOWN_TO_EVERYONE.contains(&path.as_str()) {
            state.events.publish_scoped(
                "mail.changed",
                crate::events::EventScope::Broadcast,
                json!({ "reason": "settings" }),
            );
        }
    }
    response
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/mail", get(overview))
        .route("/api/mail/threads", get(threads))
        .route("/api/mail/threads/{id}", get(thread))
        .route("/api/mail/messages/action", post(action))
        .route("/api/mail/messages/{id}", get(message))
        .route("/api/mail/messages/{id}/html", get(html))
        .route("/api/mail/messages/{id}/raw", get(raw))
        .route(
            "/api/mail/messages/{id}/attachments/{index}",
            get(attachment),
        )
        .route("/api/mail/messages/{id}/retry", post(retry))
        .route("/api/mail/trash/empty", post(empty))
        .route("/api/mail/send", post(send_message))
        .route("/api/mail/drafts", post(save_draft))
        .route("/api/mail/drafts/{id}", delete(discard_draft))
        .route(
            "/api/mail/uploads",
            post(upload).layer(DefaultBodyLimit::max(mail::MAX_MESSAGE + 64 * 1024)),
        )
        .route("/api/mail/uploads/{token}", delete(drop_upload))
        .route("/api/mail/admin", get(admin_view))
        .route("/api/mail/admin/domain", put(admin_domain))
        .route("/api/mail/admin/smtp", put(admin_smtp))
        .route("/api/mail/admin/smtp/test", post(admin_sending_test))
        .route("/api/mail/admin/sending", put(admin_sending))
        .route("/api/mail/admin/sending/test", post(admin_sending_test))
        .route("/api/mail/admin/queue/{id}/{action}", post(admin_queue))
        .route("/api/mail/admin/dkim", post(admin_dkim))
        .route("/api/mail/admin/dns", get(admin_dns))
        .route("/api/mail/admin/server", put(admin_server))
        .route("/api/mail/admin/server/port", post(admin_port))
        .route("/api/mail/admin/fetch", post(admin_fetch_create))
        .route("/api/mail/admin/fetch/test", post(admin_fetch_test))
        .route(
            "/api/mail/admin/fetch/{id}",
            put(admin_fetch_update).delete(admin_fetch_delete),
        )
        .route("/api/mail/admin/fetch/{id}/check", post(admin_fetch_check))
        .route("/api/mail/admin/hook/key", post(admin_hook_key))
        .route("/api/mail/admin/inbound/secret", post(admin_secret))
        .route("/api/mail/admin/addresses", post(admin_create_address))
        .route(
            "/api/mail/admin/addresses/{id}",
            put(admin_update_address).delete(admin_delete_address),
        )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/mail/inbound",
            post(inbound_post).layer(DefaultBodyLimit::max(mail::MAX_MESSAGE + 64 * 1024)),
        )
        .route(
            "/api/mail/inbound/hook/{key}",
            // Form encodings make the message up to a third larger.
            post(hook_post).layer(DefaultBodyLimit::max(mail::MAX_MESSAGE * 3 / 2)),
        )
}

#[derive(Deserialize)]
struct HookQuery {
    #[serde(default)]
    to: Option<String>,
}

/// POST /api/mail/inbound/hook/{key} — a message from a mail service.
async fn hook_post(
    State(state): State<AppState>,
    Path(key): Path<String>,
    Query(query): Query<HookQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("message/rfc822");
    Ok(Json(
        hooks::receive(&state, &key, content_type, query.to.as_deref(), &body).await?,
    ))
}

// ---------------------------------------------------------------------------
// Receiving
// ---------------------------------------------------------------------------

/// POST /api/mail/inbound — a message from the Cloudflare Email Worker.
async fn inbound_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let header = |name: &str| -> AppResult<String> {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
            .ok_or(AppError::Unauthorized("bad signature"))
    };
    let (from, to, time, signature) = (
        header(inbound::HEADER_FROM)?,
        header(inbound::HEADER_TO)?,
        header(inbound::HEADER_TIME)?,
        header(inbound::HEADER_SIGNATURE)?,
    );
    if body.len() > mail::MAX_MESSAGE {
        return Err(AppError::PayloadTooLarge("message too large"));
    }
    let id = inbound::receive(
        &state,
        inbound::Posted {
            from: &from,
            to: &to,
            time: &time,
            signature: &signature,
            body: &body,
        },
    )
    .await?;
    Ok(Json(json!({ "id": id })))
}

// ---------------------------------------------------------------------------
// Mailboxes and conversations
// ---------------------------------------------------------------------------

/// GET /api/mail — the account's addresses, unread counts and what is set up.
async fn overview(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let domain = mail::domain(&state.db).await;
    if let Some(domain) = &domain {
        mail::ensure_personal(&state.db, user.id, &user.username, domain).await?;
    }
    let addresses = mail::holdings(&state.db, user.id).await?;
    let ids: Vec<i64> = addresses.iter().map(|a| a.id).collect();
    let counts = store::counts(&state.db, user.id, &ids).await?;
    let mut list = Vec::new();
    for address in &addresses {
        list.push(json!({
            "id": address.id,
            "address": address.address,
            "kind": address.kind,
            "name": mail::sender_name(&state.db, address).await,
            "counts": counts.get(address.id.to_string()).cloned().unwrap_or(json!({})),
        }));
    }
    Ok(Json(json!({
        "domain": domain,
        "addresses": list,
        "sending": mail::send_mode(&state.db).await != SendMode::Off,
        "receiving": mail::inbound_secret(&state).await.is_some(),
        "maxMessage": mail::MAX_MESSAGE,
    })))
}

#[derive(Deserialize)]
struct ThreadsQuery {
    /// An address id, or "all".
    #[serde(rename = "box", default)]
    mailbox: Option<String>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    page: Option<i64>,
}

async fn boxes(state: &AppState, user: &AuthUser, mailbox: Option<&str>) -> AppResult<Vec<i64>> {
    let held: Vec<i64> = mail::holdings(&state.db, user.id)
        .await?
        .into_iter()
        .map(|a| a.id)
        .collect();
    match mailbox {
        None | Some("") | Some("all") => Ok(held),
        Some(id) => {
            let id: i64 = id
                .parse()
                .map_err(|_| AppError::bad_request("unknown mailbox"))?;
            if held.contains(&id) {
                Ok(vec![id])
            } else {
                Err(AppError::NotFound("mailbox not found"))
            }
        }
    }
}

fn view_of(folder: Option<&str>) -> AppResult<&'static str> {
    let folder = folder.unwrap_or("inbox");
    store::VIEWS
        .iter()
        .find(|view| **view == folder)
        .copied()
        .ok_or_else(|| AppError::bad_request("unknown folder"))
}

/// GET /api/mail/threads?box=&folder=&q=&page= — one page of conversations.
async fn threads(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<ThreadsQuery>,
) -> AppResult<Json<Value>> {
    let ids = boxes(&state, &user, query.mailbox.as_deref()).await?;
    let view = view_of(query.folder.as_deref())?;
    let search = Search::parse(query.q.as_deref().unwrap_or_default());
    Ok(Json(
        store::threads(
            &state.db,
            user.id,
            &ids,
            view,
            &search,
            query.page.unwrap_or(0),
        )
        .await?,
    ))
}

#[derive(Deserialize)]
struct ThreadQuery {
    #[serde(default)]
    folder: Option<String>,
}

/// GET /api/mail/threads/{id}?folder= — a conversation (now read).
/// Whether a GET came from RAST's own page, a typed address or an API
/// client, not from another site (a link or a window it opened): only those
/// change state such as the read mark. Browsers say so in `Sec-Fetch-Site`.
fn from_rast_itself(headers: &HeaderMap) -> bool {
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        None => true,
        Some(site) => site.eq_ignore_ascii_case("same-origin") || site.eq_ignore_ascii_case("none"),
    }
}

async fn thread(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<ThreadQuery>,
) -> AppResult<Json<Value>> {
    let view = view_of(query.folder.as_deref())?;
    let held = boxes(&state, &user, None).await?;
    let rows = store::thread(&state.db, id, view, user.id, &held).await?;
    let first = rows
        .first()
        .ok_or(AppError::NotFound("conversation not found"))?;
    let unread: Vec<i64> = rows.iter().filter(|r| !r.seen).map(|r| r.id).collect();
    if !unread.is_empty() && from_rast_itself(&headers) {
        sqlx::query(
            "UPDATE mail_messages SET seen = 1 WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&unread).unwrap_or_default())
        .execute(&state.db)
        .await?;
        mail::changed(&state, first.address_id).await;
    }
    let senders: Vec<i64> = rows.iter().filter_map(|r| r.sent_by).collect();
    let names = store::user_names(&state.db, &senders).await;
    let messages: Vec<Value> = rows.iter().map(|r| r.view(user.id, &names)).collect();
    Ok(Json(json!({
        "threadId": id,
        "addressId": first.address_id,
        "subject": first.subject,
        "messages": messages,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionBody {
    #[serde(default)]
    ids: Vec<i64>,
    /// Whole conversations (in the view `folder`).
    #[serde(default)]
    thread_ids: Vec<i64>,
    #[serde(default)]
    folder: Option<String>,
    action: String,
}

/// POST /api/mail/messages/action — read/unread, star, archive, move to the
/// inbox, trash, spam, or (from Trash and Spam) delete for good.
async fn action(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<ActionBody>,
) -> AppResult<Json<Value>> {
    let view = view_of(body.folder.as_deref())?;
    let held = boxes(&state, &user, None).await?;
    let mut rows = Vec::new();
    for id in body.thread_ids.iter().take(500) {
        rows.extend(store::thread(&state.db, *id, view, user.id, &held).await?);
    }
    for id in body.ids.iter().take(500) {
        if let Some(row) = store::row(&state.db, *id).await? {
            rows.push(row);
        }
    }
    rows.retain(|row| held.contains(&row.address_id) && row.visible_to(user.id));
    rows.sort_by_key(|row| row.id);
    rows.dedup_by_key(|row| row.id);
    if rows.is_empty() {
        return Err(AppError::NotFound("message not found"));
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let list = serde_json::to_string(&ids).unwrap_or_default();
    const IN: &str = "id IN (SELECT value FROM json_each(?))";
    let flag = match body.action.as_str() {
        "read" => Some("seen = 1"),
        "unread" => Some("seen = 0"),
        "star" => Some("starred = 1"),
        "unstar" => Some("starred = 0"),
        _ => None,
    };
    match body.action.as_str() {
        _ if flag.is_some() => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE mail_messages SET {} WHERE {IN}",
                flag.unwrap_or_default()
            )))
            .bind(&list)
            .execute(&state.db)
            .await?;
        }
        // Archive: out of the inbox (sent mail and drafts stay where they are).
        "archive" => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE mail_messages SET folder = 'archive' WHERE {IN} AND folder IN ('inbox', 'spam')"
            )))
            .bind(&list)
            .execute(&state.db)
            .await?;
        }
        "inbox" | "notspam" | "restore" => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE mail_messages SET folder = CASE
                   WHEN direction = 'out' AND file = '' THEN 'drafts'
                   WHEN direction = 'out' THEN 'sent'
                   ELSE 'inbox' END
                 WHERE {IN}"
            )))
            .bind(&list)
            .execute(&state.db)
            .await?;
        }
        "trash" => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE mail_messages SET folder = 'trash' WHERE {IN}"
            )))
            .bind(&list)
            .execute(&state.db)
            .await?;
        }
        "spam" => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE mail_messages SET folder = 'spam' WHERE {IN} AND direction = 'in'"
            )))
            .bind(&list)
            .execute(&state.db)
            .await?;
        }
        "delete" => {
            let gone: Vec<i64> = rows
                .iter()
                .filter(|r| r.folder == "trash" || r.folder == "spam")
                .map(|r| r.id)
                .collect();
            if gone.len() != rows.len() {
                return Err(AppError::bad_request(
                    "messages are deleted for good from Trash and Spam only",
                ));
            }
            store::delete_forever(&state, &gone).await?;
        }
        _ => return Err(AppError::bad_request("unknown action")),
    }
    let mut touched: Vec<i64> = rows.iter().map(|r| r.address_id).collect();
    touched.sort_unstable();
    touched.dedup();
    for address in touched {
        mail::changed(&state, address).await;
    }
    Ok(Json(json!({ "changed": ids.len() })))
}

#[derive(Deserialize)]
struct EmptyBody {
    #[serde(rename = "box", default)]
    mailbox: Option<String>,
    #[serde(default)]
    folder: Option<String>,
}

/// POST /api/mail/trash/empty — delete Trash (or Spam) for good.
async fn empty(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<EmptyBody>,
) -> AppResult<Json<Value>> {
    let folder = match body.folder.as_deref() {
        None | Some("trash") => "trash",
        Some("spam") => "spam",
        Some(_) => return Err(AppError::bad_request("only Trash and Spam are emptied")),
    };
    let ids = boxes(&state, &user, body.mailbox.as_deref()).await?;
    let gone: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM mail_messages WHERE folder = ? AND address_id IN (SELECT value FROM json_each(?))",
    )
    .bind(folder)
    .bind(serde_json::to_string(&ids).unwrap_or_default())
    .fetch_all(&state.db)
    .await?;
    let deleted = store::delete_forever(&state, &gone).await?;
    for id in ids {
        mail::changed(&state, id).await;
    }
    Ok(Json(json!({ "deleted": deleted })))
}

// ---------------------------------------------------------------------------
// A message's parts
// ---------------------------------------------------------------------------

/// GET /api/mail/messages/{id} — where a message is (a notification
/// opens its conversation).
async fn message(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    let row = store::held_row(&state.db, user.id, id).await?;
    Ok(Json(json!({
        "id": row.id,
        "threadId": row.thread_id,
        "addressId": row.address_id,
        "folder": row.folder,
    })))
}

#[derive(Deserialize)]
struct HtmlQuery {
    #[serde(default)]
    images: Option<u8>,
}

/// GET /api/mail/messages/{id}/html — the HTML body as a page with no
/// scripts (Mail shows it in a sandboxed frame).
async fn html(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Query(query): Query<HtmlQuery>,
) -> AppResult<Response> {
    let row = store::held_row(&state.db, user.id, id).await?;
    let raw = store::read_raw(&state, &row).await?;
    let images = query.images == Some(1);
    let page = store::html_page(&raw).ok_or(AppError::NotFound("this message has no HTML"))?;
    let remote = store::has_remote_images(&raw);
    let mut response = page.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(policy) = HeaderValue::from_str(&store::html_policy(images)) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "x-rast-remote-images",
        HeaderValue::from_static(if remote { "1" } else { "0" }),
    );
    Ok(response)
}

fn download(name: &str, media_type: &str, bytes: Vec<u8>) -> Response {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_ ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(media_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(value) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{safe}\"; filename*=UTF-8''{encoded}"
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

/// GET /api/mail/messages/{id}/raw — the message as it arrived (.eml).
async fn raw(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = store::held_row(&state.db, user.id, id).await?;
    let raw = store::read_raw(&state, &row).await?;
    Ok(download(
        &format!("message-{id}.eml"),
        "message/rfc822",
        raw,
    ))
}

/// GET /api/mail/messages/{id}/attachments/{index}
async fn attachment(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, index)): Path<(i64, u32)>,
) -> AppResult<Response> {
    let row = store::held_row(&state.db, user.id, id).await?;
    let raw = store::read_raw(&state, &row).await?;
    // The sender's type is left out: as `application/octet-stream` (with
    // `nosniff`) an attachment is only ever a download, never a script,
    // style or page that runs on RAST's origin.
    let (name, _sender_type, bytes) =
        store::attachment(&raw, index).ok_or(AppError::NotFound("attachment not found"))?;
    Ok(download(&name, "application/octet-stream", bytes))
}

/// POST /api/mail/messages/{id}/retry — send a message that failed again.
async fn retry(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    send::retry(&state, &user, id).await?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// POST /api/mail/send
async fn send_message(
    State(state): State<AppState>,
    user: AuthUser,
    ip: ClientIp,
    Json(compose): Json<Compose>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        send::send(&state, &user, &ip.as_string(), &compose).await?,
    ))
}

/// POST /api/mail/drafts — keep the compose window (new or `draftId`).
async fn save_draft(
    State(state): State<AppState>,
    user: AuthUser,
    Json(compose): Json<Compose>,
) -> AppResult<Json<Value>> {
    let id = send::save_draft(&state, &user, &compose).await?;
    Ok(Json(json!({ "id": id })))
}

/// DELETE /api/mail/drafts/{id}
async fn discard_draft(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    send::discard_draft(&state, &user, id).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct UploadQuery {
    name: String,
}

/// POST /api/mail/uploads?name= — a file for the compose window (the body).
async fn upload(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    let upload = send::upload(&state, &user, &query.name, media_type, &body).await?;
    Ok(Json(serde_json::to_value(upload).unwrap_or(Value::Null)))
}

/// DELETE /api/mail/uploads/{token}
async fn drop_upload(
    State(state): State<AppState>,
    user: AuthUser,
    Path(token): Path<String>,
) -> AppResult<Json<Value>> {
    send::drop_upload(&state, user.id, &token).await?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------
// Control Panel → Mail
// ---------------------------------------------------------------------------

/// id, address, kind, account, name, on, account's name, messages.
type AddressRow = (
    i64,
    String,
    String,
    Option<i64>,
    String,
    bool,
    Option<String>,
    i64,
);

async fn admin_json(state: &AppState) -> AppResult<Value> {
    mail::sync_personal(&state.db).await?;
    let domain = mail::domain(&state.db).await;
    let rows: Vec<AddressRow> = sqlx::query_as(
        "SELECT a.id, a.address, a.kind, a.user_id, a.display_name, a.enabled,
                (SELECT username FROM users WHERE id = a.user_id),
                (SELECT COUNT(*) FROM mail_messages WHERE address_id = a.id)
         FROM mail_addresses a ORDER BY a.kind = 'personal', a.address",
    )
    .fetch_all(&state.db)
    .await?;
    let mut addresses = Vec::new();
    for (id, address, kind, user_id, display_name, enabled, username, messages) in rows {
        let members: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT 'user', u.id, u.username FROM mail_address_members m
               JOIN users u ON u.id = m.user_id WHERE m.address_id = ?1
             UNION ALL
             SELECT 'group', g.id, g.name FROM mail_address_members m
               JOIN groups g ON g.id = m.group_id WHERE m.address_id = ?1
             ORDER BY 1 DESC, 3",
        )
        .bind(id)
        .fetch_all(&state.db)
        .await?;
        addresses.push(json!({
            "id": id,
            "address": address,
            "kind": kind,
            "user": user_id.map(|id| json!({ "id": id, "username": username })),
            "displayName": display_name,
            "enabled": enabled,
            "messages": messages,
            "members": members.into_iter().map(|(kind, id, name)| json!({ "kind": kind, "id": id, "name": name })).collect::<Vec<_>>(),
        }));
    }
    let public = state.config.public_url.clone();
    let server = mail::server(&state.db).await;
    let helper = crate::terminal::TerminalClient::default()
        .status()
        .await
        .is_ok();
    Ok(json!({
        "domain": domain,
        "suggestedDomain": mail::suggested_domain(public.as_deref()),
        "sending": {
            "mode": mail::send_mode(&state.db).await.as_str(),
            "queue": outbox::view(&state.db).await?,
        },
        "dkim": dkim::get(&state.db).await.map(|key| json!({
            "selector": key.selector,
            "recordName": key.record_name(),
            "recordValue": key.record_value(),
            "createdAt": key.created_at,
        })),
        "server": {
            "hostname": mail::hostname(&state.db).await,
            "settings": server,
            "status": smtpd::status(state),
            "last": mail::last_via(&state.db, mail::Way::Smtp).await,
            "helper": helper,
            "allowCommands": smtpd::ALLOW_LOW_PORTS,
        },
        "fetch": fetch::list(&state.db).await?,
        "hook": {
            "keySet": hooks::key(state).await.is_some(),
            "last": mail::last_via(&state.db, mail::Way::Hook).await,
            "publicUrl": public.is_some(),
        },
        "smtp": mail::smtp(&state.db).await.map(|s| s.view()),
        "cloudflareSmtp": { "host": Smtp::CLOUDFLARE_HOST, "port": 465, "security": "tls", "username": Smtp::CLOUDFLARE_USER },
        "inbound": {
            "url": public.map(|url| format!("{}/api/mail/inbound", url.trim_end_matches('/'))),
            "secretSet": mail::inbound_secret(state).await.is_some(),
            "last": mail::last_inbound(&state.db).await,
            "worker": inbound::WORKER,
        },
        "addresses": addresses,
    }))
}

/// GET /api/mail/admin
async fn admin_view(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    Ok(Json(admin_json(&state).await?))
}

async fn admin_audit(
    state: &AppState,
    admin: &AuthUser,
    ip: &ClientIp,
    action: &str,
    detail: String,
) {
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(action)
            .actor(admin)
            .ip(ip.as_string())
            .object("mail", "settings")
            .detail(detail),
    )
    .await;
}

#[derive(Deserialize)]
struct DomainBody {
    domain: String,
}

/// PUT /api/mail/admin/domain — every account gets username@domain.
async fn admin_domain(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<DomainBody>,
) -> AppResult<Json<Value>> {
    let domain = mail::set_domain(&state.db, &body.domain).await?;
    admin_audit(&state, &admin.0, &ip, "mail.domain", domain).await;
    Ok(Json(admin_json(&state).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SmtpBody {
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    security: Security,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

/// PUT /api/mail/admin/smtp — where mail leaves (an empty host turns
/// sending to other domains off; an empty password keeps the saved one).
async fn admin_smtp(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<SmtpBody>,
) -> AppResult<Json<Value>> {
    let saved = mail::set_smtp(
        &state,
        Smtp {
            host: body.host,
            port: body.port,
            security: body.security,
            username: body.username,
            password: body.password,
        },
    )
    .await?;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.smtp",
        if saved.host.is_empty() {
            "sending turned off".into()
        } else {
            format!("{}:{}", saved.host, saved.port)
        },
    )
    .await;
    Ok(Json(admin_json(&state).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendingTestBody {
    /// Also send a short message here (from the administrator's address).
    #[serde(default)]
    to: Option<String>,
}

/// POST /api/mail/admin/sending/test — check the way mail leaves: sign in
/// to the SMTP service, or reach other servers on port 25 (and send a test
/// message when `to` is given).
async fn admin_sending_test(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<SendingTestBody>,
) -> AppResult<Json<Value>> {
    let first = match mail::send_mode(&state.db).await {
        SendMode::Off => {
            return Err(AppError::bad_request("choose how mail leaves first"));
        }
        SendMode::Relay => {
            let smtp = mail::smtp(&state.db)
                .await
                .ok_or_else(|| AppError::bad_request("save the SMTP server first"))?;
            send::test_connection(&state, &smtp)
                .await
                .map(|()| "signed in".to_string())
        }
        SendMode::Direct => outbox::probe_port_25(&state).await,
    };
    let checked = match first {
        Ok(detail) => detail,
        Err(error) => return Ok(Json(json!({ "ok": false, "detail": error }))),
    };
    let Some(to) = body.to.filter(|to| !to.trim().is_empty()) else {
        return Ok(Json(json!({ "ok": true, "detail": checked })));
    };
    let to = send::recipient(&to)?;
    let domain = mail::domain(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("set the mail domain first"))?;
    let from = mail::ensure_personal(&state.db, admin.0.id, &admin.0.username, &domain)
        .await?
        .ok_or_else(|| AppError::bad_request("your account has no address on the mail domain"))?;
    let message = lettre::Message::builder()
        .from(
            from.address
                .parse()
                .map_err(|_| AppError::internal("the sending address is not valid"))?,
        )
        .to(to.clone())
        .subject("RAST Mail works")
        .message_id(Some(format!(
            "<{}@{}>",
            uuid::Uuid::new_v4().simple(),
            domain
        )))
        .date_now()
        .body("This message came from RAST Mail: sending is set up.\n".to_string())
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    let raw = dkim::sign(&state, &domain, message.formatted()).await;
    let recipient = to.email.to_string();
    let to_domain = recipient
        .rsplit_once('@')
        .map(|(_, d)| d.to_ascii_lowercase())
        .unwrap_or_default();
    let outcome = outbox::deliver(
        &state,
        &to_domain,
        &from.address,
        std::slice::from_ref(&recipient),
        &raw,
    )
    .await;
    Ok(Json(match outcome {
        Ok(taken) => json!({ "ok": true, "detail": format!("sent to {recipient} ({taken})") }),
        Err(failure) => json!({ "ok": false, "detail": failure.detail }),
    }))
}

#[derive(Deserialize)]
struct SendingBody {
    mode: SendMode,
}

/// PUT /api/mail/admin/sending — how mail to other domains leaves. Sending
/// straight to other servers makes a DKIM key when there is none.
async fn admin_sending(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<SendingBody>,
) -> AppResult<Json<Value>> {
    mail::set_send_mode(&state.db, body.mode).await?;
    if body.mode == SendMode::Direct && dkim::get(&state.db).await.is_none() {
        dkim::generate(&state).await?;
    }
    state.mail.wake_outbox();
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.sending",
        body.mode.as_str().into(),
    )
    .await;
    Ok(Json(admin_json(&state).await?))
}

/// POST /api/mail/admin/queue/{id}/{action} — `now` tries a waiting message
/// now, `cancel` stops trying.
async fn admin_queue(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path((id, action)): Path<(i64, String)>,
) -> AppResult<Json<Value>> {
    outbox::act(&state, id, &action).await?;
    if action == "cancel" {
        admin_audit(
            &state,
            &admin.0,
            &ip,
            "mail.queue.cancel",
            format!("queue row {id}"),
        )
        .await;
    }
    Ok(Json(admin_json(&state).await?))
}

/// POST /api/mail/admin/dkim — a new DKIM key for the domain.
async fn admin_dkim(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    let key = dkim::generate(&state).await?;
    admin_audit(&state, &admin.0, &ip, "mail.dkim", key.record_name()).await;
    Ok(Json(admin_json(&state).await?))
}

/// GET /api/mail/admin/dns — the records the setup needs, checked.
async fn admin_dns(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    Ok(Json(dns::records(&state).await?))
}

/// PUT /api/mail/admin/server — RAST's own mail server (name, port 25).
async fn admin_server(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<Server>,
) -> AppResult<Json<Value>> {
    let saved = mail::set_server(&state.db, body).await?;
    smtpd::restart(&state).await;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.server",
        format!(
            "{} on port {}",
            if saved.receive {
                "receiving"
            } else {
                "not receiving"
            },
            saved.port
        ),
    )
    .await;
    Ok(Json(admin_json(&state).await?))
}

/// POST /api/mail/admin/server/port — let RAST listen on ports below 1024
/// (through the root terminal helper); RAST restarts.
async fn admin_port(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    smtpd::allow_low_ports(admin.0.id, &admin.0.username)
        .await
        .map_err(AppError::bad_request)?;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.port",
        "ports below 1024 allowed".into(),
    )
    .await;
    Ok(Json(json!({ "ok": true, "restarting": true })))
}

/// POST /api/mail/admin/fetch — a mailbox elsewhere to fetch mail from.
async fn admin_fetch_create(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<fetch::Input>,
) -> AppResult<Json<Value>> {
    let label = format!("{}@{}", body.username, body.host);
    fetch::create(&state, admin.0.id, body).await?;
    admin_audit(&state, &admin.0, &ip, "mail.fetch.create", label).await;
    Ok(Json(admin_json(&state).await?))
}

/// PUT /api/mail/admin/fetch/{id}
async fn admin_fetch_update(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<i64>,
    Json(body): Json<fetch::Input>,
) -> AppResult<Json<Value>> {
    let label = format!("{}@{}", body.username, body.host);
    fetch::update(&state, id, body).await?;
    admin_audit(&state, &admin.0, &ip, "mail.fetch.update", label).await;
    Ok(Json(admin_json(&state).await?))
}

/// DELETE /api/mail/admin/fetch/{id}
async fn admin_fetch_delete(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    fetch::delete(&state, id).await?;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.fetch.delete",
        format!("mailbox {id}"),
    )
    .await;
    Ok(Json(admin_json(&state).await?))
}

/// POST /api/mail/admin/fetch/{id}/check — fetch now.
async fn admin_fetch_check(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    Ok(Json(fetch::check_now(&state, id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchTestBody {
    #[serde(flatten)]
    input: fetch::Input,
    /// The saved account whose password an empty one stands for.
    #[serde(default)]
    id: Option<i64>,
}

/// POST /api/mail/admin/fetch/test — sign in without saving.
async fn admin_fetch_test(
    State(state): State<AppState>,
    _admin: AdminUser,
    Json(body): Json<FetchTestBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(match fetch::test(&state, body.input, body.id).await {
        Ok(detail) => json!({ "ok": true, "detail": detail }),
        Err(detail) => json!({ "ok": false, "detail": detail }),
    }))
}

/// POST /api/mail/admin/hook/key — a new webhook key (its URL is shown
/// once; the old one stops working).
async fn admin_hook_key(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    let key = hooks::new_key(&state).await?;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.hook_key",
        "new webhook key".into(),
    )
    .await;
    Ok(Json(json!({
        "key": key,
        "url": hooks::url(state.config.public_url.as_deref(), &key),
    })))
}

/// POST /api/mail/admin/inbound/secret — a new secret for the Worker
/// (shown once; the old one stops working).
async fn admin_secret(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    let secret = mail::new_inbound_secret(&state).await?;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.inbound_secret",
        "new secret".into(),
    )
    .await;
    Ok(Json(json!({ "secret": secret })))
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct Member {
    kind: MemberKind,
    id: i64,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum MemberKind {
    User,
    Group,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddressBody {
    #[serde(default)]
    local_part: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    members: Option<Vec<Member>>,
}

async fn set_members(state: &AppState, address_id: i64, members: &[Member]) -> AppResult<()> {
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM mail_address_members WHERE address_id = ?")
        .bind(address_id)
        .execute(&mut *tx)
        .await?;
    let now = db::now_ms();
    for member in members.iter().take(500) {
        let exists: Option<i64> = match member.kind {
            MemberKind::User => sqlx::query_scalar("SELECT id FROM users WHERE id = ?"),
            MemberKind::Group => sqlx::query_scalar("SELECT id FROM groups WHERE id = ?"),
        }
        .bind(member.id)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            return Err(AppError::bad_request(
                "an account or group in the list is gone",
            ));
        }
        let (user, group) = match member.kind {
            MemberKind::User => (Some(member.id), None),
            MemberKind::Group => (None, Some(member.id)),
        };
        sqlx::query(
            "INSERT INTO mail_address_members (address_id, user_id, group_id, added_at)
             VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
        )
        .bind(address_id)
        .bind(user)
        .bind(group)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn display_name(name: Option<String>) -> AppResult<String> {
    let name: String = name.unwrap_or_default().trim().to_string();
    if name.chars().count() > 80 || name.chars().any(|c| c.is_control() || c == '<' || c == '>') {
        return Err(AppError::bad_request(
            "the name may be 80 characters, without < or >",
        ));
    }
    Ok(name)
}

/// POST /api/mail/admin/addresses — a shared address (`dev@domain`).
async fn admin_create_address(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<AddressBody>,
) -> AppResult<Json<Value>> {
    let domain = mail::domain(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("set the mail domain first"))?;
    let local = body.local_part.trim().to_ascii_lowercase();
    if !mail::valid_local_part(&local) {
        return Err(AppError::bad_request(
            "use letters, digits, dots, dashes and underscores before @",
        ));
    }
    let taken: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
        .bind(&local)
        .fetch_optional(&state.db)
        .await?;
    if taken.is_some() {
        return Err(AppError::conflict(format!(
            "{local}@{domain} belongs to the account {local}"
        )));
    }
    let name = display_name(body.display_name)?;
    let now = db::now_ms();
    let inserted = sqlx::query(
        "INSERT INTO mail_addresses
           (address, local_part, domain, kind, user_id, display_name, enabled, created_at, updated_at)
         VALUES (?, ?, ?, 'shared', NULL, ?, 1, ?, ?)",
    )
    .bind(format!("{local}@{domain}"))
    .bind(&local)
    .bind(&domain)
    .bind(&name)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await;
    let id = match inserted {
        Ok(done) => done.last_insert_rowid(),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AppError::conflict(format!(
                "{local}@{domain} already exists"
            )))
        }
        Err(e) => return Err(e.into()),
    };
    set_members(&state, id, body.members.as_deref().unwrap_or_default()).await?;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.address.create",
        format!("{local}@{domain}"),
    )
    .await;
    mail::changed(&state, id).await;
    Ok(Json(admin_json(&state).await?))
}

/// PUT /api/mail/admin/addresses/{id} — name, on/off and (shared) holders.
async fn admin_update_address(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<i64>,
    Json(body): Json<AddressBody>,
) -> AppResult<Json<Value>> {
    let address = mail::address(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("address not found"))?;
    // Everyone who held it hears about it, also those it is taken from.
    let before = mail::holders(&state.db, id).await.unwrap_or_default();
    if body.display_name.is_some() {
        let name = display_name(body.display_name)?;
        sqlx::query("UPDATE mail_addresses SET display_name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(db::now_ms())
            .bind(id)
            .execute(&state.db)
            .await?;
    }
    if let Some(enabled) = body.enabled {
        sqlx::query("UPDATE mail_addresses SET enabled = ?, updated_at = ? WHERE id = ?")
            .bind(enabled)
            .bind(db::now_ms())
            .bind(id)
            .execute(&state.db)
            .await?;
    }
    if let Some(members) = &body.members {
        if !address.is_shared() {
            return Err(AppError::bad_request(
                "a personal address belongs to its account",
            ));
        }
        set_members(&state, id, members).await?;
    }
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.address.update",
        address.address.clone(),
    )
    .await;
    let mut users = before;
    users.extend(mail::holders(&state.db, id).await.unwrap_or_default());
    users.sort_unstable();
    users.dedup();
    if !users.is_empty() {
        state.events.publish_scoped(
            "mail.changed",
            crate::events::EventScope::Users(users),
            json!({ "addressId": id }),
        );
    }
    Ok(Json(admin_json(&state).await?))
}

/// DELETE /api/mail/admin/addresses/{id} — a shared address (or one whose
/// account is gone) and all its mail.
async fn admin_delete_address(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    let address = mail::address(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("address not found"))?;
    if !address.is_shared() && address.user_id.is_some() {
        return Err(AppError::bad_request(
            "an account's own address can be turned off; it goes when the account goes",
        ));
    }
    let holders = mail::holders(&state.db, id).await.unwrap_or_default();
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM mail_messages WHERE address_id = ?")
        .bind(id)
        .fetch_all(&state.db)
        .await?;
    store::delete_forever(&state, &ids).await?;
    sqlx::query("DELETE FROM mail_addresses WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?;
    let _ = tokio::fs::remove_dir_all(mail::root(&state).join(id.to_string())).await;
    admin_audit(
        &state,
        &admin.0,
        &ip,
        "mail.address.delete",
        format!("{} ({} messages)", address.address, ids.len()),
    )
    .await;
    if !holders.is_empty() {
        state.events.publish_scoped(
            "mail.changed",
            crate::events::EventScope::Users(holders),
            json!({ "addressId": id }),
        );
    }
    Ok(Json(admin_json(&state).await?))
}
