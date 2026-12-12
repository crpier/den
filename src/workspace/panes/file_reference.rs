//! Explicit local and HTTP(S) references in Normal-mode document buffers.
use super::{Effect, OpenIntent, Path, PathBuf, Workspace};
use crate::document::{is_web_url, rendered_markdown::Source};
use url::Url;

pub(super) const MAX_REFERENCE_LINE: usize = 16 * 1024;

impl Workspace {
    pub(in crate::workspace) fn file_reference_available(&self) -> bool {
        let id = self.active_document_id();
        !self.is_terminal_buffer(id)
            && !self.is_explorer(id)
            && (self.document.read_only_reason().is_none()
                || self.document.rendered_markdown().is_some()
                || self.document.web_url().is_some())
    }

    pub(super) fn follow_file_reference(
        &mut self,
        with_line: bool,
        count: usize,
    ) -> Option<Effect> {
        if !self.file_reference_available() {
            return None;
        }
        if count > 1 {
            return self.reject_file_reference("File references do not take a count");
        }
        let reader = self.document.rendered_markdown();
        let link = reader.and_then(|rendered| rendered.link_at(self.view.cursor));
        if let Some(fragment) = link.and_then(|target| target.strip_prefix('#')) {
            let Some(offset) = reader.and_then(|reader| reader.anchor(fragment)) else {
                return self.reject_file_reference("No matching Markdown anchor");
            };
            let origin = self.current_location();
            self.land_at(offset);
            self.record_jump(origin);
            return None;
        }
        if self.document.is_pi() {
            return self.follow_pi_file_reference(with_line);
        }
        if let Some(target) = link {
            return self.open_reference(target.to_owned(), None, with_line, true);
        }
        let row = self.cursor_line();
        let start = self.document.line_start(row);
        let end = self.document.line_end(row);
        if end - start > MAX_REFERENCE_LINE {
            return self.reject_file_reference("Line is too long to follow a file reference");
        }
        let text = self.document.snapshot().byte_slice(start..end).to_string();
        let reference = match reference_at(&text, self.view.cursor - start, with_line) {
            Ok(reference) => reference,
            Err(error) => return self.reject_file_reference(error),
        };
        self.open_reference(reference.name, reference.position, with_line, false)
    }

    pub(super) fn open_reference(
        &mut self,
        name: String,
        position: Option<(usize, usize)>,
        with_line: bool,
        markdown_link: bool,
    ) -> Option<Effect> {
        if name.is_empty() || name.chars().any(char::is_control) {
            return self.reject_file_reference("Invalid file reference");
        }
        let reader = self.document.rendered_markdown();
        let web_base = self.document.web_snapshot_url();
        let pi_generation = if self.document.is_pi() {
            self.attached_pi_directory()
                .map(|(generation, _)| generation)
        } else {
            None
        };
        let mut intent = OpenIntent::FileReference {
            position,
            render: reader.is_some(),
            pi_generation,
            origin: self.lookup_origin(),
        };
        let web_target = if is_web_url(&name) {
            Some(Url::parse(&name))
        } else {
            web_base.map(|base| base.join(&name))
        };
        if let Some(target) = web_target {
            let url = match target {
                Ok(url) => url,
                Err(_) => return self.reject_file_reference("Invalid HTTP(S) file reference"),
            };
            if with_line && let Some(number) = url.fragment().and_then(|f| f.strip_prefix('L')) {
                let number = number.split_once("-L").map_or(number, |(first, _)| first);
                match parse_coordinate(number, "Invalid file reference line number") {
                    Ok(Some((target, _))) => {
                        if let OpenIntent::FileReference { position, .. } = &mut intent {
                            *position = Some((target, 0));
                        }
                    }
                    Ok(None) => {}
                    Err(error) => return self.reject_file_reference(error),
                }
            }
            let url = match crate::workspace::web::parse(url.as_str()) {
                Ok(url) => raw_github_url(url),
                Err(error) => return self.reject_file_reference(&error.to_string()),
            };
            return self.request_web_target(url, None, intent);
        }
        let local_base = match reader.map(|rendered| &rendered.source) {
            Some(Source::Local(path)) => Some(path.as_path()),
            _ => self.document.path(),
        };
        if markdown_link {
            let Some(path) = local_base.and_then(|base| local_markdown_target(base, &name)) else {
                return self.reject_file_reference("Expected a local or HTTP(S) file link");
            };
            return self.request_local_open(path, None, None, intent);
        }
        let path = if let Some(tail) = name.strip_prefix("~/") {
            let Some(home) = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            else {
                return self.reject_file_reference("Cannot resolve ~ without an absolute HOME");
            };
            // A repeated slash after ~/ still means a path inside HOME.
            home.join(tail.trim_start_matches('/'))
        } else {
            PathBuf::from(name)
        };
        let (path, fallback) = if let Some(parent) = local_base.and_then(Path::parent)
            && path.is_relative()
        {
            (parent.join(&path), Some(path))
        } else {
            (path, None)
        };
        self.request_local_open(path, fallback, None, intent)
    }

    pub(super) fn reject_file_reference(&mut self, reason: &str) -> Option<Effect> {
        self.message = reason.into();
        self.panes.rejected_navigation = true;
        None
    }
}

pub(super) fn reference_offset(document: &super::Document, line: usize, column: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;

    let line = line.min(document.line_count() - 1);
    let start = document.line_start(line);
    if column == 0 {
        return start;
    }
    let text = document.line(line);
    let mut cell = 0;
    for (byte, grapheme) in text.grapheme_indices(true) {
        cell += crate::editing::columns::cell_width(grapheme, cell);
        if cell > column {
            return start + byte;
        }
    }
    super::normal_offset(document, document.line_end(line))
}

fn local_markdown_target(base: &Path, target: &str) -> Option<PathBuf> {
    if target.is_empty()
        || target.starts_with(['#', '?'])
        || target.starts_with("//")
        || Url::parse(target).is_ok()
        || target.contains('\\')
        || target.chars().any(char::is_control)
    {
        return None;
    }
    let target = Url::from_file_path(base).ok()?.join(target).ok()?;
    target.to_file_path().ok()
}

fn raw_github_url(url: Url) -> Url {
    if url.host_str() != Some("github.com") || url.port().is_some() {
        return url;
    }
    let mut segments = url
        .path()
        .strip_prefix('/')
        .unwrap_or_default()
        .splitn(5, '/');
    let (Some(owner), Some(repo), Some("blob"), Some(reference), Some(file)) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return url;
    };
    if [owner, repo, reference, file]
        .iter()
        .any(|part| part.is_empty())
    {
        return url;
    }
    // Raw accepts both abbreviated SHAs and single-segment refs. Avoid a
    // separate GitHub API call or guessing where a slash-named branch ends.
    Url::parse(&format!(
        "https://raw.githubusercontent.com/{owner}/{repo}/{reference}/{file}"
    ))
    .unwrap_or(url)
}

pub(super) struct Reference {
    pub(super) name: String,
    pub(super) position: Option<(usize, usize)>, // zero-based line and display column
}

fn path_char(c: char) -> bool {
    // Common Unix paths and Unicode names; leave surrounding source/markup
    // delimiters out. A space can be included as `\ `.
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '/' | '.' | '-' | '_' | '+' | ',' | '#' | '$' | '%' | '~' | '='
        )
        || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())
}

fn token_char(c: char) -> bool {
    path_char(c) || matches!(c, ':' | '\\' | ';' | '!')
}

pub(super) fn reference_at(
    text: &str,
    cursor: usize,
    with_line: bool,
) -> Result<Reference, &'static str> {
    let mut chars = text.char_indices().peekable();
    while let Some((start, first)) = chars.find(|(_, c)| token_char(*c)) {
        let mut end = start + first.len_utf8();
        let mut escaped = first == '\\';
        let mut url = false;
        while let Some(&(i, c)) = chars.peek() {
            // Treat a URL as a single reference even with userinfo, a query,
            // or IPv6 brackets, so its tail can't become a local path.
            url |= c == ':' && text[i..].starts_with("://");
            if !(token_char(c)
                || escaped && c == ' '
                || url && !c.is_whitespace() && !matches!(c, '"' | '\'' | '`' | '<' | '>'))
            {
                break;
            }
            chars.next();
            end = i + c.len_utf8();
            escaped = c == '\\';
        }
        if cursor < end {
            return parse_reference(&text[start..end], &text[end..], with_line);
        }
    }
    Err("No file reference on this line")
}

pub(super) fn parse_reference(
    token: &str,
    after: &str,
    with_line: bool,
) -> Result<Reference, &'static str> {
    if is_web_url(token) {
        let mut name = token.trim_end_matches(['.', ',', ';', '!']);
        for (opening, closing) in [('(', ')'), ('[', ']'), ('{', '}')] {
            let unmatched = name
                .matches(closing)
                .count()
                .saturating_sub(name.matches(opening).count());
            for _ in 0..unmatched {
                let Some(trimmed) = name.strip_suffix(closing) else {
                    break;
                };
                name = trimmed;
            }
        }
        return Ok(Reference {
            name: name.into(),
            position: None,
        });
    }
    let (path, suffix) = match token.split_once(':') {
        Some((path, suffix))
            if suffix.is_empty() || suffix.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            (path, Some(suffix))
        }
        Some(_) => return Err("Expected a local filename, optionally followed by a line number"),
        None => (token, None),
    };
    let path = path.trim_end_matches(['.', ',', ';', '!']);
    let name = path.replace("\\ ", " ");
    if name.is_empty() || name.starts_with("//") || !name.chars().all(|c| path_char(c) || c == ' ')
    {
        return Err("Expected a local filename");
    }
    let position = if with_line {
        let after = after.trim_start();
        let number = match suffix {
            Some("") => after,
            Some(number) => number,
            None => after
                .strip_prefix([':', '@', '('])
                .or_else(|| after.strip_prefix("line "))
                .unwrap_or(after)
                .trim_start(),
        };
        match parse_coordinate(number, "Invalid file reference line number")? {
            Some((line, rest)) => {
                let column = match rest.strip_prefix(':') {
                    // A trailing colon can introduce diagnostic prose, not a column.
                    Some(text) if !text.is_empty() && !text.starts_with(char::is_whitespace) => {
                        const INVALID: &str = "Invalid file reference column";
                        parse_coordinate(text, INVALID)?.ok_or(INVALID)?.0
                    }
                    _ => 0,
                };
                Some((line, column))
            }
            None => None,
        }
    } else {
        None
    };
    Ok(Reference { name, position })
}

fn parse_coordinate<'a>(
    text: &'a str,
    invalid: &'static str,
) -> Result<Option<(usize, &'a str)>, &'static str> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return Ok(None);
    }
    if text[digits..].starts_with(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_')) {
        return Err(invalid);
    }
    text[..digits]
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .map(|number| Some((number, &text[digits..])))
        .ok_or(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_blob_urls_become_raw_without_an_api_lookup() {
        let blob =
            Url::parse("https://github.com/neovim/neovim/blob/7e1ae5115f/src/nvim/normal.c?view=1")
                .unwrap();
        assert_eq!(
            raw_github_url(blob).as_str(),
            "https://raw.githubusercontent.com/neovim/neovim/7e1ae5115f/src/nvim/normal.c"
        );
        let file = Url::parse("https://github.com/o/r/blob/main/docs/space%20here.md").unwrap();
        assert_eq!(
            raw_github_url(file).as_str(),
            "https://raw.githubusercontent.com/o/r/main/docs/space%20here.md"
        );
        for input in [
            "https://github.com/o/r/tree/main",
            "https://github.com.example/o/r/blob/main/x.c",
            "https://github.com/o/r/blob/",
        ] {
            let url = Url::parse(input).unwrap();
            assert_eq!(raw_github_url(url.clone()), url);
        }
    }
}
