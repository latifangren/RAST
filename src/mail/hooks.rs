//! Mail services that receive the domain's mail and post each message to a
//! webhook: Mailgun (a route forwarding to a URL ending in `mime`), SendGrid
//! Inbound Parse ("POST the raw, full MIME message"), Postmark inbound
//! ("include raw email content") or anything that posts the raw message.
//!
//! The URL carries a secret key: `POST <public_url>/api/mail/inbound/hook/<key>`.
//! The message goes to the recipients the service names, else to the
//! server's addresses in its Delivered-To/To/Cc headers.

use rand::RngCore;
use serde_json::{json, Value};

use crate::{
    db,
    error::{AppError, AppResult},
    state::AppState,
};

use super::{inbound, store, Way};

/// Settings: the key in the webhook's URL (sealed).
const HOOK_KEY: &str = "mail.hook_key";

pub async fn key(state: &AppState) -> Option<String> {
    let sealed = db::get_setting(&state.db, HOOK_KEY).await?;
    state.secrets.decrypt_string(&sealed).ok()
}

/// Make a new key (the old URL stops working).
pub async fn new_key(state: &AppState) -> AppResult<String> {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let key = hex::encode(bytes);
    let sealed = state
        .secrets
        .encrypt_str(&key)
        .map_err(|e| AppError::internal(format!("cannot seal the key: {e}")))?;
    db::set_setting(&state.db, HOOK_KEY, &sealed).await?;
    Ok(key)
}

/// The webhook's address for `key`.
pub fn url(public_url: Option<&str>, key: &str) -> Option<String> {
    public_url.map(|base| format!("{}/api/mail/inbound/hook/{key}", base.trim_end_matches('/')))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// A message as a service posted it.
#[derive(Debug, Default, PartialEq)]
pub struct Posted {
    pub raw: Vec<u8>,
    pub recipients: Vec<String>,
}

/// Read what a service posted: the raw message and its recipients.
pub fn parse(content_type: &str, body: &[u8], query_to: Option<&str>) -> Result<Posted, String> {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mut posted = match media.as_str() {
        "multipart/form-data" => {
            let boundary =
                parameter(content_type, "boundary").ok_or("a multipart body needs a boundary")?;
            from_fields(multipart(body, &boundary))
        }
        "application/x-www-form-urlencoded" => from_fields(
            form_urlencoded::parse(body)
                .map(|(name, value)| (name.into_owned(), value.into_owned().into_bytes()))
                .collect(),
        ),
        "application/json" => {
            let value: Value =
                serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
            from_json(&value)
        }
        _ => Posted {
            raw: body.to_vec(),
            recipients: Vec::new(),
        },
    };
    if let Some(to) = query_to {
        for address in to.split(',') {
            let address = address.trim().to_ascii_lowercase();
            if !address.is_empty() && !posted.recipients.contains(&address) {
                posted.recipients.push(address);
            }
        }
    }
    if posted.raw.is_empty() {
        return Err(
            "no message in the request: post the raw message (Mailgun: a route to a URL ending \
             in \"mime\"; SendGrid: \"POST the raw, full MIME message\"; Postmark: include raw \
             email content)"
                .into(),
        );
    }
    Ok(posted)
}

fn parameter(content_type: &str, name: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().trim_matches('"').to_string())
    })
}

/// The fields of a `multipart/form-data` body.
fn multipart(body: &[u8], boundary: &str) -> Vec<(String, Vec<u8>)> {
    let delimiter = format!("--{boundary}").into_bytes();
    let mut fields = Vec::new();
    let mut rest = body;
    let Some(first) = find(rest, &delimiter) else {
        return fields;
    };
    rest = &rest[first + delimiter.len()..];
    loop {
        if rest.starts_with(b"--") {
            break;
        }
        let rest_trimmed = rest
            .strip_prefix(b"\r\n")
            .or_else(|| rest.strip_prefix(b"\n"))
            .unwrap_or(rest);
        let Some(next) = find(rest_trimmed, &delimiter) else {
            break;
        };
        let part = &rest_trimmed[..next];
        let part = part
            .strip_suffix(b"\r\n")
            .or_else(|| part.strip_suffix(b"\n"))
            .unwrap_or(part);
        let (head, content) = match find(part, b"\r\n\r\n") {
            Some(at) => (&part[..at], &part[at + 4..]),
            None => match find(part, b"\n\n") {
                Some(at) => (&part[..at], &part[at + 2..]),
                None => (part, &b""[..]),
            },
        };
        let head = String::from_utf8_lossy(head);
        let name = head
            .lines()
            .find(|line| {
                line.to_ascii_lowercase()
                    .starts_with("content-disposition:")
            })
            .and_then(|line| parameter(line, "name"));
        if let Some(name) = name {
            fields.push((name, content.to_vec()));
        }
        rest = &rest_trimmed[next + delimiter.len()..];
    }
    fields
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Mailgun's and SendGrid's fields.
fn from_fields(fields: Vec<(String, Vec<u8>)>) -> Posted {
    let mut posted = Posted::default();
    for (name, value) in fields {
        match name.as_str() {
            // Mailgun (MIME route) / SendGrid (raw) / anything else.
            "body-mime" | "email" | "message" | "raw" | "mime" if posted.raw.is_empty() => {
                posted.raw = value;
            }
            // Mailgun: the recipient this copy is for.
            "recipient" | "to" => {
                for address in String::from_utf8_lossy(&value).split(',') {
                    push(&mut posted.recipients, address);
                }
            }
            // SendGrid: {"to": [...], "from": "..."}.
            "envelope" => {
                if let Ok(Value::Object(envelope)) = serde_json::from_slice::<Value>(&value) {
                    if let Some(Value::Array(list)) = envelope.get("to") {
                        for address in list.iter().filter_map(Value::as_str) {
                            push(&mut posted.recipients, address);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    posted
}

/// Postmark's JSON (`RawEmail`, `OriginalRecipient`) and plain ones.
fn from_json(value: &Value) -> Posted {
    let mut posted = Posted::default();
    for key in ["RawEmail", "raw", "mime", "message", "email"] {
        if let Some(raw) = value.get(key).and_then(Value::as_str) {
            posted.raw = raw.as_bytes().to_vec();
            break;
        }
    }
    for key in ["OriginalRecipient", "recipient", "to", "To"] {
        match value.get(key) {
            Some(Value::String(text)) => {
                for address in text.split(',') {
                    // "Name <a@x>" or a bare address.
                    let address = address
                        .rsplit_once('<')
                        .map(|(_, rest)| rest.trim_end_matches('>'))
                        .unwrap_or(address);
                    push(&mut posted.recipients, address);
                }
            }
            Some(Value::Array(list)) => {
                for address in list.iter().filter_map(Value::as_str) {
                    push(&mut posted.recipients, address);
                }
            }
            _ => continue,
        }
        break;
    }
    posted
}

/// Add a posted recipient: at most [`super::MAX_RECIPIENTS`] (each one
/// costs a lookup).
fn push(list: &mut Vec<String>, address: &str) {
    if list.len() >= super::MAX_RECIPIENTS {
        return;
    }
    let address = address.trim().to_ascii_lowercase();
    if address.contains('@') && !list.contains(&address) {
        list.push(address);
    }
}

/// Take a posted message in.
pub async fn receive(
    state: &AppState,
    given_key: &str,
    content_type: &str,
    query_to: Option<&str>,
    body: &[u8],
) -> AppResult<Value> {
    let key = key(state)
        .await
        .ok_or_else(|| AppError::unavailable("the mail webhook is not set up"))?;
    if !same(&key, given_key) {
        return Err(AppError::Unauthorized("bad key"));
    }
    let posted = parse(content_type, body, query_to).map_err(AppError::bad_request)?;
    if posted.raw.len() > super::MAX_MESSAGE {
        return Err(AppError::PayloadTooLarge("message too large"));
    }
    let mut targets = Vec::new();
    for address in &posted.recipients {
        if let Some(found) = super::recipient(&state.db, address).await? {
            if !targets.iter().any(|a: &super::Address| a.id == found.id) {
                targets.push(found);
            }
        }
    }
    if targets.is_empty() && posted.recipients.is_empty() {
        targets = super::fetch::addressed_to(state, &posted.raw).await;
    }
    let first = posted.recipients.first().cloned().unwrap_or_default();
    if targets.is_empty() {
        super::note_via(state, Way::Hook, &first, false, "no such address").await;
        // 200 all the same: services retry anything else for days.
        return Ok(json!({ "delivered": 0 }));
    }
    let verdict = store::top_auth_verdict(&posted.raw);
    let mut delivered = 0;
    for address in &targets {
        inbound::deliver(state, address, &posted.raw, None, Some(&verdict)).await?;
        delivered += 1;
    }
    super::note_via(state, Way::Hook, &targets[0].address, true, "").await;
    Ok(json!({ "delivered": delivered }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit: src/mail/hooks.rs:parse:unbounded-recipient-extraction
    #[test]
    fn posted_recipients_are_bounded() {
        let mut list = Vec::new();
        for n in 0..10_000 {
            push(&mut list, &format!("u{n}@lufria.tech"));
        }
        assert_eq!(list.len(), crate::mail::MAX_RECIPIENTS);
    }

    #[test]
    fn raw_bodies_take_recipients_from_the_query() {
        let posted = parse(
            "message/rfc822",
            b"Subject: hi\r\n\r\nyo",
            Some("Dev@Lufria.tech"),
        )
        .unwrap();
        assert_eq!(posted.raw, b"Subject: hi\r\n\r\nyo");
        assert_eq!(posted.recipients, vec!["dev@lufria.tech"]);
        assert!(parse("message/rfc822", b"", None).is_err());
    }

    #[test]
    fn mailgun_and_sendgrid_fields_are_read() {
        let body = b"--XyZ\r\nContent-Disposition: form-data; name=\"recipient\"\r\n\r\ndev@lufria.tech\r\n--XyZ\r\nContent-Disposition: form-data; name=\"body-mime\"\r\n\r\nSubject: hi\r\n\r\nyo\r\n--XyZ--\r\n";
        let posted = parse("multipart/form-data; boundary=XyZ", body, None).unwrap();
        assert_eq!(posted.raw, b"Subject: hi\r\n\r\nyo");
        assert_eq!(posted.recipients, vec!["dev@lufria.tech"]);

        let body = b"--b\r\nContent-Disposition: form-data; name=\"envelope\"\r\n\r\n{\"to\":[\"a@lufria.tech\",\"b@lufria.tech\"],\"from\":\"x@y.com\"}\r\n--b\r\nContent-Disposition: form-data; name=\"email\"\r\n\r\nSubject: s\r\n\r\nbody\r\n--b--\r\n";
        let posted = parse("multipart/form-data; boundary=\"b\"", body, None).unwrap();
        assert_eq!(posted.raw, b"Subject: s\r\n\r\nbody");
        assert_eq!(posted.recipients, vec!["a@lufria.tech", "b@lufria.tech"]);

        let posted = parse(
            "application/x-www-form-urlencoded",
            b"recipient=dev%40lufria.tech&body-mime=Subject%3A+hi%0D%0A%0D%0Ayo",
            None,
        )
        .unwrap();
        assert_eq!(posted.raw, b"Subject: hi\r\n\r\nyo");
    }

    #[test]
    fn postmark_json_is_read() {
        let body = br#"{"OriginalRecipient":"Dev Team <dev@lufria.tech>","RawEmail":"Subject: hi\r\n\r\nyo"}"#;
        let posted = parse("application/json", body, None).unwrap();
        assert_eq!(posted.raw, b"Subject: hi\r\n\r\nyo");
        assert_eq!(posted.recipients, vec!["dev@lufria.tech"]);
    }

    #[test]
    fn keys_compare_whole() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "ab"));
    }
}
