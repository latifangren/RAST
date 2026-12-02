//! Fetching mail from mailboxes elsewhere over IMAP: for a domain whose mail
//! stays with a hosting provider, or an old mailbox being moved here. No
//! public address or DNS change is needed.
//!
//! Every two minutes (or at once from Control Panel) RAST signs in to each
//! account, takes the messages newer than the last one it took (by UID),
//! and puts them in the address the account is set to, or in the address
//! each message was sent to. It leaves them there or deletes them, as the
//! account says. The first time it takes only mail that arrives from then
//! on, unless the account asks for the mail already there too.

use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{FromRow, SqlitePool};
use tokio::net::TcpStream;

use crate::{
    db,
    error::{AppError, AppResult},
    state::AppState,
};

use super::{inbound, store, Security};

/// How often each account is checked.
const EVERY_MS: i64 = 2 * 60 * 1000;
/// Messages taken from one account in one go.
const BATCH: usize = 200;
/// The longest one check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// `last_uid` meaning "start at the newest message".
const FROM_NOW: i64 = -1;

#[derive(Debug, Clone, FromRow)]
struct Account {
    id: i64,
    address_id: Option<i64>,
    host: String,
    port: i64,
    security: String,
    username: String,
    password: String,
    folder: String,
    keep_copy: bool,
    enabled: bool,
    uid_validity: Option<i64>,
    last_uid: i64,
    fetched: i64,
    last_check: Option<i64>,
    last_ok: Option<i64>,
    last_error: String,
}

const COLUMNS: &str = "id, address_id, host, port, security, username, password, folder, \
keep_copy, enabled, uid_validity, last_uid, fetched, last_check, last_ok, last_error";

impl Account {
    fn security(&self) -> Security {
        match self.security.as_str() {
            "starttls" => Security::Starttls,
            "none" => Security::None,
            _ => Security::Tls,
        }
    }

    fn view(&self, addresses: &HashMap<i64, String>) -> Value {
        json!({
            "id": self.id,
            "addressId": self.address_id,
            "address": self.address_id.and_then(|id| addresses.get(&id).cloned()),
            "host": self.host,
            "port": self.port,
            "security": self.security,
            "username": self.username,
            "folder": self.folder,
            "keepCopy": self.keep_copy,
            "enabled": self.enabled,
            "fetched": self.fetched,
            "lastCheck": self.last_check,
            "lastOk": self.last_ok,
            "lastError": self.last_error,
        })
    }
}

/// An account as Control Panel sends it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    /// Where its mail goes; none = the address each message was sent to.
    #[serde(default)]
    pub address_id: Option<i64>,
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub security: Security,
    pub username: String,
    /// Empty keeps the saved one (when editing).
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub folder: String,
    #[serde(default = "yes")]
    pub keep_copy: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Also bring in the mail already in the mailbox (new accounts).
    #[serde(default)]
    pub existing: bool,
}

fn yes() -> bool {
    true
}

impl Input {
    fn clean(mut self) -> AppResult<Self> {
        self.host = self.host.trim().trim_end_matches('.').to_ascii_lowercase();
        if self.host.is_empty()
            || self.host.len() > 253
            || !self
                .host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(AppError::bad_request("enter the IMAP server's host name"));
        }
        if self.port == 0 {
            self.port = match self.security {
                Security::Tls => 993,
                Security::Starttls | Security::None => 143,
            };
        }
        self.username = self.username.trim().to_string();
        if self.username.is_empty() || self.username.len() > 320 || self.password.len() > 4096 {
            return Err(AppError::bad_request("enter the mailbox's user name"));
        }
        self.folder = self.folder.trim().to_string();
        if self.folder.is_empty() {
            self.folder = "INBOX".into();
        }
        if self.folder.len() > 200 || self.folder.contains(['\r', '\n', '"']) {
            return Err(AppError::bad_request("that folder name cannot be used"));
        }
        Ok(self)
    }
}

fn security_str(security: Security) -> &'static str {
    match security {
        Security::Tls => "tls",
        Security::Starttls => "starttls",
        Security::None => "none",
    }
}

async fn account(pool: &SqlitePool, id: i64) -> AppResult<Account> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mail_fetch WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("no such mailbox"))
}

/// Every account, for Control Panel (no passwords).
pub async fn list(pool: &SqlitePool) -> AppResult<Vec<Value>> {
    let accounts: Vec<Account> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mail_fetch ORDER BY id"
    )))
    .fetch_all(pool)
    .await?;
    let addresses: HashMap<i64, String> =
        sqlx::query_as::<_, (i64, String)>("SELECT id, address FROM mail_addresses")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    Ok(accounts.iter().map(|a| a.view(&addresses)).collect())
}

async fn check_address(pool: &SqlitePool, id: Option<i64>) -> AppResult<()> {
    if let Some(id) = id {
        super::address(pool, id)
            .await?
            .ok_or_else(|| AppError::bad_request("that address does not exist"))?;
    }
    Ok(())
}

pub async fn create(state: &AppState, user_id: i64, input: Input) -> AppResult<i64> {
    let input = input.clean()?;
    check_address(&state.db, input.address_id).await?;
    if input.password.is_empty() {
        return Err(AppError::bad_request("enter the mailbox's password"));
    }
    let sealed = seal(state, &input.password)?;
    let now = db::now_ms();
    let id = sqlx::query(
        "INSERT INTO mail_fetch (address_id, host, port, security, username, password, folder,
           keep_copy, enabled, last_uid, created_by, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(input.address_id)
    .bind(&input.host)
    .bind(input.port as i64)
    .bind(security_str(input.security))
    .bind(&input.username)
    .bind(sealed)
    .bind(&input.folder)
    .bind(input.keep_copy)
    .bind(input.enabled)
    .bind(if input.existing { 0 } else { FROM_NOW })
    .bind(user_id)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await?
    .last_insert_rowid();
    state.mail.wake_fetch();
    Ok(id)
}

pub async fn update(state: &AppState, id: i64, input: Input) -> AppResult<()> {
    let saved = account(&state.db, id).await?;
    let input = input.clean()?;
    check_address(&state.db, input.address_id).await?;
    let password = if input.password.is_empty() {
        saved.password.clone()
    } else {
        seal(state, &input.password)?
    };
    // A different mailbox starts over from its newest message.
    let moved = saved.host != input.host
        || saved.username != input.username
        || saved.folder != input.folder;
    sqlx::query(
        "UPDATE mail_fetch SET address_id = ?, host = ?, port = ?, security = ?, username = ?,
           password = ?, folder = ?, keep_copy = ?, enabled = ?,
           uid_validity = CASE WHEN ? THEN NULL ELSE uid_validity END,
           last_uid = CASE WHEN ? THEN ? ELSE last_uid END,
           last_error = '', updated_at = ?
         WHERE id = ?",
    )
    .bind(input.address_id)
    .bind(&input.host)
    .bind(input.port as i64)
    .bind(security_str(input.security))
    .bind(&input.username)
    .bind(password)
    .bind(&input.folder)
    .bind(input.keep_copy)
    .bind(input.enabled)
    .bind(moved)
    .bind(moved)
    .bind(if input.existing { 0 } else { FROM_NOW })
    .bind(db::now_ms())
    .bind(id)
    .execute(&state.db)
    .await?;
    state.mail.wake_fetch();
    Ok(())
}

pub async fn delete(state: &AppState, id: i64) -> AppResult<()> {
    let removed = sqlx::query("DELETE FROM mail_fetch WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if removed == 0 {
        return Err(AppError::NotFound("no such mailbox"));
    }
    Ok(())
}

fn seal(state: &AppState, password: &str) -> AppResult<String> {
    state
        .secrets
        .encrypt_str(password)
        .map_err(|e| AppError::internal(format!("cannot seal the password: {e}")))
}

/// Check one account now; the account as it is afterwards.
pub async fn check_now(state: &AppState, id: i64) -> AppResult<Value> {
    let saved = account(&state.db, id).await?;
    fetch_one(state, saved).await;
    let addresses: HashMap<i64, String> =
        sqlx::query_as::<_, (i64, String)>("SELECT id, address FROM mail_addresses")
            .fetch_all(&state.db)
            .await?
            .into_iter()
            .collect();
    Ok(account(&state.db, id).await?.view(&addresses))
}

/// Sign in and open the folder without taking anything: how many messages
/// it holds.
pub async fn test(state: &AppState, input: Input, saved_id: Option<i64>) -> Result<String, String> {
    let input = input.clean().map_err(|e| e.to_string())?;
    let password = if input.password.is_empty() {
        let saved = match saved_id {
            Some(id) => account(&state.db, id).await.map_err(|e| e.to_string())?,
            None => return Err("enter the mailbox's password".into()),
        };
        state
            .secrets
            .decrypt_string(&saved.password)
            .map_err(|_| "the saved password cannot be read; enter it again".to_string())?
    } else {
        input.password.clone()
    };
    let target = Target {
        host: input.host.clone(),
        port: input.port,
        security: input.security,
        username: input.username.clone(),
        password,
        folder: input.folder.clone(),
    };
    let found = tokio::time::timeout(Duration::from_secs(60), connect(&target, Job::Count))
        .await
        .map_err(|_| "the server took too long".to_string())??;
    Ok(format!(
        "{} message{} in {}",
        found.exists,
        if found.exists == 1 { "" } else { "s" },
        target.folder
    ))
}

/// Check every account that is due, while RAST runs.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            let now = db::now_ms();
            let due: Vec<Account> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM mail_fetch
                 WHERE enabled = 1 AND (last_check IS NULL OR last_check <= ?)"
            )))
            .bind(now - EVERY_MS + 5_000)
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();
            for account in due {
                fetch_one(&state, account).await;
            }
            tokio::select! {
                _ = state.mail.fetch_woken() => {}
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
        }
    });
}

async fn fetch_one(state: &AppState, account: Account) {
    let started = db::now_ms();
    let _ = sqlx::query("UPDATE mail_fetch SET last_check = ? WHERE id = ?")
        .bind(started)
        .bind(account.id)
        .execute(&state.db)
        .await;
    let outcome = match state.secrets.decrypt_string(&account.password) {
        Ok(password) => {
            let target = Target {
                host: account.host.clone(),
                port: account.port as u16,
                security: account.security(),
                username: account.username.clone(),
                password,
                folder: account.folder.clone(),
            };
            let job = Job::Take {
                state: state.clone(),
                account: Arc::new(account.clone()),
            };
            tokio::time::timeout(CHECK_TIMEOUT, connect(&target, job))
                .await
                .unwrap_or_else(|_| Err("the server took too long".into()))
        }
        Err(_) => Err("the saved password cannot be read; enter it again".into()),
    };
    let now = db::now_ms();
    let result = match outcome {
        Ok(found) => {
            sqlx::query(
                "UPDATE mail_fetch SET uid_validity = ?, last_uid = ?, fetched = fetched + ?,
                   last_ok = ?, last_error = '' WHERE id = ?",
            )
            .bind(found.uid_validity)
            .bind(found.last_uid)
            .bind(found.taken as i64)
            .bind(now)
            .bind(account.id)
            .execute(&state.db)
            .await
        }
        Err(error) => {
            tracing::info!(account = account.id, %error, "mail fetch failed");
            sqlx::query("UPDATE mail_fetch SET last_error = ? WHERE id = ?")
                .bind(store::cut(&error, 500))
                .bind(account.id)
                .execute(&state.db)
                .await
        }
    };
    if let Err(error) = result {
        tracing::warn!(%error, "mail fetch: cannot record a check");
    }
    super::admin_changed(state);
}

struct Target {
    host: String,
    port: u16,
    security: Security,
    username: String,
    password: String,
    folder: String,
}

enum Job {
    /// Just count the messages.
    Count,
    /// Take new messages for this account.
    Take {
        state: AppState,
        account: Arc<Account>,
    },
}

#[derive(Default)]
struct Found {
    exists: u32,
    uid_validity: Option<i64>,
    last_uid: i64,
    taken: usize,
}

async fn connect(target: &Target, job: Job) -> Result<Found, String> {
    let tcp = tokio::time::timeout(
        Duration::from_secs(20),
        TcpStream::connect((target.host.as_str(), target.port)),
    )
    .await
    .map_err(|_| format!("{}:{} did not answer", target.host, target.port))?
    .map_err(|e| format!("{}:{}: {e}", target.host, target.port))?;
    match target.security {
        Security::None => run(async_imap::Client::new(tcp), true, target, job).await,
        Security::Tls => {
            let tls = tls(&target.host, tcp).await?;
            run(async_imap::Client::new(tls), true, target, job).await
        }
        Security::Starttls => {
            let mut client = async_imap::Client::new(tcp);
            client
                .read_response()
                .await
                .map_err(|e| e.to_string())?
                .ok_or("the server closed the connection")?;
            client
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(|e| format!("STARTTLS: {e}"))?;
            let tls = tls(&target.host, client.into_inner()).await?;
            run(async_imap::Client::new(tls), false, target, job).await
        }
    }
}

async fn tls(
    host: &str,
    tcp: TcpStream,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let name = rustls_pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| format!("{host} is not a host name"))?;
    tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .map_err(|e| format!("TLS with {host}: {e}"))
}

async fn run<T>(
    mut client: async_imap::Client<T>,
    greeting: bool,
    target: &Target,
    job: Job,
) -> Result<Found, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    if greeting {
        client
            .read_response()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the server closed the connection")?;
    }
    let mut session = client
        .login(&target.username, &target.password)
        .await
        .map_err(|(error, _)| format!("sign-in failed: {error}"))?;
    let mailbox = session
        .select(&target.folder)
        .await
        .map_err(|e| format!("cannot open {}: {e}", target.folder))?;
    let mut found = Found {
        exists: mailbox.exists,
        uid_validity: mailbox.uid_validity.map(i64::from),
        ..Found::default()
    };
    let Job::Take { state, account } = job else {
        let _ = session.logout().await;
        return Ok(found);
    };
    let mut last_uid = account.last_uid;
    if account.uid_validity.is_some() && account.uid_validity != found.uid_validity {
        // The server renumbered the folder: look at everything again (mail
        // already here is recognised by its Message-ID).
        last_uid = 0;
    }
    let all: Vec<u32> = {
        let mut uids: Vec<u32> = session
            .uid_search("ALL")
            .await
            .map_err(|e| format!("cannot list the messages: {e}"))?
            .into_iter()
            .collect();
        uids.sort_unstable();
        uids
    };
    if last_uid == FROM_NOW {
        found.last_uid = all.last().map(|u| i64::from(*u)).unwrap_or(0);
        let _ = session.logout().await;
        return Ok(found);
    }
    let new: Vec<u32> = all
        .into_iter()
        .filter(|uid| i64::from(*uid) > last_uid)
        .take(BATCH)
        .collect();
    found.last_uid = last_uid;
    let mut deleted = false;
    for uid in new {
        let raw = {
            let mut stream = session
                .uid_fetch(uid.to_string(), "(UID RFC822.SIZE BODY.PEEK[])")
                .await
                .map_err(|e| format!("cannot fetch message {uid}: {e}"))?;
            let mut raw = None;
            while let Some(item) = stream.next().await {
                let item = item.map_err(|e| format!("cannot fetch message {uid}: {e}"))?;
                if let Some(body) = item.body() {
                    raw = Some(body.to_vec());
                }
            }
            raw
        };
        if let Some(raw) = raw.filter(|raw| raw.len() <= super::MAX_MESSAGE) {
            if place(&state, &account, &raw).await? {
                found.taken += 1;
            }
        }
        found.last_uid = i64::from(uid);
        if !account.keep_copy {
            let mut stream = session
                .uid_store(uid.to_string(), "+FLAGS.SILENT (\\Deleted)")
                .await
                .map_err(|e| format!("cannot delete message {uid} there: {e}"))?;
            while stream.next().await.is_some() {}
            deleted = true;
        }
    }
    if deleted {
        if let Ok(stream) = session.expunge().await {
            let mut stream = std::pin::pin!(stream);
            while stream.next().await.is_some() {}
        }
    }
    let _ = session.logout().await;
    Ok(found)
}

/// Put one fetched message where it belongs. `Ok(false)` when it is for
/// none of the server's addresses.
async fn place(state: &AppState, account: &Account, raw: &[u8]) -> Result<bool, String> {
    let verdict = store::top_auth_verdict(raw);
    let targets = match account.address_id {
        Some(id) => super::address(&state.db, id)
            .await
            .map_err(|e| e.to_string())?
            .filter(|address| address.enabled)
            .into_iter()
            .collect(),
        // Without a fixed address, only the provider's own envelope
        // header decides (see `delivered_to`); otherwise the message stays
        // on the provider.
        None => match delivered_to(raw) {
            Some(to) => super::recipient(&state.db, &to)
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .collect(),
            None => Vec::new(),
        },
    };
    let mut placed = false;
    for address in targets {
        inbound::deliver(state, &address, raw, None, Some(&verdict))
            .await
            .map_err(|e| format!("cannot keep a message: {e}"))?;
        placed = true;
    }
    Ok(placed)
}

/// The server's addresses a message was sent to, from the headers mail
/// providers add (Delivered-To, X-Original-To, …), else To and Cc.
pub async fn addressed_to(state: &AppState, raw: &[u8]) -> Vec<super::Address> {
    let mut found: Vec<super::Address> = Vec::new();
    for candidate in recipients_in_headers(raw) {
        if let Ok(Some(address)) = super::recipient(&state.db, &candidate).await {
            if !found.iter().any(|a| a.id == address.id) {
                found.push(address);
            }
        }
    }
    found
}

/// The address a provider delivered a fetched message to: the first
/// address of the topmost envelope header (`Delivered-To`, `X-Original-To`,
/// …). A provider adds that header above everything the sender wrote; the
/// sender's own envelope headers further down, and To/Cc, route nothing.
pub fn delivered_to(raw: &[u8]) -> Option<String> {
    header_lines(raw).iter().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        let name = name.trim().to_ascii_lowercase();
        matches!(
            name.as_str(),
            "delivered-to" | "x-original-to" | "x-envelope-to" | "envelope-to" | "x-forwarded-to"
        )
        .then(|| addresses_in(value).into_iter().next())
        .flatten()
    })
}

/// A message's header fields, continuation lines unfolded.
fn header_lines(raw: &[u8]) -> Vec<String> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n"))
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..end]);
    let mut lines: Vec<String> = Vec::new();
    for line in head.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with([' ', '\t']) {
            if let Some(last) = lines.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else {
            lines.push(line.to_string());
        }
    }
    lines
}

/// Addresses in a message's envelope headers first, then To and Cc: at
/// most [`super::MAX_RECIPIENTS`] of each kind (the sender writes these
/// headers, and each address found costs a lookup).
pub fn recipients_in_headers(raw: &[u8]) -> Vec<String> {
    let lines = header_lines(raw);
    let mut envelope = Vec::new();
    let mut visible = Vec::new();
    let mut seen_envelope = std::collections::HashSet::new();
    let mut seen_visible = std::collections::HashSet::new();
    for line in &lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let (target, seen) = match name.as_str() {
            "delivered-to" | "x-original-to" | "x-envelope-to" | "envelope-to"
            | "x-forwarded-to" => (&mut envelope, &mut seen_envelope),
            "to" | "cc" => (&mut visible, &mut seen_visible),
            _ => continue,
        };
        for address in addresses_in(value) {
            if target.len() >= super::MAX_RECIPIENTS {
                break;
            }
            if seen.insert(address.clone()) {
                target.push(address);
            }
        }
    }
    if envelope.is_empty() {
        visible
    } else {
        envelope
    }
}

/// `local@domain` words in a header value, lower case.
fn addresses_in(value: &str) -> Vec<String> {
    value
        .split([',', ';', ' ', '<', '>', '"', '\t'])
        .map(|word| word.trim().trim_matches(['(', ')']).to_ascii_lowercase())
        .filter(|word| {
            word.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && domain.contains('.') && !domain.contains('@')
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit: mail.fetch.recipient-headers-sender-controlled-routing
    /// Only the provider's topmost envelope header routes a fetched
    /// message; what the sender wrote below it, and To/Cc, never do.
    #[test]
    fn fetched_mail_goes_where_the_provider_delivered_it() {
        let raw = b"Delivered-To: inbox@lufria.tech\r\nReceived: from x\r\n\
Delivered-To: ceo@lufria.tech\r\nX-Original-To: hr@lufria.tech\r\n\
To: ceo@lufria.tech, hr@lufria.tech\r\n\r\nbody\r\n";
        assert_eq!(delivered_to(raw).as_deref(), Some("inbox@lufria.tech"));
        let folded = b"X-Original-To:\r\n <Dana@Lufria.tech>\r\nTo: ceo@lufria.tech\r\n\r\n";
        assert_eq!(delivered_to(folded).as_deref(), Some("dana@lufria.tech"));
        let sender_only =
            b"To: ceo@lufria.tech\r\nCc: hr@lufria.tech\r\n\r\nDelivered-To: x@lufria.tech\r\n";
        assert_eq!(delivered_to(sender_only), None);
    }

    /// Audit: src/mail/hooks.rs:parse:unbounded-recipient-extraction
    /// A header with a great many addresses yields a bounded list, quickly.
    #[test]
    fn recipients_in_headers_are_bounded() {
        let many: Vec<String> = (0..20_000).map(|n| format!("u{n}@lufria.tech")).collect();
        let raw = format!(
            "Delivered-To: {}\r\nTo: {}\r\n\r\nbody\r\n",
            many.join(", "),
            many.join(", ")
        );
        let started = std::time::Instant::now();
        let found = recipients_in_headers(raw.as_bytes());
        assert_eq!(found.len(), crate::mail::MAX_RECIPIENTS);
        assert_eq!(found[0], "u0@lufria.tech");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn envelope_headers_win_over_to_and_cc() {
        let raw = b"Delivered-To: dev@lufria.tech\r\nTo: Team <all@lufria.tech>,\r\n\tSari <sari@example.com>\r\nSubject: hi\r\n\r\nTo: body@x.com\r\n";
        assert_eq!(recipients_in_headers(raw), vec!["dev@lufria.tech"]);
        let raw = b"To: Team <all@lufria.tech>,\r\n Sari <sari@example.com>\r\nCc: boss@lufria.tech\r\n\r\n";
        assert_eq!(
            recipients_in_headers(raw),
            vec!["all@lufria.tech", "sari@example.com", "boss@lufria.tech"]
        );
    }

    #[test]
    fn inputs_get_default_ports_and_folder() {
        let input = Input {
            address_id: None,
            host: " IMAP.Example.com. ".into(),
            port: 0,
            security: Security::Tls,
            username: "me".into(),
            password: "pw".into(),
            folder: String::new(),
            keep_copy: true,
            enabled: true,
            existing: false,
        }
        .clean()
        .expect("clean");
        assert_eq!(input.host, "imap.example.com");
        assert_eq!(input.port, 993);
        assert_eq!(input.folder, "INBOX");
    }
}
