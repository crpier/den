//! Explicit, bounded HTTP(S) reads for `:edit`.
use std::{io, time::Duration};

use crate::document::Document;
use url::Url;

const MAX_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn parse(input: &str) -> io::Result<Url> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid HTTP(S) URL");
    if !crate::document::is_web_url(input) || input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let mut url = Url::parse(input).map_err(|_| invalid())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Credentials in URLs are not supported",
        ));
    }
    url.set_fragment(None);
    Ok(url)
}

pub(super) async fn fetch(url: Url) -> io::Result<Document> {
    // Do not use user curl configuration, URL globbing, or non-web redirects.
    // HTTPS requests cannot redirect to HTTP. Do not include curl's stderr in
    // feedback: it could contain private URL query parameters.
    let redirects = if url.scheme() == "https" {
        "=https"
    } else {
        "=http,https"
    };
    let args = [
        "--disable",
        "--silent",
        "--globoff",
        "--location",
        "--max-redirs",
        "5",
        "--proto",
        "=http,https",
        "--proto-redir",
        redirects,
        "--disallow-username-in-url",
        "--max-time",
        "8",
        "--max-filesize",
        "2097152",
        "--write-out",
        "%{http_code}",
        "--url",
        url.as_str(),
    ];
    let directory = std::env::current_dir()?;
    let output = tokio::time::timeout(
        Duration::from_secs(9),
        super::subprocess::run("curl", &args, &directory, None, MAX_BYTES + 3),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Web request timed out"))?
    .map_err(io::Error::other)?;
    match output.status.code() {
        Some(0) => {}
        Some(28) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Web request timed out",
            ));
        }
        Some(63) => return Err(io::Error::other("Web document exceeds 2 MiB")),
        _ => {
            return Err(io::Error::other(format!(
                "Web request failed ({})",
                output.status
            )));
        }
    }
    let (body, status) = output
        .stdout
        .split_last_chunk::<3>()
        .ok_or_else(|| io::Error::other("Missing HTTP status"))?;
    if !matches!(status, [b'2', b'0'..=b'9', b'0'..=b'9']) {
        return Err(io::Error::other(format!(
            "HTTP {}",
            String::from_utf8_lossy(status)
        )));
    }
    let text = std::str::from_utf8(body)
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Web document is not UTF-8 text")
        })?;
    Ok(Document::from_web(text, url))
}
