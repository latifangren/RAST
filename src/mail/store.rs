//! Messages: reading raw MIME, keeping it (a file plus a row), conversations
//! and search.

use std::{borrow::Cow, path::PathBuf};

use base64::Engine;
use mail_parser::{MessageParser, MimeHeaders};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, QueryBuilder, Sqlite, SqlitePool};

use crate::{
    db,
    error::{AppError, AppResult},
    state::AppState,
};

/// Text kept for search and for showing a plain message (Gmail clips too).
pub const MAX_TEXT: usize = 64 * 1024;
const SNIPPET: usize = 180;
/// Inline pictures an HTML message shows, at most (bytes, together).
const MAX_INLINE: usize = 12 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    #[serde(default)]
    pub name: String,
    pub address: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    pub index: u32,
    pub name: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub size: u64,
    /// A picture the HTML body shows (not listed as an attachment).
    #[serde(default)]
    pub inline: bool,
}

/// What a raw message says.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub message_id: String,
    pub in_reply_to: String,
    pub refs: String,
    pub from: Person,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub reply_to: String,
    pub subject: String,
    /// Milliseconds; 0 when the message has no date.
    pub date: i64,
    pub text: String,
    pub has_html: bool,
    pub attachments: Vec<AttachmentInfo>,
    /// The receiving side's DMARC verdict: "pass", "fail" or "".
    pub auth: String,
}

fn people(address: Option<&mail_parser::Address<'_>>) -> Vec<Person> {
    address
        .map(|list| {
            list.iter()
                .filter_map(|addr| {
                    let address = addr.address()?.trim().to_string();
                    (!address.is_empty()).then(|| Person {
                        name: addr.name().unwrap_or_default().trim().to_string(),
                        address,
                    })
                })
                .take(200)
                .collect()
        })
        .unwrap_or_default()
}

fn ids(value: &mail_parser::HeaderValue<'_>) -> Vec<String> {
    match value {
        mail_parser::HeaderValue::Text(id) => vec![id.to_string()],
        mail_parser::HeaderValue::TextList(list) => list.iter().map(|id| id.to_string()).collect(),
        _ => Vec::new(),
    }
}

/// Keep the end of a list of message ids (References can be long).
fn id_list(list: Vec<String>, keep: usize) -> String {
    let skip = list.len().saturating_sub(keep);
    list.into_iter()
        .skip(skip)
        .map(|id| clean_id(&id))
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A message id without its angle brackets.
pub fn clean_id(id: &str) -> String {
    id.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .take(250)
        .collect()
}

pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

pub fn snippet(text: &str) -> String {
    let mut out = String::new();
    // Quoted lines of earlier messages add little to a one-line preview.
    let words = text
        .lines()
        .take_while(|line| {
            let line = line.trim();
            !(line.ends_with("wrote:") || line.starts_with("---------- Forwarded message"))
        })
        .filter(|line| !line.trim_start().starts_with('>'))
        .flat_map(str::split_whitespace);
    for word in words {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= SNIPPET {
            break;
        }
    }
    out.chars().take(SNIPPET).collect()
}

/// The value of the topmost `name` header: the newest one, added by the
/// last receiving server. (`Message::header_raw` gives the bottom-most,
/// which the sender can write.)
fn topmost_header<'a>(message: &'a mail_parser::Message<'a>, name: &str) -> Option<&'a str> {
    message
        .headers_raw()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// The DMARC verdict of the newest Authentication-Results header (the one
/// the last receiving server added): "pass", "fail" or "".
pub fn top_auth_verdict(raw: &[u8]) -> String {
    let Some(message) = MessageParser::default().parse_headers(raw) else {
        return String::new();
    };
    let Some(value) = topmost_header(&message, "Authentication-Results") else {
        return String::new();
    };
    let value = value.to_ascii_lowercase();
    if value.contains("dmarc=fail") {
        "fail".into()
    } else if value.contains("dmarc=pass") {
        "pass".into()
    } else {
        String::new()
    }
}

/// Elements that start a new line when an HTML message is read as text.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "blockquote",
    "div",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "ol",
    "section",
    "table",
    "tr",
    "ul",
];

/// An HTML body as plain text, a line per block.
pub fn html_text(html: &str) -> String {
    let mut marked = String::with_capacity(html.len() + 256);
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        marked.push_str(&rest[..at]);
        let tag = &rest[at + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        // A list item starts a line; other blocks end one.
        if name == "li" {
            if !closing {
                marked.push_str("<br>• ");
            }
        } else if closing && BLOCKS.contains(&name.as_str()) {
            marked.push_str("<br>");
        }
        marked.push('<');
        rest = tag;
    }
    marked.push_str(rest);
    let text = mail_parser::decoders::html::html_to_text(&marked);
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            blank += 1;
            if blank > 1 || out.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// The subject a conversation goes by: without Re:, Fwd: and friends.
pub fn subject_key(subject: &str) -> String {
    let mut rest = subject.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        let stripped = ["re:", "fw:", "fwd:", "aw:", "sv:", "vs:", "wg:", "tr:"]
            .iter()
            .find(|prefix| lower.starts_with(**prefix))
            .map(|prefix| &rest[prefix.len()..]);
        match stripped {
            Some(next) => rest = next.trim_start(),
            None => break,
        }
    }
    rest.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether a subject says it answers or passes on another message.
pub fn is_reply_subject(subject: &str) -> bool {
    subject_key(subject)
        != subject
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
}

pub fn parse(raw: &[u8]) -> Parsed {
    let Some(message) = MessageParser::default().parse(raw) else {
        return Parsed {
            text: cut(&String::from_utf8_lossy(raw), MAX_TEXT),
            ..Parsed::default()
        };
    };
    let from = people(message.from())
        .into_iter()
        .next()
        .unwrap_or_default();
    let has_html = message
        .html_part(0)
        .is_some_and(|part| part.is_content_type("text", "html"));
    let has_text = message
        .text_part(0)
        .is_some_and(|part| part.is_content_type("text", "plain"));
    let text = if has_text || !has_html {
        message.body_text(0).map(|text| text.into_owned())
    } else {
        message.body_html(0).map(|html| html_text(&html))
    }
    .map(|text| cut(&text, MAX_TEXT))
    .unwrap_or_default();
    let mut attachments = Vec::new();
    for (index, part) in message.attachments().enumerate() {
        let media_type = part
            .content_type()
            .map(|ct| {
                format!(
                    "{}/{}",
                    ct.ctype().to_ascii_lowercase(),
                    ct.subtype().unwrap_or("octet-stream").to_ascii_lowercase()
                )
            })
            .unwrap_or_else(|| "application/octet-stream".into());
        let disposition = part
            .content_disposition()
            .map(|cd| cd.ctype().to_ascii_lowercase());
        let inline = has_html
            && part.content_id().is_some()
            && disposition.as_deref() != Some("attachment")
            && media_type.starts_with("image/");
        let name = part
            .attachment_name()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| {
                if part.is_message() {
                    "message.eml".into()
                } else {
                    format!("attachment-{}", index + 1)
                }
            });
        attachments.push(AttachmentInfo {
            index: index as u32,
            name: name.chars().take(200).collect(),
            media_type,
            size: part.contents().len() as u64,
            inline,
        });
    }
    let auth = topmost_header(&message, "Authentication-Results")
        .filter(|value| value.contains("mx.cloudflare.net"))
        .map(|value| {
            let value = value.to_ascii_lowercase();
            if value.contains("dmarc=fail") {
                "fail"
            } else if value.contains("dmarc=pass") {
                "pass"
            } else {
                ""
            }
        })
        .unwrap_or_default()
        .to_string();
    Parsed {
        message_id: message.message_id().map(clean_id).unwrap_or_default(),
        in_reply_to: id_list(ids(message.in_reply_to()), 5),
        refs: id_list(ids(message.references()), 20),
        from,
        to: people(message.to()),
        cc: people(message.cc()),
        reply_to: people(message.reply_to())
            .into_iter()
            .next()
            .map(|p| p.address)
            .unwrap_or_default(),
        subject: message
            .subject()
            .unwrap_or_default()
            .trim()
            .chars()
            .take(998)
            .collect(),
        date: message
            .date()
            .map(|date| date.to_timestamp().saturating_mul(1000))
            .unwrap_or(0),
        text,
        has_html,
        attachments,
        auth,
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, FromRow)]
pub struct Row {
    pub id: i64,
    pub address_id: i64,
    pub thread_id: i64,
    pub direction: String,
    pub folder: String,
    pub message_id: String,
    pub in_reply_to: String,
    pub refs: String,
    pub from_address: String,
    pub from_name: String,
    pub to_json: String,
    pub cc_json: String,
    pub bcc_json: String,
    pub reply_to: String,
    pub subject: String,
    pub snippet: String,
    pub body_text: String,
    pub attachments_json: String,
    pub has_attachments: bool,
    pub has_html: bool,
    pub size: i64,
    pub file: String,
    pub date: i64,
    pub seen: bool,
    pub starred: bool,
    pub sent_by: Option<i64>,
    pub status: String,
    pub status_detail: String,
    pub auth: String,
    pub draft_json: String,
}

pub const COLUMNS: &str =
    "id, address_id, thread_id, direction, folder, message_id, in_reply_to, refs, \
from_address, from_name, to_json, cc_json, bcc_json, reply_to, subject, snippet, body_text, \
attachments_json, has_attachments, has_html, size, file, date, seen, starred, sent_by, status, \
status_detail, auth, draft_json";

impl Row {
    pub fn to(&self) -> Vec<Person> {
        serde_json::from_str(&self.to_json).unwrap_or_default()
    }
    pub fn cc(&self) -> Vec<Person> {
        serde_json::from_str(&self.cc_json).unwrap_or_default()
    }
    pub fn bcc(&self) -> Vec<Person> {
        serde_json::from_str(&self.bcc_json).unwrap_or_default()
    }
    pub fn attachments(&self) -> Vec<AttachmentInfo> {
        serde_json::from_str(&self.attachments_json).unwrap_or_default()
    }

    /// Whether `user_id` may see this row (given they hold its address): a
    /// draft is its author's alone.
    pub fn visible_to(&self, user_id: i64) -> bool {
        self.folder != "drafts" || self.sent_by == Some(user_id)
    }

    /// The message as Mail shows it in a conversation.
    pub fn view(&self, viewer: i64, names: &std::collections::HashMap<i64, String>) -> Value {
        json!({
            "id": self.id,
            "addressId": self.address_id,
            "threadId": self.thread_id,
            "direction": self.direction,
            "folder": self.folder,
            "from": { "name": self.from_name, "address": self.from_address },
            "to": self.to(),
            "cc": self.cc(),
            "bcc": if self.direction == "out" { self.bcc() } else { Vec::new() },
            "replyTo": self.reply_to,
            "subject": self.subject,
            "snippet": self.snippet,
            "text": self.body_text,
            "clipped": self.body_text.len() >= MAX_TEXT,
            "hasHtml": self.has_html,
            "attachments": self.attachments().into_iter().filter(|a| !a.inline).collect::<Vec<_>>(),
            "size": self.size,
            "date": self.date,
            "seen": self.seen,
            "starred": self.starred,
            "status": self.status,
            "statusDetail": self.status_detail,
            "auth": self.auth,
            "sentBy": self.sent_by.map(|id| json!({
                "id": id,
                "me": id == viewer,
                "name": names.get(&id).cloned().unwrap_or_default(),
            })),
            "draft": if self.folder == "drafts" {
                serde_json::from_str::<Value>(&self.draft_json).unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        })
    }
}

pub async fn row(pool: &SqlitePool, id: i64) -> AppResult<Option<Row>> {
    Ok(sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mail_messages WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// A message of one of the account's addresses. A draft counts only for
/// its author: other holders of a shared address never see, change or send it.
pub async fn held_row(pool: &SqlitePool, user_id: i64, id: i64) -> AppResult<Row> {
    let row = row(pool, id)
        .await?
        .ok_or(AppError::NotFound("message not found"))?;
    super::held(pool, user_id, row.address_id)
        .await
        .map_err(|_| AppError::NotFound("message not found"))?;
    if !row.visible_to(user_id) {
        return Err(AppError::NotFound("message not found"));
    }
    Ok(row)
}

/// Display names of accounts (for "sent by").
pub async fn user_names(pool: &SqlitePool, ids: &[i64]) -> std::collections::HashMap<i64, String> {
    let mut out = std::collections::HashMap::new();
    for id in ids {
        if out.contains_key(id) {
            continue;
        }
        if let Ok(Some(name)) = sqlx::query_scalar::<_, String>(
            "SELECT CASE WHEN display_name <> '' THEN display_name ELSE username END FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        {
            out.insert(*id, name);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Keeping messages
// ---------------------------------------------------------------------------

/// A message to keep.
pub struct Keep<'a> {
    pub address_id: i64,
    pub direction: &'a str,
    pub folder: &'a str,
    pub raw: &'a [u8],
    pub parsed: &'a Parsed,
    /// Sent mail: the Bcc recipients (absent from the raw message).
    pub bcc: Vec<Person>,
    pub seen: bool,
    pub sent_by: Option<i64>,
    pub status: &'a str,
}

/// The conversation a message belongs to: the one holding a message it
/// answers, else (for "Re:" subjects) a recent one with its subject.
async fn thread_of(pool: &SqlitePool, address_id: i64, parsed: &Parsed) -> AppResult<Option<i64>> {
    let mut wanted: Vec<&str> = parsed.in_reply_to.split_whitespace().collect();
    wanted.extend(parsed.refs.split_whitespace().rev());
    wanted.dedup();
    if !wanted.is_empty() {
        let list = serde_json::to_string(&wanted).unwrap_or_else(|_| "[]".into());
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT thread_id FROM mail_messages
             WHERE address_id = ? AND folder <> 'drafts' AND thread_id > 0
               AND message_id IN (SELECT value FROM json_each(?))
             ORDER BY date DESC LIMIT 1",
        )
        .bind(address_id)
        .bind(list)
        .fetch_optional(pool)
        .await?;
        if found.is_some() {
            return Ok(found);
        }
    }
    let key = subject_key(&parsed.subject);
    if key.is_empty() || !is_reply_subject(&parsed.subject) {
        return Ok(None);
    }
    let since = db::now_ms() - 45 * 24 * 3600 * 1000;
    Ok(sqlx::query_scalar(
        "SELECT thread_id FROM mail_messages
         WHERE address_id = ? AND subject_key = ? AND folder <> 'drafts' AND thread_id > 0
           AND date > ?
         ORDER BY date DESC LIMIT 1",
    )
    .bind(address_id)
    .bind(key)
    .bind(since)
    .fetch_optional(pool)
    .await?)
}

/// Write a raw message under `<data_dir>/mail/<address>/<yyyymm>/`.
async fn write_file(state: &AppState, address_id: i64, raw: &[u8]) -> AppResult<String> {
    if !super::has_room(state, raw.len() as u64) {
        return Err(AppError::unavailable(
            "the server is short of disk space: mail is not stored until there is room",
        ));
    }
    let month = chrono::Utc::now().format("%Y%m").to_string();
    let relative = format!("{address_id}/{month}/{}.eml", uuid::Uuid::new_v4().simple());
    let path = super::root(state).join(&relative);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, raw).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await;
    }
    Ok(relative)
}

/// The path of a message's file (only paths RAST itself wrote).
pub fn file_path(state: &AppState, relative: &str) -> Option<PathBuf> {
    let ok = !relative.is_empty()
        && std::path::Path::new(relative)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    ok.then(|| super::root(state).join(relative))
}

pub async fn read_raw(state: &AppState, row: &Row) -> AppResult<Vec<u8>> {
    let path = file_path(state, &row.file).ok_or(AppError::NotFound("message file not found"))?;
    tokio::fs::read(&path)
        .await
        .map_err(|_| AppError::NotFound("message file not found"))
}

/// Keep a message; returns its id.
pub async fn keep(state: &AppState, keep: Keep<'_>) -> AppResult<i64> {
    let parsed = keep.parsed;
    let file = write_file(state, keep.address_id, keep.raw).await?;
    let thread = thread_of(&state.db, keep.address_id, parsed).await?;
    let now = db::now_ms();
    let date = if parsed.date > 0 && parsed.date < now + 24 * 3600 * 1000 {
        parsed.date
    } else {
        now
    };
    let attachments: Vec<&AttachmentInfo> = parsed.attachments.iter().collect();
    let inserted = sqlx::query(
        "INSERT INTO mail_messages
           (address_id, thread_id, direction, folder, message_id, in_reply_to, refs,
            from_address, from_name, to_json, cc_json, bcc_json, reply_to, subject, subject_key,
            snippet, body_text, attachments_json, has_attachments, has_html, size, file, date,
            received_at, seen, starred, sent_by, status, status_detail, auth, draft_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, '', ?, '')",
    )
    .bind(keep.address_id)
    .bind(thread.unwrap_or(0))
    .bind(keep.direction)
    .bind(keep.folder)
    .bind(&parsed.message_id)
    .bind(&parsed.in_reply_to)
    .bind(&parsed.refs)
    .bind(&parsed.from.address)
    .bind(&parsed.from.name)
    .bind(serde_json::to_string(&parsed.to).unwrap_or_else(|_| "[]".into()))
    .bind(serde_json::to_string(&parsed.cc).unwrap_or_else(|_| "[]".into()))
    .bind(serde_json::to_string(&keep.bcc).unwrap_or_else(|_| "[]".into()))
    .bind(&parsed.reply_to)
    .bind(&parsed.subject)
    .bind(subject_key(&parsed.subject))
    .bind(snippet(&parsed.text))
    .bind(&parsed.text)
    .bind(serde_json::to_string(&attachments).unwrap_or_else(|_| "[]".into()))
    .bind(parsed.attachments.iter().any(|a| !a.inline))
    .bind(parsed.has_html)
    .bind(keep.raw.len() as i64)
    .bind(&file)
    .bind(date)
    .bind(now)
    .bind(keep.seen)
    .bind(keep.sent_by)
    .bind(keep.status)
    .bind(&parsed.auth)
    .execute(&state.db)
    .await;
    let id = match inserted {
        Ok(done) => done.last_insert_rowid(),
        Err(error) => {
            if let Some(path) = file_path(state, &file) {
                let _ = tokio::fs::remove_file(path).await;
            }
            return Err(error.into());
        }
    };
    if thread.is_none() {
        sqlx::query("UPDATE mail_messages SET thread_id = id WHERE id = ?")
            .bind(id)
            .execute(&state.db)
            .await?;
    }
    Ok(id)
}

/// Whether an address already received a message with this id (a Worker
/// that posts again after a timeout).
pub async fn already_received(
    pool: &SqlitePool,
    address_id: i64,
    message_id: &str,
) -> AppResult<bool> {
    if message_id.is_empty() {
        return Ok(false);
    }
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM mail_messages WHERE address_id = ? AND message_id = ? AND direction = 'in' LIMIT 1",
    )
    .bind(address_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Delete messages for good: rows and files.
pub async fn delete_forever(state: &AppState, ids: &[i64]) -> AppResult<usize> {
    let mut deleted = 0;
    for id in ids {
        let Some(row) = row(&state.db, *id).await? else {
            continue;
        };
        sqlx::query("DELETE FROM mail_messages WHERE id = ?")
            .bind(id)
            .execute(&state.db)
            .await?;
        if let Some(path) = file_path(state, &row.file) {
            let _ = tokio::fs::remove_file(path).await;
        }
        deleted += 1;
    }
    Ok(deleted)
}

// ---------------------------------------------------------------------------
// Lists and search
// ---------------------------------------------------------------------------

/// The folders Mail shows.
pub const VIEWS: &[&str] = &["inbox", "starred", "sent", "drafts", "all", "spam", "trash"];

/// Which messages a view's conversations are made of.
fn scope(view: &str) -> &'static str {
    match view {
        "trash" => "folder = 'trash'",
        "spam" => "folder = 'spam'",
        _ => "folder NOT IN ('trash', 'spam')",
    }
}

/// SQL: drafts only of the account bound next (`sent_by = ?`).
const OWN_DRAFTS: &str = "(folder <> 'drafts' OR sent_by = ?)";

/// What a search asks for: `from:`, `to:`, `subject:`, `has:attachment`,
/// `is:unread|read|starred`, `before:`/`after:` (YYYY-MM-DD) and words.
#[derive(Debug, Default, PartialEq)]
pub struct Search {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub words: Vec<String>,
    pub attachment: bool,
    pub unread: Option<bool>,
    pub starred: bool,
    pub before: Option<i64>,
    pub after: Option<i64>,
}

fn day(value: &str) -> Option<i64> {
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(value, "%Y/%m/%d"))
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc().timestamp_millis())
}

impl Search {
    pub fn parse(query: &str) -> Search {
        let mut out = Search::default();
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        for c in query.chars().take(500) {
            match c {
                '"' => quoted = !quoted,
                c if c.is_whitespace() && !quoted => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                c => current.push(c),
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
        for token in tokens.into_iter().take(20) {
            let lower = token.to_lowercase();
            let (key, value) = match lower.split_once(':') {
                Some((key, value)) if !value.is_empty() => (key.to_string(), value.to_string()),
                _ => (String::new(), lower.clone()),
            };
            match key.as_str() {
                "from" => out.from.push(value),
                "to" | "cc" => out.to.push(value),
                "subject" => out.subject.push(value),
                "has" if value == "attachment" || value == "attachments" => out.attachment = true,
                "is" if value == "unread" => out.unread = Some(true),
                "is" if value == "read" => out.unread = Some(false),
                "is" if value == "starred" => out.starred = true,
                "before" if day(&value).is_some() => out.before = day(&value),
                "after" if day(&value).is_some() => out.after = day(&value),
                _ => out.words.push(lower),
            }
        }
        out
    }

    fn push(&self, query: &mut QueryBuilder<Sqlite>) {
        let like = |value: &str| {
            format!(
                "%{}%",
                value
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        };
        for value in &self.from {
            query
                .push(" AND (from_address LIKE ")
                .push_bind(like(value))
                .push(" ESCAPE '\\' OR from_name LIKE ")
                .push_bind(like(value))
                .push(" ESCAPE '\\')");
        }
        for value in &self.to {
            query
                .push(" AND (to_json LIKE ")
                .push_bind(like(value))
                .push(" ESCAPE '\\' OR cc_json LIKE ")
                .push_bind(like(value))
                .push(" ESCAPE '\\')");
        }
        for value in &self.subject {
            query
                .push(" AND subject LIKE ")
                .push_bind(like(value))
                .push(" ESCAPE '\\'");
        }
        for value in &self.words {
            let pattern = like(value);
            query.push(" AND (subject LIKE ").push_bind(pattern.clone());
            query
                .push(" ESCAPE '\\' OR from_address LIKE ")
                .push_bind(pattern.clone());
            query
                .push(" ESCAPE '\\' OR from_name LIKE ")
                .push_bind(pattern.clone());
            query
                .push(" ESCAPE '\\' OR to_json LIKE ")
                .push_bind(pattern.clone());
            query
                .push(" ESCAPE '\\' OR body_text LIKE ")
                .push_bind(pattern.clone());
            query
                .push(" ESCAPE '\\' OR attachments_json LIKE ")
                .push_bind(pattern);
            query.push(" ESCAPE '\\')");
        }
        if self.attachment {
            query.push(" AND has_attachments = 1");
        }
        match self.unread {
            Some(true) => {
                query.push(" AND seen = 0");
            }
            Some(false) => {
                query.push(" AND seen = 1");
            }
            None => {}
        }
        if self.starred {
            query.push(" AND starred = 1");
        }
        if let Some(before) = self.before {
            query.push(" AND date < ").push_bind(before);
        }
        if let Some(after) = self.after {
            query.push(" AND date >= ").push_bind(after);
        }
    }
}

pub const PAGE: i64 = 50;

/// One page of conversations in a view of some addresses.
pub async fn threads(
    pool: &SqlitePool,
    viewer: i64,
    addresses: &[i64],
    view: &str,
    search: &Search,
    page: i64,
) -> AppResult<Value> {
    let boxes = serde_json::to_string(addresses).unwrap_or_else(|_| "[]".into());
    let pick = |query: &mut QueryBuilder<Sqlite>| {
        query
            .push(" FROM mail_messages WHERE address_id IN (SELECT value FROM json_each(")
            .push_bind(boxes.clone())
            .push("))");
        match view {
            "inbox" => query.push(" AND folder = 'inbox'"),
            "sent" => query.push(" AND folder = 'sent'"),
            "drafts" => query.push(" AND folder = 'drafts'"),
            "starred" => query.push(" AND starred = 1 AND folder NOT IN ('trash', 'spam')"),
            "spam" => query.push(" AND folder = 'spam'"),
            "trash" => query.push(" AND folder = 'trash'"),
            _ => query.push(" AND folder NOT IN ('trash', 'spam', 'drafts')"),
        };
        // A draft is its author's alone, also in a shared address.
        query
            .push(" AND (folder <> 'drafts' OR sent_by = ")
            .push_bind(viewer)
            .push(")");
        search.push(query);
    };
    let mut count = QueryBuilder::<Sqlite>::new("SELECT COUNT(DISTINCT thread_id)");
    pick(&mut count);
    let total: i64 = count.build_query_scalar().fetch_one(pool).await?;

    let mut list = QueryBuilder::<Sqlite>::new("SELECT thread_id, MAX(date) AS last");
    pick(&mut list);
    list.push(" GROUP BY thread_id ORDER BY last DESC LIMIT ")
        .push_bind(PAGE)
        .push(" OFFSET ")
        .push_bind(page.max(0) * PAGE);
    let picked: Vec<(i64, i64)> = list.build_query_as().fetch_all(pool).await?;

    let mut out = Vec::new();
    for (thread_id, last) in picked {
        let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM mail_messages WHERE thread_id = ? AND {} AND {OWN_DRAFTS}
               AND address_id IN (SELECT value FROM json_each(?)) ORDER BY date",
            scope(view)
        )))
        .bind(thread_id)
        .bind(viewer)
        .bind(&boxes)
        .fetch_all(pool)
        .await?;
        let Some(latest) = rows
            .iter()
            .rev()
            .find(|row| row.folder != "drafts")
            .or(rows.last())
        else {
            continue;
        };
        let mut names: Vec<Value> = Vec::new();
        for row in &rows {
            let name = if row.folder == "drafts" {
                "Draft".to_string()
            } else if row.direction == "out" && row.sent_by == Some(viewer) {
                "me".to_string()
            } else if !row.from_name.is_empty() {
                row.from_name.clone()
            } else {
                row.from_address.clone()
            };
            if !names.iter().any(|n| n["name"] == name.as_str()) {
                names.push(
                    json!({ "name": name, "unread": !row.seen, "draft": row.folder == "drafts" }),
                );
            }
        }
        let first = rows.first().unwrap_or(latest);
        out.push(json!({
            "threadId": thread_id,
            "addressId": latest.address_id,
            "latestId": latest.id,
            "subject": first.subject,
            "snippet": latest.snippet,
            "participants": names,
            "count": rows.iter().filter(|r| r.folder != "drafts").count(),
            "unread": rows.iter().filter(|r| !r.seen).count(),
            "starred": rows.iter().any(|r| r.starred),
            "hasAttachments": rows.iter().any(|r| r.has_attachments),
            "drafts": rows.iter().filter(|r| r.folder == "drafts").count(),
            "failed": rows.iter().any(|r| r.status == "failed"),
            "folders": rows.iter().map(|r| r.folder.clone()).collect::<std::collections::BTreeSet<_>>(),
            "date": last,
        }));
    }
    Ok(json!({ "threads": out, "total": total, "page": page, "pageSize": PAGE }))
}

/// A conversation's messages in a view (opening it reads them), with only
/// `viewer`'s own drafts.
/// A conversation's messages in `view`, of the `addresses` the viewer
/// holds only (a conversation can reach other addresses, for example
/// through a draft moved to another address).
pub async fn thread(
    pool: &SqlitePool,
    thread_id: i64,
    view: &str,
    viewer: i64,
    addresses: &[i64],
) -> AppResult<Vec<Row>> {
    Ok(sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mail_messages WHERE thread_id = ? AND {} AND {OWN_DRAFTS}
           AND address_id IN (SELECT value FROM json_each(?)) ORDER BY date, id",
        scope(view)
    )))
    .bind(thread_id)
    .bind(viewer)
    .bind(serde_json::to_string(addresses).unwrap_or_else(|_| "[]".into()))
    .fetch_all(pool)
    .await?)
}

/// Unread conversations per address and folder (the side bar's counts);
/// drafts count only `viewer`'s own.
pub async fn counts(pool: &SqlitePool, viewer: i64, addresses: &[i64]) -> AppResult<Value> {
    let boxes = serde_json::to_string(addresses).unwrap_or_else(|_| "[]".into());
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT address_id, folder, COUNT(DISTINCT thread_id) FROM mail_messages
         WHERE address_id IN (SELECT value FROM json_each(?))
           AND ((folder IN ('inbox', 'spam') AND seen = 0) OR (folder = 'drafts' AND sent_by = ?))
         GROUP BY address_id, folder",
    )
    .bind(boxes)
    .bind(viewer)
    .fetch_all(pool)
    .await?;
    let mut out = serde_json::Map::new();
    for (address, folder, count) in rows {
        let entry = out.entry(address.to_string()).or_insert_with(|| json!({}));
        entry[folder] = json!(count);
    }
    Ok(Value::Object(out))
}

// ---------------------------------------------------------------------------
// Reading a message's parts
// ---------------------------------------------------------------------------

/// A message's HTML body as a page of its own: pictures from the message
/// itself become data: addresses, links open a tab ([`html_policy`] says
/// what else it may load: no scripts, web pictures only when asked).
pub fn html_page(raw: &[u8]) -> Option<String> {
    let message = MessageParser::default().parse(raw)?;
    let part = message.html_part(0)?;
    if !part.is_content_type("text", "html") {
        return None;
    }
    let mut html: String = message.body_html(0)?.into_owned();
    // Inline pictures (cid:) become data: addresses.
    let mut budget = MAX_INLINE;
    for attachment in message.attachments() {
        let Some(cid) = attachment.content_id() else {
            continue;
        };
        let cid = clean_id(cid);
        if cid.is_empty() || !html.contains(&format!("cid:{cid}")) {
            continue;
        }
        let contents = attachment.contents();
        if contents.len() > budget {
            continue;
        }
        budget -= contents.len();
        let media = attachment
            .content_type()
            .map(|ct| format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or("octet-stream")))
            .unwrap_or_else(|| "application/octet-stream".into());
        if !media.to_ascii_lowercase().starts_with("image/") {
            continue;
        }
        let data = format!(
            "data:{};base64,{}",
            media.to_ascii_lowercase(),
            base64::engine::general_purpose::STANDARD.encode(contents)
        );
        html = html.replace(&format!("cid:{cid}"), &data);
    }
    Some(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><base target=\"_blank\">\
<meta name=\"viewport\" content=\"width=device-width\"><style>\
html{{background:#fff;color:#202124}}body{{margin:0;padding:4px 2px 8px;font:14px/1.5 -apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,Helvetica,Arial,sans-serif;overflow-wrap:anywhere}}\
img{{max-width:100%;height:auto}}table{{max-width:100%}}pre{{white-space:pre-wrap}}\
</style></head><body>{html}</body></html>"
    ))
}

/// The policy an HTML body page is served under.
pub fn html_policy(remote_images: bool) -> String {
    let images = if remote_images {
        "data: https: http:"
    } else {
        "data:"
    };
    format!(
        "sandbox allow-same-origin allow-popups allow-popups-to-escape-sandbox; default-src 'none'; \
script-src 'none'; style-src 'unsafe-inline'; img-src {images}; font-src data:; media-src data:; \
base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
    )
}

/// Whether an HTML body asks for pictures from the web.
pub fn has_remote_images(raw: &[u8]) -> bool {
    let Some(message) = MessageParser::default().parse(raw) else {
        return false;
    };
    let Some(html) = message.body_html(0) else {
        return false;
    };
    let lower = html.to_ascii_lowercase();
    lower.contains("src=\"http")
        || lower.contains("src='http")
        || lower.contains("src=http")
        || lower.contains("url(http")
        || lower.contains("url('http")
        || lower.contains("url(\"http")
        || lower.contains("background=\"http")
}

/// An attachment: (name, media type, bytes).
pub fn attachment(raw: &[u8], index: u32) -> Option<(String, String, Vec<u8>)> {
    let message = MessageParser::default().parse(raw)?;
    let part = message.attachments().nth(index as usize)?;
    let info = parse(raw).attachments.into_iter().nth(index as usize)?;
    let bytes: Cow<'_, [u8]> = Cow::Borrowed(part.contents());
    Some((info.name, info.media_type, bytes.into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit: mail.auth-results.bottom-most-header-wins
    /// The receiving server's Authentication-Results (topmost) decides, not
    /// one the sender wrote further down.
    #[test]
    fn the_newest_authentication_results_decides() {
        let raw =
            b"Authentication-Results: mx.cloudflare.net; dmarc=fail header.from=bank.example\r\n\
Received: from evil.example\r\n\
Authentication-Results: mx.cloudflare.net; dmarc=pass header.from=bank.example\r\n\
From: <ceo@bank.example>\r\nSubject: x\r\n\r\nbody\r\n";
        assert_eq!(top_auth_verdict(raw), "fail");
        assert_eq!(parse(raw).auth, "fail");
    }

    const SAMPLE: &str = "Message-ID: <abc@example.com>\r\n\
In-Reply-To: <first@lufria.tech>\r\n\
References: <zero@lufria.tech> <first@lufria.tech>\r\n\
From: \"Sari W\" <sari@example.com>\r\n\
To: dev@lufria.tech, Enricko <enricko@lufria.tech>\r\n\
Cc: boss@example.com\r\n\
Subject: Re: Fwd: Server plan\r\n\
Date: Sat, 28 Nov 2026 10:00:00 +0700\r\n\
Authentication-Results: mx.cloudflare.net; dmarc=pass header.from=example.com\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: multipart/alternative; boundary=\"b2\"\r\n\
\r\n\
--b2\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Hello team,\r\n\
> old quote\r\n\
the plan is ready.\r\n\
--b2\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>Hello team,</p><p>the plan is <b>ready</b>.</p><img src=\"cid:logo1\"><script>alert(1)</script>\r\n\
--b2--\r\n\
--b1\r\n\
Content-Type: image/png\r\n\
Content-ID: <logo1>\r\n\
Content-Disposition: inline\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--b1\r\n\
Content-Type: application/pdf; name=\"plan.pdf\"\r\n\
Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b1--\r\n";

    #[test]
    fn a_message_is_read_into_what_mail_keeps() {
        let parsed = parse(SAMPLE.as_bytes());
        assert_eq!(parsed.message_id, "abc@example.com");
        assert_eq!(parsed.in_reply_to, "first@lufria.tech");
        assert_eq!(parsed.refs, "zero@lufria.tech first@lufria.tech");
        assert_eq!(parsed.from.name, "Sari W");
        assert_eq!(parsed.from.address, "sari@example.com");
        assert_eq!(parsed.to.len(), 2);
        assert_eq!(parsed.to[1].name, "Enricko");
        assert_eq!(parsed.cc[0].address, "boss@example.com");
        assert_eq!(parsed.subject, "Re: Fwd: Server plan");
        assert_eq!(parsed.date, 1_795_834_800_000);
        assert!(parsed.text.contains("the plan is ready."));
        assert!(parsed.has_html);
        assert_eq!(parsed.auth, "pass");
        assert_eq!(parsed.attachments.len(), 2);
        assert!(parsed.attachments[0].inline);
        assert_eq!(parsed.attachments[1].name, "plan.pdf");
        assert_eq!(parsed.attachments[1].media_type, "application/pdf");
        assert!(!parsed.attachments[1].inline);
        assert_eq!(snippet(&parsed.text), "Hello team, the plan is ready.");
    }

    #[test]
    fn the_html_page_shows_inline_pictures_and_carries_no_script_rights() {
        let page = html_page(SAMPLE.as_bytes()).expect("html");
        assert!(page.contains("data:image/png;base64,iVBORw0KGgo="));
        assert!(!page.contains("cid:logo1"));
        let policy = html_policy(false);
        assert!(policy.contains("script-src 'none'"));
        assert!(policy.contains("img-src data:;"));
        assert!(!policy.contains("allow-scripts"));
        assert!(html_policy(true).contains("img-src data: https: http:"));
        let (name, media, bytes) = attachment(SAMPLE.as_bytes(), 1).expect("attachment");
        assert_eq!(
            (name.as_str(), media.as_str()),
            ("plan.pdf", "application/pdf")
        );
        assert_eq!(bytes, b"%PDF-1.4\n");
    }

    #[test]
    fn html_reads_as_a_line_per_block() {
        let text = html_text(
            "<h2>Migration plan</h2><p>Hi team,</p><ul><li>Dump &amp; restore</li><li>Move data</li></ul><div>Thanks,<br>Sari</div><style>p{}</style>",
        );
        assert_eq!(
            text,
            "Migration plan\nHi team,\n\n• Dump & restore\n• Move data\nThanks,\nSari"
        );
        assert_eq!(
            snippet("Looks good!\n\nOn 2026-11-29 23:49, Sari <s@x.com> wrote:\n> Hi team"),
            "Looks good!"
        );
    }

    #[test]
    fn subjects_lose_their_reply_prefixes() {
        assert_eq!(subject_key("Re: Fwd: RE:  Server   plan"), "server plan");
        assert!(is_reply_subject("Re: Server plan"));
        assert!(!is_reply_subject("Server plan"));
        assert_eq!(subject_key("Read me"), "read me");
    }

    #[test]
    fn searches_understand_gmail_words() {
        let search = Search::parse(
            "from:sari \"server plan\" has:attachment is:unread after:2026-11-01 hello",
        );
        assert_eq!(search.from, vec!["sari"]);
        assert_eq!(search.words, vec!["server plan", "hello"]);
        assert!(search.attachment);
        assert_eq!(search.unread, Some(true));
        assert_eq!(search.after, Some(1_793_491_200_000));
    }
}
