use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::Utc;
use pulldown_cmark::{html, Options, Parser};
use rand::RngCore;

/// Outgoing email message ready to be formatted as RFC 2822 `multipart/alternative`.
#[derive(Debug, Clone, Default)]
pub struct OutgoingMessage {
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub markdown_body: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
}

/// Convert Markdown into HTML using `pulldown-cmark` with tables, strikethrough, and tasklists.
pub fn markdown_to_html(markdown: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(markdown, opts);
    let mut body_html = String::new();
    html::push_html(&mut body_html, parser);

    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body>{body_html}</body></html>"
    )
}

/// RFC 2047 MIME-encode header values containing non-ASCII characters (`=?UTF-8?B?...?=`).
pub fn encode_mime_header(value: &str) -> String {
    let sanitized = value.replace(['\r', '\n'], " ");
    if sanitized.is_ascii() {
        return sanitized;
    }
    let encoded = STANDARD.encode(sanitized.as_bytes());
    format!("=?UTF-8?B?{encoded}?=")
}

/// Build an RFC 2822 `multipart/alternative` message with `text/plain` and `text/html` parts.
pub fn build_raw_mime(msg: &OutgoingMessage) -> String {
    let mut rand_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut rand_bytes);
    let boundary = format!("----=_gmail_dash_{}", URL_SAFE_NO_PAD.encode(rand_bytes));
    build_raw_mime_with_boundary(msg, &boundary)
}

fn build_raw_mime_with_boundary(msg: &OutgoingMessage, boundary: &str) -> String {
    let mut out = String::new();

    out.push_str("MIME-Version: 1.0\r\n");
    out.push_str(&format!("Date: {}\r\n", Utc::now().to_rfc2822()));

    if let Some(ref from) = msg.from {
        if !from.trim().is_empty() {
            out.push_str(&format!(
                "From: {}\r\n",
                encode_address_list(std::slice::from_ref(from))
            ));
        }
    }
    if !msg.to.is_empty() {
        out.push_str(&format!("To: {}\r\n", encode_address_list(&msg.to)));
    }
    if !msg.cc.is_empty() {
        out.push_str(&format!("Cc: {}\r\n", encode_address_list(&msg.cc)));
    }
    if !msg.bcc.is_empty() {
        out.push_str(&format!("Bcc: {}\r\n", encode_address_list(&msg.bcc)));
    }

    out.push_str(&format!(
        "Subject: {}\r\n",
        encode_mime_header(&msg.subject)
    ));

    if let Some(ref in_reply_to) = msg.in_reply_to {
        let trimmed = in_reply_to.trim();
        if !trimmed.is_empty() {
            out.push_str(&format!("In-Reply-To: {trimmed}\r\n"));
        }
    }
    if !msg.references.is_empty() {
        let refs = msg
            .references
            .iter()
            .map(|r| r.trim())
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !refs.is_empty() {
            out.push_str(&format!("References: {refs}\r\n"));
        }
    }

    out.push_str(&format!(
        "Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n"
    ));

    // Part 1: text/plain
    out.push_str(&format!("--{boundary}\r\n"));
    out.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\n");
    out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    out.push_str(&wrap_base64(&STANDARD.encode(msg.markdown_body.as_bytes())));
    out.push_str("\r\n");

    // Part 2: text/html
    let rendered_html = markdown_to_html(&msg.markdown_body);
    out.push_str(&format!("--{boundary}\r\n"));
    out.push_str("Content-Type: text/html; charset=\"UTF-8\"\r\n");
    out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    out.push_str(&wrap_base64(&STANDARD.encode(rendered_html.as_bytes())));
    out.push_str("\r\n");

    out.push_str(&format!("--{boundary}--\r\n"));
    out
}

/// Base64url-encode (no padding) an RFC 2822 message for the Gmail API `raw` field.
pub fn encode_for_gmail_api(raw_rfc2822: &str) -> String {
    URL_SAFE_NO_PAD.encode(raw_rfc2822.as_bytes())
}

/// Convenience helper: build RFC 2822 MIME from Markdown and base64url-encode for Gmail API.
pub fn build_gmail_raw(msg: &OutgoingMessage) -> String {
    let mime = build_raw_mime(msg);
    encode_for_gmail_api(&mime)
}

fn encode_address_list(addresses: &[String]) -> String {
    addresses
        .iter()
        .map(|addr| encode_single_address_header(addr))
        .collect::<Vec<_>>()
        .join(", ")
}

fn encode_single_address_header(addr: &str) -> String {
    let trimmed = addr.trim().replace(['\r', '\n'], " ");
    if trimmed.is_ascii() {
        return trimmed;
    }
    if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if lt < gt {
            let display = trimmed[..lt].trim().trim_matches('"');
            let email = trimmed[lt..=gt].trim();
            if !display.is_empty() {
                return format!("{} {email}", encode_mime_header(display));
            }
        }
    }
    encode_mime_header(&trimmed)
}

fn wrap_base64(encoded: &str) -> String {
    encoded
        .as_bytes()
        .chunks(76)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_multipart_alternative_mime_with_reply_headers_and_utf8() {
        let msg = OutgoingMessage {
            from: Some("José García <jose@example.com>".to_string()),
            to: vec!["alice@example.com".to_string()],
            cc: vec!["bob@example.com".to_string()],
            bcc: vec!["audit@example.com".to_string()],
            subject: "Re: Café & Roadmap 🚀".to_string(),
            markdown_body: "Hello **Alice**,\n\n- Item 1\n- Item 2\n".to_string(),
            in_reply_to: Some("<msg-1@example.com>".to_string()),
            references: vec![
                "<msg-0@example.com>".to_string(),
                "<msg-1@example.com>".to_string(),
            ],
        };

        let raw = build_raw_mime_with_boundary(&msg, "test-boundary-123");
        assert!(raw.contains("MIME-Version: 1.0\r\n"));
        assert!(raw.contains("To: alice@example.com\r\n"));
        assert!(raw.contains("Cc: bob@example.com\r\n"));
        assert!(raw.contains("Bcc: audit@example.com\r\n"));
        assert!(raw.contains("Subject: =?UTF-8?B?"));
        assert!(raw.contains("From: =?UTF-8?B?"));
        assert!(raw.contains("<jose@example.com>\r\n"));
        assert!(raw.contains("In-Reply-To: <msg-1@example.com>\r\n"));
        assert!(raw.contains("References: <msg-0@example.com> <msg-1@example.com>\r\n"));
        assert!(raw.contains("Content-Type: multipart/alternative; boundary=\"test-boundary-123\""));
        assert!(raw.contains("Content-Type: text/plain; charset=\"UTF-8\""));
        assert!(raw.contains("Content-Type: text/html; charset=\"UTF-8\""));

        let html = markdown_to_html(&msg.markdown_body);
        assert!(html.contains("<strong>Alice</strong>"));
        assert!(html.contains("<li>Item 1</li>"));

        let gmail_raw = encode_for_gmail_api(&raw);
        let decoded = URL_SAFE_NO_PAD.decode(&gmail_raw).expect("valid base64url");
        assert_eq!(String::from_utf8(decoded).unwrap(), raw);
    }
}
