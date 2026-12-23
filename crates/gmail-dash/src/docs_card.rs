use regex::Regex;
use scraper::{Html, Selector};
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocType {
    Docs,
    Sheets,
    Slides,
    Drive,
}

impl DocType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Docs => "Google Docs",
            Self::Sheets => "Google Sheets",
            Self::Slides => "Google Slides",
            Self::Drive => "Google Drive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsCommentEntry {
    pub author: String,
    pub body: String,
}

/// Structured card for Google Docs/Sheets/Slides comment or share notification emails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsCommentCard {
    pub file_id: String,
    pub comment_id: Option<String>,
    pub doc_url: String,
    pub doc_title: String,
    pub doc_type: DocType,
    pub quoted_passage: Option<String>,
    pub comments: Vec<DocsCommentEntry>,
    pub is_share_notification: bool,
}

/// Returns true if the `From` header matches Google Docs/Drive notification senders.
pub fn is_docs_notification(from: &str) -> bool {
    let lower = from.to_ascii_lowercase();
    lower.contains("comments-noreply@docs.google.com")
        || lower.contains("drive-shares-dm-noreply@google.com")
}

/// Parse a Google Docs/Sheets/Drive notification email into a `DocsCommentCard`.
pub fn parse_docs_card(
    from: &str,
    subject: &str,
    html: Option<&str>,
    plain: Option<&str>,
) -> Option<DocsCommentCard> {
    if !is_docs_notification(from) {
        return None;
    }

    let is_share_notification = from
        .to_ascii_lowercase()
        .contains("drive-shares-dm-noreply@google.com");

    let combined = format!(
        "{}\n{}",
        html.unwrap_or_default(),
        plain.unwrap_or_default()
    );
    let (doc_url, file_id, doc_type, comment_id) = extract_doc_link(&combined)?;

    let doc_title = clean_doc_title(subject);
    let (quoted_passage, comments) = if let Some(h) = html {
        extract_html_comment_details(h)
    } else {
        (None, Vec::new())
    };

    let (quoted_passage, comments) = if comments.is_empty() && quoted_passage.is_none() {
        if let Some(p) = plain {
            extract_plain_comment_details(p)
        } else {
            (quoted_passage, comments)
        }
    } else {
        (quoted_passage, comments)
    };

    Some(DocsCommentCard {
        file_id,
        comment_id,
        doc_url,
        doc_title,
        doc_type,
        quoted_passage,
        comments,
        is_share_notification,
    })
}

fn extract_doc_link(text: &str) -> Option<(String, String, DocType, Option<String>)> {
    static DOC_URL_RE: OnceLock<Regex> = OnceLock::new();
    let re = DOC_URL_RE.get_or_init(|| {
        Regex::new(
            r#"https://(?:docs|drive)\.google\.com/(?:(document|spreadsheets|presentation|file)/d/([A-Za-z0-9_-]+))[^\s"'<>]*"#,
        )
        .expect("valid docs url regex")
    });

    // Prefer a URL that includes `disco=` (comment thread ID) if multiple URLs exist
    let mut best: Option<(String, String, DocType, Option<String>)> = None;

    for caps in re.captures_iter(text) {
        let raw_url = caps.get(0)?.as_str().replace("&amp;", "&");
        let kind = caps.get(1)?.as_str();
        let file_id = caps.get(2)?.as_str().to_string();
        let doc_type = match kind {
            "document" => DocType::Docs,
            "spreadsheets" => DocType::Sheets,
            "presentation" => DocType::Slides,
            _ => DocType::Drive,
        };
        let comment_id = Url::parse(&raw_url).ok().and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "disco")
                .map(|(_, v)| v.into_owned())
        });

        let has_disco = comment_id.is_some();
        let candidate = (raw_url, file_id, doc_type, comment_id);
        if has_disco {
            return Some(candidate);
        }
        if best.is_none() {
            best = Some(candidate);
        }
    }

    best
}

fn clean_doc_title(subject: &str) -> String {
    let mut s = subject.trim().to_string();
    for prefix in ["Re: ", "RE: ", "Fwd: ", "FWD: "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
        }
    }
    for suffix in [
        " - Comment",
        " - Invitation to edit",
        " - Invitation to comment",
        " - Invitation to view",
    ] {
        if let Some(rest) = s.strip_suffix(suffix) {
            s = rest.trim().to_string();
        }
    }
    // Strip surrounding quotes if present (e.g. `"Q3 Roadmap"`)
    s = s.trim_matches('"').trim().to_string();
    if s.is_empty() {
        "Untitled Document".to_string()
    } else {
        s
    }
}

fn extract_html_comment_details(html: &str) -> (Option<String>, Vec<DocsCommentEntry>) {
    let doc = Html::parse_document(html);
    let mut quoted_passage: Option<String> = None;
    let mut comments: Vec<DocsCommentEntry> = Vec::new();

    // Quoted passage often appears in blockquote or styled quote div
    let quote_sel = Selector::parse("blockquote, [data-quoted-text]").expect("valid selector");
    for el in doc.select(&quote_sel) {
        let text = collapse_ws(&el.text().collect::<String>());
        if !text.is_empty() && quoted_passage.is_none() {
            quoted_passage = Some(text);
        }
    }

    // Comment entries: look for explicit author/body markers or structured comment rows
    let entry_sel =
        Selector::parse(".comment-entry, [data-comment-author]").expect("valid selector");
    for el in doc.select(&entry_sel) {
        if let Some(author) = el.value().attr("data-comment-author") {
            let body = collapse_ws(&el.text().collect::<String>());
            if !body.is_empty() {
                comments.push(DocsCommentEntry {
                    author: author.trim().to_string(),
                    body,
                });
            }
        }
    }

    // Generic Google Docs email HTML fallback: bold/strong author followed by paragraph/span text
    if comments.is_empty() {
        let strong_sel = Selector::parse("td, div").expect("valid selector");
        let b_sel = Selector::parse("b, strong").expect("valid selector");
        for container in doc.select(&strong_sel) {
            if container.select(&strong_sel).count() > 0 {
                continue; // leaf containers only
            }
            if let Some(author_el) = container.select(&b_sel).next() {
                let author = collapse_ws(&author_el.text().collect::<String>());
                let full = collapse_ws(&container.text().collect::<String>());
                if !author.is_empty() && full.len() > author.len() + 1 {
                    if let Some(rest) = full.strip_prefix(&author) {
                        let body = rest.trim_start_matches([':', ' ', '-']).trim().to_string();
                        if !body.is_empty()
                            && !author.eq_ignore_ascii_case("open")
                            && !body.to_ascii_lowercase().starts_with("open in")
                        {
                            comments.push(DocsCommentEntry { author, body });
                        }
                    }
                }
            }
        }
    }

    (quoted_passage, comments)
}

fn extract_plain_comment_details(plain: &str) -> (Option<String>, Vec<DocsCommentEntry>) {
    let mut quoted_passage = None;
    let mut comments = Vec::new();
    let lines: Vec<&str> = plain
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    for (i, line) in lines.iter().enumerate() {
        if line.starts_with('"')
            && line.ends_with('"')
            && line.len() > 2
            && quoted_passage.is_none()
        {
            quoted_passage = Some(line.trim_matches('"').to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix('>') {
            let q = rest.trim();
            if !q.is_empty() && quoted_passage.is_none() {
                quoted_passage = Some(q.to_string());
            }
            continue;
        }
        if let Some((author, body)) = line.split_once(':') {
            let a = author.trim();
            let b = body.trim();
            if !a.is_empty()
                && !b.is_empty()
                && !a.starts_with("http")
                && !a.eq_ignore_ascii_case("https")
                && a.split_whitespace().count() <= 4
                && i < lines.len()
            {
                comments.push(DocsCommentEntry {
                    author: a.to_string(),
                    body: b.to_string(),
                });
            }
        }
    }

    (quoted_passage, comments)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docs_comment_notification_with_file_id_and_disco() {
        let from = "Alice Example (Google Docs) <comments-noreply@docs.google.com>";
        let subject = "Re: Q3 Architecture Plan - Comment";
        let html = r#"
        <html><body>
          <blockquote>We should migrate the worker pool to async tasks.</blockquote>
          <div><strong>Alice Example</strong>: Looks great, can we benchmark first?</div>
          <a href="https://docs.google.com/document/d/1AbCdEfGhIjKlMnOpQrStUvWxYz/edit?disco=AAAABBBBCCC&usp=comment_email">Open in Docs</a>
        </body></html>
        "#;

        let card =
            parse_docs_card(from, subject, Some(html), None).expect("should parse docs card");
        assert_eq!(card.file_id, "1AbCdEfGhIjKlMnOpQrStUvWxYz");
        assert_eq!(card.comment_id.as_deref(), Some("AAAABBBBCCC"));
        assert_eq!(card.doc_type, DocType::Docs);
        assert_eq!(card.doc_title, "Q3 Architecture Plan");
        assert!(!card.is_share_notification);
        assert_eq!(
            card.quoted_passage.as_deref(),
            Some("We should migrate the worker pool to async tasks.")
        );
        assert_eq!(card.comments.len(), 1);
        assert_eq!(card.comments[0].author, "Alice Example");
        assert_eq!(
            card.comments[0].body,
            "Looks great, can we benchmark first?"
        );
    }

    #[test]
    fn parses_drive_share_notification() {
        let from = "Bob Example (via Google Drive) <drive-shares-dm-noreply@google.com>";
        let subject = "Budget 2026 - Invitation to edit";
        let plain = "Bob shared a spreadsheet with you:\nhttps://docs.google.com/spreadsheets/d/sheet12345_XYZ/edit";

        let card = parse_docs_card(from, subject, None, Some(plain)).expect("share card");
        assert_eq!(card.file_id, "sheet12345_XYZ");
        assert_eq!(card.comment_id, None);
        assert_eq!(card.doc_type, DocType::Sheets);
        assert_eq!(card.doc_title, "Budget 2026");
        assert!(card.is_share_notification);
    }

    #[test]
    fn ignores_non_docs_senders() {
        assert!(!is_docs_notification("alice@example.com"));
        assert!(parse_docs_card("alice@example.com", "Hello", None, Some("hi")).is_none());
    }
}
