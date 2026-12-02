//! Writing mail: drafts, files attached in the compose window, sending
//! (to the server's own addresses directly, to everyone else over SMTP).

use std::time::Duration;

use lettre::{
    message::{header::ContentType, Attachment, Mailbox, MultiPart, SinglePart},
    transport::smtp::{authentication::Credentials, extension::ClientId},
    AsyncSmtpTransport, Tokio1Executor,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    state::AppState,
};

use super::{
    inbound,
    store::{self, Keep, Person},
    Address, Security, Smtp,
};

/// What the compose window holds (sent, or kept as a draft).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Compose {
    /// The address it goes out from.
    pub from: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub html: String,
    /// Files attached in the compose window ([`upload`]).
    pub attachments: Vec<Upload>,
    /// The message this answers.
    pub reply_to: Option<i64>,
    /// The message this passes on (its attachments go along).
    pub forward_of: Option<i64>,
    pub draft_id: Option<i64>,
}

/// A file attached in the compose window.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Upload {
    pub token: String,
    pub name: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub size: i64,
}

const MAX_BODY: usize = 4 * 1024 * 1024;

fn uploads_dir(state: &AppState, user_id: i64) -> std::path::PathBuf {
    super::root(state).join("uploads").join(user_id.to_string())
}

fn valid_token(token: &str) -> bool {
    token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Keep a file for the compose window.
pub async fn upload(
    state: &AppState,
    user: &AuthUser,
    name: &str,
    media_type: &str,
    bytes: &[u8],
) -> AppResult<Upload> {
    if bytes.len() > super::MAX_MESSAGE {
        return Err(AppError::PayloadTooLarge(
            "attachments may be 25 MB together",
        ));
    }
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .take(200)
        .collect::<String>()
        .trim()
        .to_string();
    let name = if name.is_empty() {
        "file".to_string()
    } else {
        name
    };
    let media_type = media_type
        .parse::<ContentType>()
        .map(|_| media_type.to_ascii_lowercase())
        .unwrap_or_else(|_| {
            mime_guess::from_path(&name)
                .first_or_octet_stream()
                .essence_str()
                .to_string()
        });
    let mut raw = [0u8; 16];
    rand::rng().fill_bytes(&mut raw);
    let token = hex::encode(raw);
    let dir = uploads_dir(state, user.id);
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(dir.join(&token), bytes).await?;
    sqlx::query(
        "INSERT INTO mail_uploads (user_id, token, name, media_type, size, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(&token)
    .bind(&name)
    .bind(&media_type)
    .bind(bytes.len() as i64)
    .bind(db::now_ms())
    .execute(&state.db)
    .await?;
    Ok(Upload {
        token,
        name,
        media_type,
        size: bytes.len() as i64,
    })
}

async fn load_upload(
    state: &AppState,
    user: &AuthUser,
    token: &str,
) -> AppResult<(Upload, Vec<u8>)> {
    if !valid_token(token) {
        return Err(AppError::NotFound("attachment not found"));
    }
    let found: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT name, media_type, size FROM mail_uploads WHERE user_id = ? AND token = ?",
    )
    .bind(user.id)
    .bind(token)
    .fetch_optional(&state.db)
    .await?;
    let (name, media_type, size) = found.ok_or(AppError::NotFound("attachment not found"))?;
    let bytes = tokio::fs::read(uploads_dir(state, user.id).join(token))
        .await
        .map_err(|_| AppError::NotFound("attachment not found"))?;
    Ok((
        Upload {
            token: token.to_string(),
            name,
            media_type,
            size,
        },
        bytes,
    ))
}

pub async fn drop_upload(state: &AppState, user_id: i64, token: &str) -> AppResult<()> {
    if !valid_token(token) {
        return Ok(());
    }
    sqlx::query("DELETE FROM mail_uploads WHERE user_id = ? AND token = ?")
        .bind(user_id)
        .bind(token)
        .execute(&state.db)
        .await?;
    let _ = tokio::fs::remove_file(uploads_dir(state, user_id).join(token)).await;
    Ok(())
}

/// Files attached in compose windows over a week ago that no draft keeps.
pub async fn sweep_uploads(state: &AppState) {
    let before = db::now_ms() - 7 * 24 * 3600 * 1000;
    let Ok(old) = sqlx::query_as::<_, (i64, String)>(
        "SELECT user_id, token FROM mail_uploads WHERE created_at < ?",
    )
    .bind(before)
    .fetch_all(&state.db)
    .await
    else {
        return;
    };
    for (user_id, token) in old {
        let kept: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM mail_messages WHERE folder = 'drafts' AND sent_by = ? AND draft_json LIKE ? LIMIT 1",
        )
        .bind(user_id)
        .bind(format!("%{token}%"))
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
        if kept.is_none() {
            let _ = drop_upload(state, user_id, &token).await;
        }
    }
}

/// A recipient as typed: `a@b.c` or `Name <a@b.c>`.
pub fn recipient(text: &str) -> AppResult<Mailbox> {
    let text = text.trim();
    text.parse::<Mailbox>()
        .map_err(|_| AppError::bad_request(format!("{text:?} is not an email address")))
}

fn person(mailbox: &Mailbox) -> Person {
    Person {
        name: mailbox.name.clone().unwrap_or_default(),
        address: mailbox.email.to_string(),
    }
}

/// The address a draft or message goes out from (one the account holds).
async fn sender(state: &AppState, user: &AuthUser, from: i64) -> AppResult<Address> {
    super::held(&state.db, user.id, from)
        .await
        .map_err(|_| AppError::bad_request("choose an address you hold to send from"))
}

/// Keep what the compose window holds as a draft; returns its id.
pub async fn save_draft(state: &AppState, user: &AuthUser, compose: &Compose) -> AppResult<i64> {
    let address = sender(state, user, compose.from).await?;
    if compose.text.len() > MAX_BODY || compose.html.len() > MAX_BODY {
        return Err(AppError::PayloadTooLarge("the message is too long"));
    }
    let loose = |list: &[String]| -> Vec<Person> {
        list.iter()
            .filter_map(|text| recipient(text).ok())
            .map(|mailbox| person(&mailbox))
            .collect()
    };
    let mut draft = compose.clone();
    draft.draft_id = None;
    // The compose editor puts a draft's HTML into RAST's own page: keep it
    // only when it is plain formatting (the text stays either way).
    if !super::safe_html::is_inert(&draft.html) {
        draft.html.clear();
    }
    let draft_json =
        serde_json::to_string(&draft).map_err(|e| AppError::internal(e.to_string()))?;
    let thread = match compose.reply_to.or(compose.forward_of) {
        Some(id) => store::held_row(&state.db, user.id, id)
            .await
            .ok()
            .filter(|row| row.address_id == address.id)
            .map(|row| row.thread_id),
        None => None,
    };
    let now = db::now_ms();
    let subject: String = compose.subject.chars().take(998).collect();
    if let Some(id) = compose.draft_id {
        let row = store::held_row(&state.db, user.id, id).await?;
        if row.folder == "drafts" {
            sqlx::query(
                "UPDATE mail_messages SET address_id = ?, from_address = ?, to_json = ?, cc_json = ?,
                   bcc_json = ?, subject = ?, subject_key = ?, snippet = ?, body_text = ?,
                   has_attachments = ?, date = ?, draft_json = ?
                 WHERE id = ?",
            )
            .bind(address.id)
            .bind(&address.address)
            .bind(serde_json::to_string(&loose(&compose.to)).unwrap_or_default())
            .bind(serde_json::to_string(&loose(&compose.cc)).unwrap_or_default())
            .bind(serde_json::to_string(&loose(&compose.bcc)).unwrap_or_default())
            .bind(&subject)
            .bind(store::subject_key(&subject))
            .bind(store::snippet(&compose.text))
            .bind(store::cut(&compose.text, store::MAX_TEXT))
            .bind(!compose.attachments.is_empty())
            .bind(now)
            .bind(&draft_json)
            .bind(id)
            .execute(&state.db)
            .await?;
            super::changed(state, row.address_id).await;
            if row.address_id != address.id {
                super::changed(state, address.id).await;
            }
            return Ok(id);
        }
    }
    let id = sqlx::query(
        "INSERT INTO mail_messages
           (address_id, thread_id, direction, folder, from_address, from_name, to_json, cc_json,
            bcc_json, subject, subject_key, snippet, body_text, has_attachments, date, received_at,
            seen, sent_by, draft_json)
         VALUES (?, ?, 'out', 'drafts', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(address.id)
    .bind(thread.unwrap_or(0))
    .bind(&address.address)
    .bind(super::sender_name(&state.db, &address).await)
    .bind(serde_json::to_string(&loose(&compose.to)).unwrap_or_default())
    .bind(serde_json::to_string(&loose(&compose.cc)).unwrap_or_default())
    .bind(serde_json::to_string(&loose(&compose.bcc)).unwrap_or_default())
    .bind(&subject)
    .bind(store::subject_key(&subject))
    .bind(store::snippet(&compose.text))
    .bind(store::cut(&compose.text, store::MAX_TEXT))
    .bind(!compose.attachments.is_empty())
    .bind(now)
    .bind(now)
    .bind(user.id)
    .bind(&draft_json)
    .execute(&state.db)
    .await?
    .last_insert_rowid();
    if thread.is_none() {
        sqlx::query("UPDATE mail_messages SET thread_id = id WHERE id = ?")
            .bind(id)
            .execute(&state.db)
            .await?;
    }
    super::changed(state, address.id).await;
    Ok(id)
}

/// Throw a draft away (its attachments go too).
pub async fn discard_draft(state: &AppState, user: &AuthUser, id: i64) -> AppResult<()> {
    let row = store::held_row(&state.db, user.id, id).await?;
    if row.folder != "drafts" {
        return Err(AppError::bad_request("this message is not a draft"));
    }
    if let Ok(draft) = serde_json::from_str::<Compose>(&row.draft_json) {
        for upload in draft.attachments {
            drop_upload(state, user.id, &upload.token).await?;
        }
    }
    store::delete_forever(state, &[id]).await?;
    super::changed(state, row.address_id).await;
    Ok(())
}

/// Where each recipient goes: addresses on this server, and the rest.
async fn route(state: &AppState, mailboxes: &[&Mailbox]) -> AppResult<(Vec<Address>, Vec<String>)> {
    let mut local: Vec<Address> = Vec::new();
    let mut external: Vec<String> = Vec::new();
    for mailbox in mailboxes {
        let email = mailbox.email.to_string();
        match super::find(&state.db, &email).await? {
            Some(address) if address.enabled => {
                if !local.iter().any(|known| known.id == address.id) {
                    local.push(address);
                }
            }
            _ => {
                let lower = email.to_ascii_lowercase();
                if !external.contains(&lower) {
                    external.push(lower);
                }
            }
        }
    }
    Ok((local, external))
}

/// Send what the compose window holds.
pub async fn send(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    compose: &Compose,
) -> AppResult<Value> {
    let address = sender(state, user, compose.from).await?;
    let parse = |list: &[String]| -> AppResult<Vec<Mailbox>> {
        list.iter()
            .filter(|text| !text.trim().is_empty())
            .map(|text| recipient(text))
            .collect()
    };
    let to = parse(&compose.to)?;
    let cc = parse(&compose.cc)?;
    let bcc = parse(&compose.bcc)?;
    let all: Vec<&Mailbox> = to.iter().chain(cc.iter()).chain(bcc.iter()).collect();
    if all.is_empty() {
        return Err(AppError::bad_request("add at least one recipient"));
    }
    if all.len() > super::MAX_RECIPIENTS {
        return Err(AppError::bad_request(format!(
            "a message goes to {} recipients at most",
            super::MAX_RECIPIENTS
        )));
    }
    if compose.subject.chars().count() > 998 {
        return Err(AppError::bad_request("the subject is too long"));
    }
    if compose.text.len() > MAX_BODY || compose.html.len() > MAX_BODY {
        return Err(AppError::PayloadTooLarge("the message is too long"));
    }
    let (local, external) = route(state, &all).await?;
    if !external.is_empty() && super::send_mode(&state.db).await == super::SendMode::Off {
        return Err(AppError::bad_request(format!(
            "mail to other domains goes out once an administrator sets up sending in Control Panel → Mail; {} stays on this server",
            address.domain
        )));
    }

    // The answered message's ids keep the conversation together.
    let mut in_reply_to = String::new();
    let mut references = String::new();
    if let Some(id) = compose.reply_to.or(compose.forward_of) {
        let original = store::held_row(&state.db, user.id, id).await?;
        if !original.message_id.is_empty() {
            in_reply_to = format!("<{}>", original.message_id);
            let mut list: Vec<String> = original
                .refs
                .split_whitespace()
                .map(|id| format!("<{id}>"))
                .collect();
            list.push(in_reply_to.clone());
            let skip = list.len().saturating_sub(20);
            references = list[skip..].join(" ");
        }
    }

    // Attachments: the compose window's files, and a forwarded message's.
    let mut files: Vec<(String, String, Vec<u8>)> = Vec::new();
    for upload in &compose.attachments {
        let (info, bytes) = load_upload(state, user, &upload.token).await?;
        files.push((info.name, info.media_type, bytes));
    }
    if let Some(id) = compose.forward_of {
        let original = store::held_row(&state.db, user.id, id).await?;
        if !original.file.is_empty() {
            let raw = store::read_raw(state, &original).await?;
            for info in original.attachments().iter().filter(|a| !a.inline) {
                if let Some(file) = store::attachment(&raw, info.index) {
                    files.push(file);
                }
            }
        }
    }
    let attached: usize = files.iter().map(|(_, _, bytes)| bytes.len()).sum();
    if attached > super::MAX_MESSAGE - 512 * 1024 {
        return Err(AppError::PayloadTooLarge(
            "attachments may be 25 MB together",
        ));
    }

    let from = Mailbox::new(
        Some(super::sender_name(&state.db, &address).await).filter(|name| !name.is_empty()),
        address
            .address
            .parse()
            .map_err(|_| AppError::internal("the sending address is not valid"))?,
    );
    let mut builder = lettre::Message::builder()
        .from(from.clone())
        .subject(compose.subject.trim())
        .message_id(Some(format!(
            "<{}@{}>",
            uuid::Uuid::new_v4().simple(),
            address.domain
        )))
        .date_now();
    for mailbox in &to {
        builder = builder.to(mailbox.clone());
    }
    for mailbox in &cc {
        builder = builder.cc(mailbox.clone());
    }
    for mailbox in &bcc {
        builder = builder.bcc(mailbox.clone());
    }
    if !in_reply_to.is_empty() {
        builder = builder
            .in_reply_to(in_reply_to.clone())
            .references(references.clone());
    }
    let body = if compose.html.trim().is_empty() {
        None
    } else {
        Some(MultiPart::alternative_plain_html(
            compose.text.clone(),
            compose.html.clone(),
        ))
    };
    let message = if files.is_empty() {
        match body {
            Some(alternative) => builder.multipart(alternative),
            None => builder.singlepart(SinglePart::plain(compose.text.clone())),
        }
    } else {
        let mut mixed = match body {
            Some(alternative) => MultiPart::mixed().multipart(alternative),
            None => MultiPart::mixed().singlepart(SinglePart::plain(compose.text.clone())),
        };
        for (name, media_type, bytes) in files {
            let content_type = media_type
                .parse::<ContentType>()
                .unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("valid"));
            mixed = mixed.singlepart(Attachment::new(name).body(bytes, content_type));
        }
        builder.multipart(mixed)
    }
    .map_err(|e| AppError::bad_request(format!("cannot write this message: {e}")))?;
    let raw = super::dkim::sign(state, &address.domain, message.formatted()).await;
    if raw.len() > super::MAX_MESSAGE {
        return Err(AppError::PayloadTooLarge(
            "the message is larger than 25 MB",
        ));
    }

    let parsed = store::parse(&raw);
    let id = store::keep(
        state,
        Keep {
            address_id: address.id,
            direction: "out",
            folder: "sent",
            raw: &raw,
            parsed: &parsed,
            bcc: bcc.iter().map(person).collect(),
            seen: true,
            sent_by: Some(user.id),
            status: if external.is_empty() {
                "sent"
            } else {
                "sending"
            },
        },
    )
    .await?;
    if let Some(draft) = compose.draft_id {
        if let Ok(row) = store::held_row(&state.db, user.id, draft).await {
            if row.folder == "drafts" {
                store::delete_forever(state, &[draft]).await?;
                if row.address_id != address.id {
                    super::changed(state, row.address_id).await;
                }
            }
        }
    }
    for upload in &compose.attachments {
        drop_upload(state, user.id, &upload.token).await?;
    }
    for target in &local {
        if let Err(error) =
            inbound::deliver(state, target, &raw, Some(&address.address), None).await
        {
            tracing::warn!(to = %target.address, error = %error, "local mail delivery failed");
        }
    }
    super::changed(state, address.id).await;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("mail.send")
            .actor(user)
            .ip(ip)
            .object("mail_address", address.address.clone())
            .detail(format!(
                "{} recipient(s), {} on this server",
                all.len(),
                all.len() - external.len()
            )),
    )
    .await;
    if !external.is_empty() {
        super::outbox::enqueue(&state.db, id, &address.address, &external).await?;
        state.mail.wake_outbox();
    }
    let thread_id: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    Ok(json!({ "id": id, "threadId": thread_id }))
}

/// The SMTP service's password, unsealed.
pub fn smtp_password(state: &AppState, smtp: &Smtp) -> Result<String, String> {
    if smtp.password.is_empty() {
        return Ok(String::new());
    }
    state
        .secrets
        .decrypt_string(&smtp.password)
        .map_err(|_| "the saved SMTP password cannot be read; enter it again".to_string())
}

pub(crate) async fn transport(
    state: &AppState,
    smtp: &Smtp,
    password: &str,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let mut builder = match smtp.security {
        Security::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&smtp.host),
        Security::Starttls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&smtp.host),
        Security::None => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
            smtp.host.clone(),
        )),
    }
    .map_err(|e| e.to_string())?
    .port(smtp.port)
    .timeout(Some(Duration::from_secs(60)));
    if let Some(domain) = super::domain(&state.db).await {
        builder = builder.hello_name(ClientId::Domain(domain));
    }
    if !smtp.username.is_empty() {
        builder = builder.credentials(Credentials::new(
            smtp.username.clone(),
            password.to_string(),
        ));
    }
    Ok(builder.build())
}

/// Check that RAST can sign in to the SMTP server.
pub async fn test_connection(state: &AppState, smtp: &Smtp) -> Result<(), String> {
    let password = smtp_password(state, smtp)?;
    let transport = transport(state, smtp, &password).await?;
    match transport.test_connection().await {
        Ok(true) => Ok(()),
        Ok(false) => Err("the SMTP server did not answer".into()),
        Err(error) => Err(error.to_string()),
    }
}

/// Send a message that failed again.
pub async fn retry(state: &AppState, user: &AuthUser, id: i64) -> AppResult<()> {
    let row = store::held_row(&state.db, user.id, id).await?;
    if row.direction != "out" || row.status != "failed" {
        return Err(AppError::conflict(
            "only a message that was not sent can be sent again",
        ));
    }
    if super::send_mode(&state.db).await == super::SendMode::Off {
        return Err(AppError::bad_request(
            "sending is not set up in Control Panel → Mail",
        ));
    }
    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mail_outbox WHERE message_id = ?")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    if queued > 0 {
        return super::outbox::retry(state, id).await;
    }
    // From before the queue: work out who it was for.
    let people: Vec<Person> = row
        .to()
        .into_iter()
        .chain(row.cc())
        .chain(row.bcc())
        .collect();
    let mut external = Vec::new();
    for person in people {
        let local = super::recipient(&state.db, &person.address)
            .await?
            .is_some();
        let lower = person.address.to_ascii_lowercase();
        if !local && !external.contains(&lower) {
            external.push(lower);
        }
    }
    if external.is_empty() {
        sqlx::query("UPDATE mail_messages SET status = 'sent', status_detail = '' WHERE id = ?")
            .bind(id)
            .execute(&state.db)
            .await?;
        super::changed(state, row.address_id).await;
        return Ok(());
    }
    super::outbox::enqueue(&state.db, id, &row.from_address, &external).await?;
    super::outbox::settle(state, id).await;
    state.mail.wake_outbox();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients_are_addresses_with_an_optional_name() {
        let plain = recipient(" sari@example.com ").expect("plain");
        assert_eq!(plain.email.to_string(), "sari@example.com");
        let named = recipient("Sari W <sari@example.com>").expect("named");
        assert_eq!(named.name.as_deref(), Some("Sari W"));
        assert!(recipient("sari").is_err());
        assert!(recipient("a@b@c").is_err());
    }
}
