//! Mail: addresses on the server's mail domain and their messages.
//!
//! Every account gets `username@domain` by itself (made the first time it
//! is needed); administrators make shared addresses (`dev@domain`) and give
//! them to accounts and groups, so one account may hold several. Mail
//! between the server's own addresses stays on the server.
//!
//! Mail arrives any of these ways, side by side:
//! - a Cloudflare Email Worker posts each message, signed, to
//!   `POST /api/mail/inbound` ([`inbound`]);
//! - RAST's own SMTP server on port 25, for a server with a public address
//!   ([`smtpd`], which checks SPF, DKIM and DMARC);
//! - RAST fetches it from mailboxes elsewhere over IMAP ([`fetch`]);
//! - a mail service (Mailgun, SendGrid, Postmark, …) posts it to a webhook
//!   ([`hooks`]).
//!
//! Mail to other domains waits in a queue ([`outbox`]) and leaves through an
//! SMTP service (Cloudflare Email Sending or any other) or straight to each
//! domain's mail servers, signed with the domain's DKIM key ([`dkim`]).
//! [`dns`] lists and checks the DNS records each way needs. Raw messages
//! are files under `<data_dir>/mail`; the database keeps what lists and
//! search need ([`store`]).

pub mod dkim;
pub mod dns;
pub mod fetch;
pub mod hooks;
pub mod inbound;
pub mod outbox;
pub mod safe_html;
pub mod send;
pub mod smtpd;
pub mod store;

use std::sync::{Arc, Mutex, OnceLock};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, SqlitePool};

use crate::{
    db,
    error::{AppError, AppResult},
    events::EventScope,
    state::AppState,
};

/// Settings: the mail domain.
const DOMAIN: &str = "mail.domain";
/// Settings: the SMTP server mail leaves through ([`Smtp`], password sealed).
const SMTP: &str = "mail.smtp";
/// Settings: the secret the inbound Worker signs with (sealed).
const INBOUND_SECRET: &str = "mail.inbound_secret";
/// Settings: the last message the Worker posted ([`LastInbound`]); other
/// ways keep theirs under `mail.inbound_last.<way>`.
const INBOUND_LAST: &str = "mail.inbound_last";
/// Settings: RAST's own mail server ([`Server`]).
const SERVER: &str = "mail.server";
/// Settings: how mail to other domains leaves ([`SendMode`]).
const SEND_MODE: &str = "mail.send_mode";

/// The largest message RAST takes in or sends (what Cloudflare carries).
pub const MAX_MESSAGE: usize = 25 * 1024 * 1024;
/// Recipients of one message, To, Cc and Bcc together.
pub const MAX_RECIPIENTS: usize = 50;

/// Where mail lives: `<data_dir>/mail`.
pub fn root(state: &AppState) -> std::path::PathBuf {
    state.config.data_dir.join("mail")
}

/// What Mail keeps running while RAST runs: the queue's and the fetcher's
/// wake-up calls, the SMTP server, and a DNS resolver.
#[derive(Clone, Default)]
pub struct Runtime {
    inner: Arc<RuntimeInner>,
}

#[derive(Default)]
struct RuntimeInner {
    outbox: tokio::sync::Notify,
    fetch: tokio::sync::Notify,
    smtpd: Mutex<smtpd::Listener>,
    resolver: OnceLock<Option<mail_auth::MessageAuthenticator>>,
    direct_override: Mutex<Option<(String, u16)>>,
    storage_reserve: Mutex<Option<u64>>,
    check_timeout: Mutex<Option<std::time::Duration>>,
}

impl Runtime {
    /// Something waits in the queue: try it now.
    pub fn wake_outbox(&self) {
        self.inner.outbox.notify_one();
    }

    pub(crate) async fn outbox_woken(&self) {
        self.inner.outbox.notified().await;
    }

    /// Fetch from the other mailboxes now.
    pub fn wake_fetch(&self) {
        self.inner.fetch.notify_one();
    }

    pub(crate) async fn fetch_woken(&self) {
        self.inner.fetch.notified().await;
    }

    pub(crate) fn smtpd(&self) -> std::sync::MutexGuard<'_, smtpd::Listener> {
        self.inner
            .smtpd
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The DNS resolver SPF, DKIM, DMARC and MX lookups use: the system's,
    /// or Cloudflare's when the system's configuration cannot be read.
    pub fn resolver(&self) -> Option<&mail_auth::MessageAuthenticator> {
        self.inner
            .resolver
            .get_or_init(|| {
                mail_auth::MessageAuthenticator::new_system_conf()
                    .or_else(|_| mail_auth::MessageAuthenticator::new_cloudflare())
                    .map_err(|error| tracing::warn!(%error, "mail: no DNS resolver"))
                    .ok()
            })
            .as_ref()
    }

    /// Tests: deliver mail "to other domains" to this host and port instead
    /// of each domain's mail servers.
    pub fn set_direct_override(&self, target: Option<(String, u16)>) {
        *self
            .inner
            .direct_override
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = target;
    }

    pub(crate) fn direct_override(&self) -> Option<(String, u16)> {
        self.inner
            .direct_override
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Tests: the free space Mail leaves ([`STORAGE_RESERVE`] otherwise).
    pub fn set_storage_reserve(&self, bytes: Option<u64>) {
        *self
            .inner
            .storage_reserve
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = bytes;
    }

    /// Tests: how long the SMTP server's sender checks may take
    /// (`smtpd::CHECK_TIMEOUT` otherwise).
    pub fn set_check_timeout(&self, timeout: Option<std::time::Duration>) {
        *self
            .inner
            .check_timeout
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = timeout;
    }

    pub(crate) fn check_timeout(&self) -> Option<std::time::Duration> {
        *self
            .inner
            .check_timeout
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn storage_reserve(&self) -> u64 {
        self.inner
            .storage_reserve
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .unwrap_or(STORAGE_RESERVE)
    }
}

/// Free space Mail leaves on the data directory's file system: a message is
/// stored only when at least this much stays free after it (the database,
/// sessions, backups and the rest of RAST need room too). Inbound mail is
/// anonymous, so without it anyone could fill the disk.
pub const STORAGE_RESERVE: u64 = 512 * 1024 * 1024;

/// Whether `bytes` more of mail fit on the data directory's file system,
/// leaving [`STORAGE_RESERVE`]. An unknown amount of free space counts as
/// room.
pub fn has_room(state: &AppState, bytes: u64) -> bool {
    match available_space(&state.config.data_dir) {
        Some(free) => free >= bytes.saturating_add(state.mail.storage_reserve()),
        None => true,
    }
}

/// Bytes available to RAST on the file system holding `path`.
fn available_space(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid NUL-terminated path and a zeroed out-parameter.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// Start what Mail runs in the background (after the database is ready).
pub fn start(state: &AppState) {
    outbox::spawn(state.clone());
    fetch::spawn(state.clone());
    let state = state.clone();
    tokio::spawn(async move { smtpd::restart(&state).await });
}

// ---------------------------------------------------------------------------
// The domain
// ---------------------------------------------------------------------------

/// The mail domain, once an administrator set it.
pub async fn domain(pool: &SqlitePool) -> Option<String> {
    db::get_setting(pool, DOMAIN)
        .await
        .filter(|domain| !domain.is_empty())
}

/// A domain RAST suggests: the public address's domain without its first
/// label when it has three or more (`desktop.example.com` → `example.com`).
pub fn suggested_domain(public_url: Option<&str>) -> Option<String> {
    let host = public_url?
        .split("://")
        .nth(1)?
        .split(['/', ':'])
        .next()?
        .to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') {
        return None;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let domain = if labels.len() >= 3 {
        labels[1..].join(".")
    } else {
        host.clone()
    };
    valid_domain(&domain).then_some(domain)
}

/// A domain name: labels of letters, digits and dashes, two or more.
pub fn valid_domain(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    domain.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.bytes().any(|b| b.is_ascii_alphabetic()))
}

/// The part before `@`: letters, digits, dots, dashes and underscores (no
/// dot first, last or twice in a row), up to 64.
pub fn valid_local_part(local: &str) -> bool {
    !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
}

pub async fn set_domain(pool: &SqlitePool, domain: &str) -> AppResult<String> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if !valid_domain(&domain) {
        return Err(AppError::bad_request(
            "enter a domain name such as example.com",
        ));
    }
    db::set_setting(pool, DOMAIN, &domain).await?;
    sync_personal(pool).await?;
    Ok(domain)
}

// ---------------------------------------------------------------------------
// Sending: the SMTP server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// TLS from the first byte (port 465).
    #[default]
    Tls,
    /// Plain first, then STARTTLS (port 587).
    Starttls,
    /// No TLS (a relay on this machine or a test server).
    None,
}

/// The SMTP server mail leaves through.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Smtp {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub security: Security,
    #[serde(default)]
    pub username: String,
    /// Sealed with RAST's key ([`crate::secrets::Secrets`]).
    #[serde(default)]
    pub password: String,
}

impl Smtp {
    /// Cloudflare Email Sending: the password is an API token that may send
    /// email ("Email Sending: Edit").
    pub const CLOUDFLARE_HOST: &'static str = "smtp.mx.cloudflare.net";
    pub const CLOUDFLARE_USER: &'static str = "api_token";

    pub fn view(&self) -> Value {
        json!({
            "host": self.host,
            "port": self.port,
            "security": self.security,
            "username": self.username,
            "hasPassword": !self.password.is_empty(),
            "cloudflare": self.host.eq_ignore_ascii_case(Self::CLOUDFLARE_HOST),
        })
    }
}

pub async fn smtp(pool: &SqlitePool) -> Option<Smtp> {
    db::get_setting(pool, SMTP)
        .await
        .and_then(|raw| serde_json::from_str::<Smtp>(&raw).ok())
        .filter(|smtp| !smtp.host.is_empty())
}

/// Save the SMTP server; an empty `password` keeps the saved one.
pub async fn set_smtp(state: &AppState, mut next: Smtp) -> AppResult<Smtp> {
    next.host = next.host.trim().trim_end_matches('.').to_ascii_lowercase();
    next.username = next.username.trim().to_string();
    if next.host.is_empty() {
        db::set_setting(&state.db, SMTP, "").await?;
        if send_mode(&state.db).await != SendMode::Direct {
            db::set_setting(&state.db, SEND_MODE, SendMode::Off.as_str()).await?;
        }
        return Ok(Smtp::default());
    }
    if next.host.len() > 253
        || !next
            .host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(AppError::bad_request("enter the SMTP server's host name"));
    }
    if next.port == 0 {
        next.port = match next.security {
            Security::Tls => 465,
            Security::Starttls => 587,
            Security::None => 25,
        };
    }
    if next.username.len() > 256 || next.password.len() > 4096 {
        return Err(AppError::bad_request(
            "the user name or password is too long",
        ));
    }
    if next.password.is_empty() {
        next.password = smtp(&state.db)
            .await
            .map(|saved| saved.password)
            .unwrap_or_default();
    } else {
        next.password = state
            .secrets
            .encrypt_str(&next.password)
            .map_err(|e| AppError::internal(format!("cannot seal the password: {e}")))?;
    }
    let raw = serde_json::to_string(&next).map_err(|e| AppError::internal(e.to_string()))?;
    db::set_setting(&state.db, SMTP, &raw).await?;
    db::set_setting(&state.db, SEND_MODE, SendMode::Relay.as_str()).await?;
    Ok(next)
}

/// How mail to other domains leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendMode {
    /// It does not: mail stays between the server's own addresses.
    Off,
    /// Through the SMTP service in [`Smtp`].
    Relay,
    /// Straight to each domain's mail servers (needs outgoing port 25).
    Direct,
}

impl SendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SendMode::Off => "off",
            SendMode::Relay => "relay",
            SendMode::Direct => "direct",
        }
    }
}

pub async fn send_mode(pool: &SqlitePool) -> SendMode {
    match db::get_setting(pool, SEND_MODE).await.as_deref() {
        Some("direct") => SendMode::Direct,
        Some("relay") if smtp(pool).await.is_some() => SendMode::Relay,
        Some("relay" | "off") => SendMode::Off,
        // Before there was a choice: the SMTP service when one is saved.
        _ if smtp(pool).await.is_some() => SendMode::Relay,
        _ => SendMode::Off,
    }
}

pub async fn set_send_mode(pool: &SqlitePool, mode: SendMode) -> AppResult<()> {
    if mode == SendMode::Relay && smtp(pool).await.is_none() {
        return Err(AppError::bad_request("set up the SMTP service first"));
    }
    db::set_setting(pool, SEND_MODE, mode.as_str()).await
}

// ---------------------------------------------------------------------------
// RAST's own mail server
// ---------------------------------------------------------------------------

/// RAST's own mail server: its name, and whether it takes mail in on port
/// 25 ([`smtpd`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Server {
    /// The server's name, such as `mail.example.com`: what it greets with,
    /// what MX records point at and what its certificate is for. Empty =
    /// `mail.<domain>`.
    pub hostname: String,
    /// Take mail in over SMTP.
    pub receive: bool,
    pub port: u16,
    /// The address to listen on; empty = every address.
    pub bind: String,
    /// A certificate and key (PEM) for STARTTLS; empty = one RAST makes.
    pub cert_path: String,
    pub key_path: String,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            hostname: String::new(),
            receive: false,
            port: 25,
            bind: String::new(),
            cert_path: String::new(),
            key_path: String::new(),
        }
    }
}

pub async fn server(pool: &SqlitePool) -> Server {
    db::get_setting(pool, SERVER)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub async fn set_server(pool: &SqlitePool, mut next: Server) -> AppResult<Server> {
    next.hostname = next
        .hostname
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !next.hostname.is_empty() && !valid_domain(&next.hostname) {
        return Err(AppError::bad_request(
            "enter the mail server's name, such as mail.example.com",
        ));
    }
    next.bind = next.bind.trim().to_string();
    if !next.bind.is_empty() && next.bind.parse::<std::net::IpAddr>().is_err() {
        return Err(AppError::bad_request(
            "enter an IP address to listen on, or leave it empty for all of them",
        ));
    }
    next.cert_path = next.cert_path.trim().to_string();
    next.key_path = next.key_path.trim().to_string();
    if next.cert_path.is_empty() != next.key_path.is_empty() {
        return Err(AppError::bad_request(
            "enter both the certificate and the key file, or neither",
        ));
    }
    for path in [&next.cert_path, &next.key_path] {
        if !path.is_empty() && (!path.starts_with('/') || path.len() > 1024) {
            return Err(AppError::bad_request(
                "certificate and key files need full paths",
            ));
        }
    }
    let raw = serde_json::to_string(&next).map_err(|e| AppError::internal(e.to_string()))?;
    db::set_setting(pool, SERVER, &raw).await?;
    Ok(next)
}

/// The mail server's name: the one set, else `mail.<domain>`.
pub async fn hostname(pool: &SqlitePool) -> String {
    let set = server(pool).await.hostname;
    if !set.is_empty() {
        return set;
    }
    match domain(pool).await {
        Some(domain) => format!("mail.{domain}"),
        None => "localhost".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Receiving: the Worker's secret
// ---------------------------------------------------------------------------

/// The secret the inbound Worker signs with, when one was made.
pub async fn inbound_secret(state: &AppState) -> Option<String> {
    let sealed = db::get_setting(&state.db, INBOUND_SECRET).await?;
    state.secrets.decrypt_string(&sealed).ok()
}

/// Make a new secret for the Worker (the old one stops working).
pub async fn new_inbound_secret(state: &AppState) -> AppResult<String> {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let secret = hex::encode(bytes);
    let sealed = state
        .secrets
        .encrypt_str(&secret)
        .map_err(|e| AppError::internal(format!("cannot seal the secret: {e}")))?;
    db::set_setting(&state.db, INBOUND_SECRET, &sealed).await?;
    Ok(secret)
}

/// The last message the Worker posted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastInbound {
    pub at: i64,
    pub to: String,
    pub ok: bool,
    pub detail: String,
}

/// The ways mail comes in that remember their last message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Worker,
    Smtp,
    Hook,
}

impl Way {
    fn key(self) -> String {
        match self {
            Way::Worker => INBOUND_LAST.to_string(),
            Way::Smtp => format!("{INBOUND_LAST}.smtp"),
            Way::Hook => format!("{INBOUND_LAST}.hook"),
        }
    }
}

pub async fn last_inbound(pool: &SqlitePool) -> Option<LastInbound> {
    last_via(pool, Way::Worker).await
}

pub async fn last_via(pool: &SqlitePool, way: Way) -> Option<LastInbound> {
    db::get_setting(pool, &way.key())
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

pub async fn note_inbound(state: &AppState, to: &str, ok: bool, detail: &str) {
    note_via(state, Way::Worker, to, ok, detail).await;
}

/// Remember the last message a way brought in (shown in Control Panel).
pub async fn note_via(state: &AppState, way: Way, to: &str, ok: bool, detail: &str) {
    let last = LastInbound {
        at: db::now_ms(),
        to: to.chars().take(320).collect(),
        ok,
        detail: detail.chars().take(300).collect(),
    };
    if let Ok(raw) = serde_json::to_string(&last) {
        let _ = db::set_setting(&state.db, &way.key(), &raw).await;
    }
    admin_changed(state);
}

/// The enabled address mail for `full` goes to, if it is one of ours.
pub async fn recipient(pool: &SqlitePool, full: &str) -> AppResult<Option<Address>> {
    Ok(find(pool, full).await?.filter(|address| address.enabled))
}

// ---------------------------------------------------------------------------
// Addresses
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub id: i64,
    pub address: String,
    pub local_part: String,
    pub domain: String,
    pub kind: String,
    pub user_id: Option<i64>,
    pub display_name: String,
    pub enabled: bool,
}

const ADDRESS_COLUMNS: &str =
    "a.id, a.address, a.local_part, a.domain, a.kind, a.user_id, a.display_name, a.enabled";

impl Address {
    pub fn is_shared(&self) -> bool {
        self.kind == "shared"
    }
}

pub async fn address(pool: &SqlitePool, id: i64) -> AppResult<Option<Address>> {
    Ok(sqlx::query_as::<_, Address>(sqlx::AssertSqlSafe(format!(
        "SELECT {ADDRESS_COLUMNS} FROM mail_addresses a WHERE a.id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// The address for `local@domain` (ignoring `+tag` after the local part).
pub async fn find(pool: &SqlitePool, full: &str) -> AppResult<Option<Address>> {
    let Some((local, domain)) = split(full) else {
        return Ok(None);
    };
    let found = sqlx::query_as::<_, Address>(sqlx::AssertSqlSafe(format!(
        "SELECT {ADDRESS_COLUMNS} FROM mail_addresses a WHERE a.address = ?"
    )))
    .bind(format!("{local}@{domain}"))
    .fetch_optional(pool)
    .await?;
    if found.is_some() {
        return Ok(found);
    }
    // username@domain before anyone opened Mail: made now.
    if Some(domain.as_str()) != self::domain(pool).await.as_deref() {
        return Ok(None);
    }
    let user: Option<(i64, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE username = ? AND active = 1")
            .bind(&local)
            .fetch_optional(pool)
            .await?;
    match user {
        Some((id, username)) => ensure_personal(pool, id, &username, &domain).await,
        None => Ok(None),
    }
}

/// `Local+tag@Domain` → (`local`, `domain`), in lower case.
pub fn split(full: &str) -> Option<(String, String)> {
    let full = full.trim().trim_start_matches('<').trim_end_matches('>');
    let (local, domain) = full.rsplit_once('@')?;
    let local = local.split('+').next()?.to_ascii_lowercase();
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    (valid_local_part(&local) && valid_domain(&domain)).then_some((local, domain))
}

/// The account's own address on `domain`, made when missing (and when the
/// name is not already a shared address).
pub async fn ensure_personal(
    pool: &SqlitePool,
    user_id: i64,
    username: &str,
    domain: &str,
) -> AppResult<Option<Address>> {
    let existing = sqlx::query_as::<_, Address>(sqlx::AssertSqlSafe(format!(
        "SELECT {ADDRESS_COLUMNS} FROM mail_addresses a
         WHERE a.kind = 'personal' AND a.user_id = ? AND a.domain = ?"
    )))
    .bind(user_id)
    .bind(domain)
    .fetch_optional(pool)
    .await?;
    if existing.is_some() {
        return Ok(existing);
    }
    let local = username.to_ascii_lowercase();
    if !valid_local_part(&local) {
        return Ok(None);
    }
    let now = db::now_ms();
    sqlx::query(
        "INSERT INTO mail_addresses
           (address, local_part, domain, kind, user_id, display_name, enabled, created_at, updated_at)
         VALUES (?, ?, ?, 'personal', ?, '', 1, ?, ?)
         ON CONFLICT(address) DO NOTHING",
    )
    .bind(format!("{local}@{domain}"))
    .bind(&local)
    .bind(domain)
    .bind(user_id)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(sqlx::query_as::<_, Address>(sqlx::AssertSqlSafe(format!(
        "SELECT {ADDRESS_COLUMNS} FROM mail_addresses a
         WHERE a.kind = 'personal' AND a.user_id = ? AND a.domain = ?"
    )))
    .bind(user_id)
    .bind(domain)
    .fetch_optional(pool)
    .await?)
}

/// Give every active account its address on the mail domain.
pub async fn sync_personal(pool: &SqlitePool) -> AppResult<()> {
    let Some(domain) = domain(pool).await else {
        return Ok(());
    };
    let users: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE active = 1 ORDER BY id")
            .fetch_all(pool)
            .await?;
    for (id, username) in users {
        ensure_personal(pool, id, &username, &domain).await?;
    }
    Ok(())
}

/// The addresses an account holds: its own and the shared ones given to it
/// or to one of its groups (enabled ones only).
pub async fn holdings(pool: &SqlitePool, user_id: i64) -> AppResult<Vec<Address>> {
    Ok(sqlx::query_as::<_, Address>(sqlx::AssertSqlSafe(format!(
        "SELECT {ADDRESS_COLUMNS} FROM mail_addresses a
         WHERE a.enabled = 1 AND (
           (a.kind = 'personal' AND a.user_id = ?1)
           OR a.id IN (SELECT address_id FROM mail_address_members WHERE user_id = ?1)
           OR a.id IN (SELECT m.address_id FROM mail_address_members m
                       JOIN group_members gm ON gm.group_id = m.group_id
                       WHERE gm.user_id = ?1))
         ORDER BY a.kind = 'shared', a.address"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

/// The address `id` when the account holds it.
pub async fn held(pool: &SqlitePool, user_id: i64, id: i64) -> AppResult<Address> {
    holdings(pool, user_id)
        .await?
        .into_iter()
        .find(|address| address.id == id)
        .ok_or(AppError::NotFound("mailbox not found"))
}

/// The active accounts that hold an address.
pub async fn holders(pool: &SqlitePool, address_id: i64) -> AppResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT u.id FROM users u
         WHERE u.active = 1
           AND EXISTS (SELECT 1 FROM mail_addresses a WHERE a.id = ?1 AND a.enabled = 1)
           AND (u.id = (SELECT user_id FROM mail_addresses WHERE id = ?1 AND kind = 'personal')
             OR u.id IN (SELECT user_id FROM mail_address_members
                         WHERE address_id = ?1 AND user_id IS NOT NULL)
             OR u.id IN (SELECT gm.user_id FROM group_members gm
                         JOIN mail_address_members m ON m.group_id = gm.group_id
                         WHERE m.address_id = ?1))
         ORDER BY u.id",
    )
    .bind(address_id)
    .fetch_all(pool)
    .await?)
}

/// The name mail from an address carries: its own, or (personal ones) the
/// account's display name.
pub async fn sender_name(pool: &SqlitePool, address: &Address) -> String {
    if !address.display_name.is_empty() {
        return address.display_name.clone();
    }
    match address.user_id {
        Some(id) => sqlx::query_scalar::<_, String>(
            "SELECT CASE WHEN display_name <> '' THEN display_name ELSE username END
             FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default(),
        None => String::new(),
    }
}

/// Tell the accounts holding an address that its mail changed. The event
/// reaches administrators too (Control Panel counts every address's mail),
/// also for an address nobody holds.
pub async fn changed(state: &AppState, address_id: i64) {
    let users = holders(&state.db, address_id).await.unwrap_or_default();
    state.events.publish_scoped(
        "mail.changed",
        EventScope::Users(users),
        json!({ "addressId": address_id }),
    );
}

/// Tell administrators that Control Panel → Mail shows something new: a
/// setting, the queue, a mailbox fetched elsewhere, the mail server, the
/// last message a way brought in.
pub fn admin_changed(state: &AppState) {
    state.events.publish_admin("mail.admin", json!({}));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_and_local_parts_are_checked() {
        assert!(valid_domain("lufria.tech"));
        assert!(valid_domain("mail.example.co.id"));
        assert!(!valid_domain("localhost"));
        assert!(!valid_domain("Example.com"));
        assert!(!valid_domain("-a.com"));
        assert!(!valid_domain("1.2.3.4"));
        assert!(valid_local_part("enricko"));
        assert!(valid_local_part("dev.team_1-x"));
        assert!(!valid_local_part(".dev"));
        assert!(!valid_local_part("a..b"));
        assert!(!valid_local_part("Dev"));
        assert!(!valid_local_part("a+b"));
    }

    #[test]
    fn addresses_split_without_their_tag() {
        assert_eq!(
            split("Dev+Alerts@Lufria.Tech"),
            Some(("dev".into(), "lufria.tech".into()))
        );
        assert_eq!(split("<x@a.com>"), Some(("x".into(), "a.com".into())));
        assert_eq!(split("nobody"), None);
    }

    #[test]
    fn the_suggested_domain_drops_the_first_label() {
        assert_eq!(
            suggested_domain(Some("https://rast.example.com")),
            Some("example.com".into())
        );
        assert_eq!(
            suggested_domain(Some("https://example.com:8443/x")),
            Some("example.com".into())
        );
        assert_eq!(suggested_domain(Some("http://192.168.1.6:8080")), None);
        assert_eq!(suggested_domain(None), None);
    }
}
