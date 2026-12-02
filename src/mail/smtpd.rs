//! RAST's own SMTP server: mail for the server's addresses straight from
//! other mail servers, for a server with a public address (an MX record
//! pointing at it and port 25 open).
//!
//! It takes mail only for addresses RAST has (never relays), up to 25 MB and
//! 100 recipients a message, offers STARTTLS (with the configured
//! certificate or one it makes for its name), ends DATA only at
//! `<CR><LF>.<CR><LF>` after a CRLF line (no SMTP smuggling), and checks
//! SPF, DKIM and DMARC: mail failing DMARC under a `reject` policy is
//! refused, under `quarantine` (or a failing SPF without DMARC) it goes to
//! Spam. Each message gets `Received` and `Authentication-Results` headers.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use mail_auth::{
    dmarc::{verify::DmarcParameters, Policy},
    headers::HeaderWriter,
    spf::verify::SpfParameters,
    AuthenticatedMessage, AuthenticationResults, DmarcResult, SpfResult,
};
use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

use crate::state::AppState;

use super::{inbound, Address, Way};

/// Sessions at once, and from one IP address.
const MAX_SESSIONS: usize = 100;
const MAX_PER_IP: u32 = 10;
/// Recipients of one message.
const MAX_RCPT: usize = 100;
/// The longest command line.
const MAX_LINE: u64 = 4096;
/// Waiting for a command, and for the next line of a message (RFC 5321
/// §4.5.3.2 asks for at least 5 and 3 minutes).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DATA_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Messages received at once by the whole listener. Each holds up to
/// MAX_MESSAGE (and a copy while it is checked and stored), so this bounds
/// the memory anonymous clients can make RAST hold; the others are asked to
/// try again later before they send anything.
const MAX_DATA_AT_ONCE: usize = 4;
/// The longest one message's DATA may take as a whole (a slow client could
/// otherwise keep its share of memory for as long as it sends a line now
/// and then).
const DATA_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// Bad commands before the server hangs up.
const MAX_ERRORS: u32 = 10;
/// How long SPF, DKIM and DMARC may take for one message. A message whose
/// checks do not finish is deferred (451), never taken unchecked: the
/// sender's own DNS decides how long its lookups take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// DKIM signatures one message may carry (each costs a DNS lookup the
/// sender's DNS controls); real mail carries one to three.
const MAX_DKIM_SIGNATURES: usize = 8;

/// The server's state for Control Panel.
#[derive(Default)]
pub struct Listener {
    handle: Option<JoinHandle<()>>,
    /// The port it listens on (the real one when the setting is 0).
    pub port: u16,
    pub running: bool,
    pub tls: bool,
    /// Why it is not running, when it should be.
    pub detail: String,
}

/// What [`restart`] knows about the server, for Control Panel.
pub fn status(state: &AppState) -> Value {
    let listener = state.mail.smtpd();
    json!({
        "running": listener.running,
        "port": listener.port,
        "tls": listener.tls,
        "detail": listener.detail,
    })
}

/// Start the server as the settings say (stopping a running one first),
/// and tell Control Panel how it went.
pub async fn restart(state: &AppState) {
    start(state).await;
    super::admin_changed(state);
}

async fn start(state: &AppState) {
    if let Some(handle) = state.mail.smtpd().handle.take() {
        handle.abort();
    }
    let server = super::server(&state.db).await;
    let set = |running: bool, port: u16, tls: bool, detail: String| {
        let mut listener = state.mail.smtpd();
        listener.running = running;
        listener.port = port;
        listener.tls = tls;
        listener.detail = detail;
    };
    if !server.receive {
        set(false, server.port, false, String::new());
        return;
    }
    if super::domain(&state.db).await.is_none() {
        set(
            false,
            server.port,
            false,
            "set the mail domain first".into(),
        );
        return;
    }
    let hostname = super::hostname(&state.db).await;
    let tls = match acceptor(state, &server, &hostname).await {
        Ok(acceptor) => Some(acceptor),
        Err(error) => {
            tracing::warn!(%error, "mail server: STARTTLS is off");
            None
        }
    };
    let listener = match bind(&server.bind, server.port).await {
        Ok(listener) => listener,
        Err(error) => {
            let detail = if error.kind() == std::io::ErrorKind::PermissionDenied {
                format!(
                    "RAST may not listen on port {}: ports below 1024 need the \
                     CAP_NET_BIND_SERVICE capability (Control Panel can grant it)",
                    server.port
                )
            } else {
                format!("cannot listen on port {}: {error}", server.port)
            };
            tracing::warn!(%detail, "mail server");
            set(false, server.port, tls.is_some(), detail);
            return;
        }
    };
    let port = listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(server.port);
    tracing::info!(port, %hostname, "mail server listening");
    let context = Arc::new(Context {
        hostname,
        tls: tls.clone(),
        per_ip: Mutex::new(HashMap::new()),
        data_slots: Arc::new(tokio::sync::Semaphore::new(MAX_DATA_AT_ONCE)),
    });
    let handle = tokio::spawn(accept(state.clone(), listener, context));
    let mut current = state.mail.smtpd();
    current.handle = Some(handle);
    current.running = true;
    current.port = port;
    current.tls = tls.is_some();
    current.detail = String::new();
}

async fn bind(address: &str, port: u16) -> std::io::Result<TcpListener> {
    if !address.is_empty() {
        let ip: IpAddr = address
            .parse()
            .map_err(|_| std::io::Error::other("not an IP address"))?;
        return TcpListener::bind(SocketAddr::new(ip, port)).await;
    }
    // Every address: IPv6 and IPv4 together where the system has IPv6.
    match TcpListener::bind(SocketAddr::new(IpAddr::from([0u16; 8]), port)).await {
        Ok(listener) => Ok(listener),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Err(error),
        Err(_) => TcpListener::bind(SocketAddr::new(IpAddr::from([0u8; 4]), port)).await,
    }
}

struct Context {
    hostname: String,
    tls: Option<TlsAcceptor>,
    per_ip: Mutex<HashMap<IpAddr, u32>>,
    /// One permit per message being received (MAX_DATA_AT_ONCE).
    data_slots: Arc<tokio::sync::Semaphore>,
}

impl Context {
    fn enter(&self, ip: IpAddr) -> bool {
        let mut map = self.per_ip.lock().unwrap_or_else(|p| p.into_inner());
        let count = map.entry(ip).or_insert(0);
        if *count >= MAX_PER_IP {
            return false;
        }
        *count += 1;
        true
    }

    fn leave(&self, ip: IpAddr) {
        let mut map = self.per_ip.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(count) = map.get_mut(&ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&ip);
            }
        }
    }
}

async fn accept(state: AppState, listener: TcpListener, context: Arc<Context>) {
    let sessions = Arc::new(tokio::sync::Semaphore::new(MAX_SESSIONS));
    loop {
        let (mut stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::debug!(%error, "mail server: accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let ip = canonical(peer.ip());
        let permit = match sessions.clone().try_acquire_owned() {
            Ok(permit) if context.enter(ip) => permit,
            _ => {
                tokio::spawn(async move {
                    let _ = stream
                        .write_all(b"421 4.7.0 Too many connections, try again later\r\n")
                        .await;
                });
                continue;
            }
        };
        let state = state.clone();
        let context = context.clone();
        tokio::spawn(async move {
            serve(&state, &context, stream, ip).await;
            context.leave(ip);
            drop(permit);
        });
    }
}

/// IPv4 clients on an IPv6 socket arrive as `::ffff:a.b.c.d`.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// One client, from the greeting to QUIT (with STARTTLS in between).
async fn serve(state: &AppState, context: &Context, stream: TcpStream, ip: IpAddr) {
    let mut session = Session::new(ip);
    let mut reader = BufReader::new(stream);
    let greeting = format!("220 {} ESMTP RAST\r\n", context.hostname);
    if reader
        .get_mut()
        .write_all(greeting.as_bytes())
        .await
        .is_err()
    {
        return;
    }
    if let Next::StartTls = converse(state, context, &mut session, &mut reader).await {
        // RFC 3207: whatever the client sent after STARTTLS is thrown away.
        let stream = reader.into_inner();
        let Some(acceptor) = context.tls.clone() else {
            return;
        };
        let Ok(Ok(tls)) =
            tokio::time::timeout(Duration::from_secs(30), acceptor.accept(stream)).await
        else {
            return;
        };
        session.after_tls();
        let mut reader = BufReader::new(tls);
        converse(state, context, &mut session, &mut reader).await;
    }
}

enum Next {
    StartTls,
    Close,
}

struct Session {
    ip: IpAddr,
    tls: bool,
    helo: Option<String>,
    esmtp: bool,
    mail_from: Option<String>,
    recipients: Vec<Address>,
    errors: u32,
}

impl Session {
    fn new(ip: IpAddr) -> Self {
        Self {
            ip,
            tls: false,
            helo: None,
            esmtp: false,
            mail_from: None,
            recipients: Vec::new(),
            errors: 0,
        }
    }

    fn reset(&mut self) {
        self.mail_from = None;
        self.recipients.clear();
    }

    fn after_tls(&mut self) {
        self.tls = true;
        self.helo = None;
        self.reset();
    }
}

async fn converse<S: AsyncRead + AsyncWrite + Unpin>(
    state: &AppState,
    context: &Context,
    session: &mut Session,
    reader: &mut BufReader<S>,
) -> Next {
    let mut line = Vec::with_capacity(512);
    loop {
        line.clear();
        let read = tokio::time::timeout(
            COMMAND_TIMEOUT,
            (&mut *reader)
                .take(MAX_LINE + 1)
                .read_until(b'\n', &mut line),
        )
        .await;
        match read {
            Ok(Ok(0)) | Ok(Err(_)) => return Next::Close,
            Err(_) => {
                let _ = reply(reader, "421 4.4.2 Idle too long, closing").await;
                return Next::Close;
            }
            Ok(Ok(_)) => {}
        }
        if line.len() as u64 > MAX_LINE || !line.ends_with(b"\n") {
            let _ = reply(reader, "500 5.5.2 Line too long").await;
            return Next::Close;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        let (verb, args) = match text.split_once(' ') {
            Some((verb, args)) => (verb.to_ascii_uppercase(), args.trim()),
            None => (text.to_ascii_uppercase(), ""),
        };
        let answer = match verb.as_str() {
            "EHLO" | "HELO" => {
                if args.is_empty() {
                    "501 5.5.4 Say who you are".to_string()
                } else {
                    session.reset();
                    session.helo = Some(
                        args.split_whitespace()
                            .next()
                            .unwrap_or(args)
                            .chars()
                            .take(255)
                            .collect(),
                    );
                    session.esmtp = verb == "EHLO";
                    if session.esmtp {
                        let mut lines = vec![
                            format!(
                                "{} Hello {}",
                                context.hostname,
                                session.helo.as_deref().unwrap_or("")
                            ),
                            "PIPELINING".to_string(),
                            format!("SIZE {}", super::MAX_MESSAGE),
                            "8BITMIME".to_string(),
                            "SMTPUTF8".to_string(),
                            "ENHANCEDSTATUSCODES".to_string(),
                        ];
                        if context.tls.is_some() && !session.tls {
                            lines.push("STARTTLS".to_string());
                        }
                        let last = lines.len() - 1;
                        lines
                            .iter()
                            .enumerate()
                            .map(|(i, l)| format!("250{}{l}", if i == last { ' ' } else { '-' }))
                            .collect::<Vec<_>>()
                            .join("\r\n")
                    } else {
                        format!("250 {}", context.hostname)
                    }
                }
            }
            "STARTTLS" => {
                if session.tls || context.tls.is_none() {
                    "502 5.5.1 STARTTLS is not offered".to_string()
                } else if !args.is_empty() {
                    "501 5.5.4 STARTTLS takes no arguments".to_string()
                } else {
                    if reply(reader, "220 2.0.0 Ready to start TLS").await.is_err() {
                        return Next::Close;
                    }
                    return Next::StartTls;
                }
            }
            "MAIL" => mail(session, args),
            "RCPT" => rcpt(state, session, args).await,
            "DATA" => {
                if session.mail_from.is_none() {
                    "503 5.5.1 Send MAIL first".to_string()
                } else if session.recipients.is_empty() {
                    "554 5.5.1 No valid recipients".to_string()
                } else if !super::has_room(state, super::MAX_MESSAGE as u64) {
                    "452 4.3.1 Insufficient system storage, try again later".to_string()
                } else if let Ok(slot) = context.data_slots.clone().try_acquire_owned() {
                    if reply(reader, "354 End data with <CR><LF>.<CR><LF>")
                        .await
                        .is_err()
                    {
                        return Next::Close;
                    }
                    let Ok(read) = tokio::time::timeout(DATA_DEADLINE, read_data(reader)).await
                    else {
                        let _ = reply(reader, "451 4.4.2 The message took too long").await;
                        return Next::Close;
                    };
                    let Some(data) = read else {
                        return Next::Close;
                    };
                    let answer = match data {
                        Data::TooBig => "552 5.3.4 Message too big".to_string(),
                        Data::Message(data) => take(state, context, session, data).await,
                    };
                    drop(slot);
                    session.reset();
                    answer
                } else {
                    "452 4.3.1 Too many messages arriving at once, try again later".to_string()
                }
            }
            "RSET" => {
                session.reset();
                "250 2.0.0 OK".to_string()
            }
            "NOOP" => "250 2.0.0 OK".to_string(),
            "QUIT" => {
                let _ = reply(reader, "221 2.0.0 Bye").await;
                return Next::Close;
            }
            "VRFY" => "252 2.5.2 Send some mail and see".to_string(),
            "HELP" => "214 2.0.0 See RFC 5321".to_string(),
            "AUTH" => "503 5.5.1 This server takes mail for its own addresses only".to_string(),
            _ => "500 5.5.2 Command not recognized".to_string(),
        };
        if answer.starts_with("50") {
            session.errors += 1;
        }
        if session.errors > MAX_ERRORS {
            let _ = reply(reader, "421 4.7.0 Too many errors, closing").await;
            return Next::Close;
        }
        if reply(reader, &answer).await.is_err() {
            return Next::Close;
        }
    }
}

async fn reply<S: AsyncRead + AsyncWrite + Unpin>(
    reader: &mut BufReader<S>,
    text: &str,
) -> std::io::Result<()> {
    let stream = reader.get_mut();
    stream.write_all(text.as_bytes()).await?;
    stream.write_all(b"\r\n").await?;
    stream.flush().await
}

/// The address inside `FROM:<…>` / `TO:<…>`, and what follows it.
fn path<'a>(args: &'a str, prefix: &str) -> Option<(String, &'a str)> {
    let head = args.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let rest = args[prefix.len()..].trim_start();
    let rest = rest.strip_prefix('<')?;
    let end = rest.find('>')?;
    let mut address = rest[..end].trim().to_string();
    // A source route (@a,@b:user@host) only names the last hop's user.
    if address.starts_with('@') {
        address = address.split_once(':')?.1.to_string();
    }
    Some((address, rest[end + 1..].trim()))
}

fn mail(session: &mut Session, args: &str) -> String {
    if session.helo.is_none() {
        return "503 5.5.1 Say EHLO first".into();
    }
    if session.mail_from.is_some() {
        return "503 5.5.1 Nested MAIL command".into();
    }
    let Some((address, params)) = path(args, "FROM:") else {
        return "501 5.5.4 Syntax: MAIL FROM:<address>".into();
    };
    if !address.is_empty() && (!address.contains('@') || address.len() > 320) {
        return "553 5.1.7 Bad sender address".into();
    }
    for param in params.split_whitespace() {
        if let Some(size) = param
            .get(..5)
            .filter(|p| p.eq_ignore_ascii_case("SIZE="))
            .and(param.get(5..))
        {
            if size.parse::<u64>().unwrap_or(0) > super::MAX_MESSAGE as u64 {
                return "552 5.3.4 Message too big".into();
            }
        }
    }
    session.mail_from = Some(address);
    "250 2.1.0 OK".into()
}

async fn rcpt(state: &AppState, session: &mut Session, args: &str) -> String {
    if session.mail_from.is_none() {
        return "503 5.5.1 Send MAIL first".into();
    }
    let Some((address, _)) = path(args, "TO:") else {
        return "501 5.5.4 Syntax: RCPT TO:<address>".into();
    };
    if session.recipients.len() >= MAX_RCPT {
        return "452 4.5.3 Too many recipients".into();
    }
    // `postmaster` without a domain (RFC 5321 §4.1.1.3) goes nowhere here.
    match super::recipient(&state.db, &address).await {
        Ok(Some(found)) => {
            if !session.recipients.iter().any(|a| a.id == found.id) {
                session.recipients.push(found);
            }
            "250 2.1.5 OK".into()
        }
        Ok(None) => {
            let ours = super::domain(&state.db).await;
            let domain = address
                .rsplit_once('@')
                .map(|(_, d)| d.to_ascii_lowercase());
            if domain.is_some() && domain == ours {
                "550 5.1.1 No such user here".into()
            } else {
                "550 5.7.1 Relaying denied".into()
            }
        }
        Err(_) => "451 4.3.0 Try again later".into(),
    }
}

enum Data {
    Message(Vec<u8>),
    TooBig,
}

/// The message after DATA, dot-unstuffed, with CRLF line ends. `None` when
/// the client went away.
async fn read_data<S: AsyncRead + AsyncWrite + Unpin>(reader: &mut BufReader<S>) -> Option<Data> {
    let mut data = Vec::with_capacity(64 * 1024);
    let mut line = Vec::with_capacity(1024);
    let mut too_big = false;
    // The end is "." alone on a line that follows a CRLF.
    let mut after_crlf = true;
    loop {
        line.clear();
        match tokio::time::timeout(
            DATA_TIMEOUT,
            (&mut *reader)
                .take(1024 * 1024)
                .read_until(b'\n', &mut line),
        )
        .await
        {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return None,
            Ok(Ok(_)) => {}
        }
        if after_crlf && line == b".\r\n" {
            break;
        }
        let crlf = line.ends_with(b"\r\n");
        let lf = !crlf && line.ends_with(b"\n");
        let body = if line.starts_with(b".") && after_crlf {
            &line[1..]
        } else {
            &line[..]
        };
        if !too_big {
            if data.len() + body.len() + 1 > super::MAX_MESSAGE {
                too_big = true;
                data = Vec::new();
            } else if lf {
                // A bare LF becomes CRLF: lines end the same way everywhere.
                data.extend_from_slice(&body[..body.len() - 1]);
                data.extend_from_slice(b"\r\n");
            } else {
                data.extend_from_slice(body);
            }
        }
        after_crlf = crlf;
    }
    Some(if too_big {
        Data::TooBig
    } else {
        Data::Message(data)
    })
}

/// What the checks said about a message.
struct Checked {
    header: String,
    verdict: &'static str,
    refuse: Option<String>,
}

async fn take(state: &AppState, context: &Context, session: &Session, data: Vec<u8>) -> String {
    let mail_from = session.mail_from.clone().unwrap_or_default();
    let helo = session.helo.clone().unwrap_or_else(|| "unknown".into());
    let first = session
        .recipients
        .first()
        .map(|a| a.address.clone())
        .unwrap_or_default();
    // The deadline is looked at first: a check that is still running when
    // it passes never decides.
    let limit = state.mail.check_timeout().unwrap_or(CHECK_TIMEOUT);
    let checked = if limit.is_zero() {
        None
    } else {
        tokio::select! {
            biased;
            () = tokio::time::sleep(limit) => None,
            checked = check(state, &context.hostname, session.ip, &helo, &mail_from, &data) => {
                Some(checked)
            }
        }
    };
    let Some(checked) = checked else {
        super::note_via(
            state,
            Way::Smtp,
            &first,
            false,
            "the sender checks did not finish",
        )
        .await;
        return "451 4.7.0 Could not check the sender in time, try again later".into();
    };
    if let Some(why) = checked.refuse {
        super::note_via(state, Way::Smtp, &first, false, &why).await;
        return format!("550 5.7.1 {why}");
    }
    let rdns = reverse_name(state, session.ip).await;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let with = match (session.esmtp, session.tls) {
        (true, true) => "ESMTPS",
        (true, false) => "ESMTP",
        (false, true) => "SMTPS",
        (false, false) => "SMTP",
    };
    let for_part = if session.recipients.len() == 1 {
        format!("\r\n\tfor <{first}>")
    } else {
        String::new()
    };
    let mut full = Vec::with_capacity(data.len() + 1024);
    full.extend_from_slice(checked.header.as_bytes());
    full.extend_from_slice(
        format!(
            "Received: from {helo} ({} [{}])\r\n\tby {} (RAST) with {with} id {id}{for_part};\r\n\t{}\r\n",
            rdns.as_deref().unwrap_or("unknown"),
            session.ip,
            context.hostname,
            chrono::Utc::now().to_rfc2822(),
        )
        .as_bytes(),
    );
    full.extend_from_slice(&data);
    let envelope_from = (!mail_from.is_empty()).then_some(mail_from.as_str());
    let mut delivered = 0;
    for address in &session.recipients {
        match inbound::deliver(state, address, &full, envelope_from, Some(checked.verdict)).await {
            Ok(_) => delivered += 1,
            Err(error) => {
                tracing::warn!(to = %address.address, %error, "mail server: delivery failed")
            }
        }
    }
    if delivered == 0 {
        super::note_via(state, Way::Smtp, &first, false, "could not be stored").await;
        return "451 4.3.0 Could not store the message, try again later".into();
    }
    super::note_via(state, Way::Smtp, &first, true, "").await;
    format!("250 2.0.0 OK {id}")
}

async fn reverse_name(state: &AppState, ip: IpAddr) -> Option<String> {
    let resolver = state.mail.resolver()?;
    let names = tokio::time::timeout(
        Duration::from_secs(5),
        resolver.ptr_lookup(ip, None::<&mail_auth::NoCache>),
    )
    .await
    .ok()?
    .ok()?;
    names
        .records
        .first()
        .map(|name| name.trim_end_matches('.').to_string())
}

/// The `DKIM-Signature` header fields in a message's header section.
fn dkim_signatures(data: &[u8]) -> usize {
    let end = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(data.len());
    data[..end]
        .split(|&b| b == b'\n')
        .filter(|line| line.len() >= 15 && line[..15].eq_ignore_ascii_case(b"dkim-signature:"))
        .count()
}

/// SPF, DKIM and DMARC for one message.
async fn check(
    state: &AppState,
    hostname: &str,
    ip: IpAddr,
    helo: &str,
    mail_from: &str,
    data: &[u8],
) -> Checked {
    let none = || Checked {
        header: String::new(),
        verdict: "",
        refuse: None,
    };
    if dkim_signatures(data) > MAX_DKIM_SIGNATURES {
        return Checked {
            header: String::new(),
            verdict: "fail",
            refuse: Some(format!(
                "the message carries more than {MAX_DKIM_SIGNATURES} DKIM signatures"
            )),
        };
    }
    let Some(resolver) = state.mail.resolver() else {
        return none();
    };
    let Some(message) = AuthenticatedMessage::parse(data) else {
        return none();
    };
    let spf_params = if mail_from.is_empty() {
        SpfParameters::helo(ip, helo, hostname)
    } else {
        SpfParameters::mail_from(ip, helo, hostname, mail_from)
    };
    let spf = resolver.verify_spf(spf_params).await;
    let dkim = resolver.verify_dkim(&message).await;
    let mail_from_domain = mail_from
        .rsplit_once('@')
        .map(|(_, domain)| domain)
        .unwrap_or(helo);
    let dmarc = resolver
        .verify_dmarc(DmarcParameters::new(
            &message,
            &dkim,
            mail_from_domain,
            &spf,
        ))
        .await;
    let header = AuthenticationResults::new(hostname)
        .with_dkim_results(&dkim, dmarc.domain())
        .with_spf_result(&spf, &spf_params)
        .with_dmarc_result(&dmarc)
        .to_header();
    let (verdict, refuse) = match dmarc.result() {
        DmarcResult::Pass => ("pass", None),
        DmarcResult::Fail(_) => match dmarc.policy() {
            Policy::Reject => (
                "fail",
                Some(format!(
                    "{} asks to refuse mail that fails DMARC, and this one does",
                    dmarc.domain()
                )),
            ),
            Policy::Quarantine => ("fail", None),
            _ => ("", None),
        },
        _ if spf.result() == SpfResult::Fail => ("fail", None),
        _ => ("", None),
    };
    Checked {
        header,
        verdict,
        refuse,
    }
}

// ---------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------

async fn acceptor(
    state: &AppState,
    server: &super::Server,
    hostname: &str,
) -> Result<TlsAcceptor, String> {
    let (cert, key) = if server.cert_path.is_empty() {
        self_signed(state, hostname).await?
    } else {
        let cert = tokio::fs::read(&server.cert_path)
            .await
            .map_err(|e| format!("cannot read {}: {e}", server.cert_path))?;
        let key = tokio::fs::read(&server.key_path)
            .await
            .map_err(|e| format!("cannot read {}: {e}", server.key_path))?;
        (cert, key)
    };
    let certs = CertificateDer::pem_slice_iter(&cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("the certificate cannot be read: {e}"))?;
    if certs.is_empty() {
        return Err("the certificate file holds no certificate".into());
    }
    let key =
        PrivateKeyDer::from_pem_slice(&key).map_err(|e| format!("the key cannot be read: {e}"))?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|e| format!("the certificate and key do not fit together: {e}"))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// A certificate RAST makes for its own name (kept under
/// `<data_dir>/mail/tls`; made again when the name changes). Mail servers
/// take one like it for STARTTLS.
async fn self_signed(state: &AppState, hostname: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let dir = super::root(state).join("tls");
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let name_path = dir.join("name");
    if tokio::fs::read_to_string(&name_path).await.ok().as_deref() == Some(hostname) {
        if let (Ok(cert), Ok(key)) = (
            tokio::fs::read(&cert_path).await,
            tokio::fs::read(&key_path).await,
        ) {
            return Ok((cert, key));
        }
    }
    let made = rcgen::generate_simple_self_signed(vec![hostname.to_string()])
        .map_err(|e| format!("cannot make a certificate: {e}"))?;
    let cert = made.cert.pem().into_bytes();
    let key = made.signing_key.serialize_pem().into_bytes();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    for (path, bytes) in [
        (&cert_path, &cert),
        (&key_path, &key),
        (&name_path, &hostname.as_bytes().to_vec()),
    ] {
        write_private(path, bytes)
            .await
            .map_err(|e| format!("cannot keep the certificate: {e}"))?;
    }
    Ok((cert, key))
}

async fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = path.to_path_buf();
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(&bytes)
    })
    .await
    .map_err(std::io::Error::other)?
}

// ---------------------------------------------------------------------------
// Port 25
// ---------------------------------------------------------------------------

/// Commands that let `rast.service` listen on ports below 1024 (a systemd
/// drop-in) and restart it.
pub const ALLOW_LOW_PORTS: &str = "install -d -m 0755 /etc/systemd/system/rast.service.d\n\
printf '[Service]\\nCapabilityBoundingSet=CAP_NET_BIND_SERVICE\\nAmbientCapabilities=CAP_NET_BIND_SERVICE\\n' \
> /etc/systemd/system/rast.service.d/40-mail-port.conf\n\
systemctl daemon-reload\n\
systemctl --no-block restart rast.service\n";

/// Run [`ALLOW_LOW_PORTS`] through the root terminal helper. RAST restarts
/// right after.
pub async fn allow_low_ports(user_id: i64, username: &str) -> Result<(), String> {
    let client = crate::terminal::TerminalClient::default();
    client.status().await.map_err(|_| {
        "the root terminal helper is off: run the commands shown as root".to_string()
    })?;
    let output = client
        .run_with(
            user_id,
            username,
            ALLOW_LOW_PORTS,
            60,
            None,
            &std::collections::BTreeMap::new(),
        )
        .await
        .map_err(|e| e.to_string())?;
    if output.exit_code == Some(0) {
        Ok(())
    } else {
        Err(format!(
            "the commands failed: {}",
            super::store::cut(output.stderr.trim(), 300)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dkim_signatures_are_counted_in_the_header_section_only() {
        let message = b"DKIM-Signature: v=1; d=a.invalid;\r\n b=x\r\ndkim-signature: v=1\r\n\
Subject: x\r\n\r\nDKIM-Signature: in the body\r\n";
        assert_eq!(dkim_signatures(message), 2);
        assert_eq!(dkim_signatures(b"Subject: none\r\n\r\n"), 0);
    }

    #[test]
    fn paths_come_out_of_mail_and_rcpt() {
        assert_eq!(
            path("FROM:<a@x.com> SIZE=100", "FROM:"),
            Some(("a@x.com".to_string(), "SIZE=100"))
        );
        assert_eq!(path("from: <>", "FROM:"), Some((String::new(), "")));
        assert_eq!(
            path("TO:<@relay.example:dev@lufria.tech>", "TO:"),
            Some(("dev@lufria.tech".to_string(), ""))
        );
        assert_eq!(path("TO:dev@lufria.tech", "TO:"), None);
        assert_eq!(path("FROM:<a@x.com>", "TO:"), None);
    }

    #[test]
    fn ipv4_clients_on_ipv6_sockets_show_as_ipv4() {
        let mapped: IpAddr = "::ffff:192.0.2.7".parse().unwrap();
        assert_eq!(canonical(mapped), "192.0.2.7".parse::<IpAddr>().unwrap());
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(canonical(v6), v6);
    }

    #[tokio::test]
    async fn data_ends_only_at_a_dot_after_crlf() {
        let (mut client, server) = tokio::io::duplex(4096);
        let mut reader = BufReader::new(server);
        client
            .write_all(b"Subject: hi\r\n\r\nsmuggled\n.\r\nMAIL FROM:<x@y>\r\n..dot\r\n.\r\n")
            .await
            .unwrap();
        let Some(Data::Message(data)) = read_data(&mut reader).await else {
            panic!("no message");
        };
        assert_eq!(
            String::from_utf8(data).unwrap(),
            "Subject: hi\r\n\r\nsmuggled\r\n.\r\nMAIL FROM:<x@y>\r\n.dot\r\n"
        );
    }
}
