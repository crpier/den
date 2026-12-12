//! Bundled Tree-sitter grammars and revision-keyed highlighting for visible documents.
use crate::{
    document::{
        Document, Splice,
        rendered_markdown::{CodeFence, MarkdownHeading, source_headings_in},
    },
    lsp::{SemanticRequest, SemanticResponse, Source},
    workspace::DocumentId,
};
use crop::Rope;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, OnceLock, atomic::AtomicUsize},
    time::{Duration, Instant},
};
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

#[cfg(test)]
#[path = "syntax/todo_tests.rs"]
mod todo_tests;

const MAX_BYTES: usize = 512 * 1024;
pub(crate) const MAX_SPANS: usize = 65_536;
const SEMANTIC_DEBOUNCE: Duration = Duration::from_millis(120);
pub(crate) const TODO_TAGS: &str = "TODO|FIXME|HACK|NOTE|BUG|XXX";

// Tree-sitter Highlight 0.25 excludes even unnamed child nodes by default.
// The inline grammar needs those tokens to see emphasis and link delimiters.
const MARKDOWN_INJECTIONS: &str = r#"
  ((inline) @injection.content
    (#set! injection.language "markdown_inline")
    (#set! injection.include-children))
  ((fenced_code_block
    (info_string (language) @injection.language)
    (code_fence_content) @injection.content)
    (#set! injection.include-children))
"#;

// The highlighter takes the last applicable capture on a node. Put the more
// specific JSON key capture after the generic string capture.
const JSON_HIGHLIGHTS: &str = r#"
    (string) @string
    (pair key: (string) @property)
    (number) @number
    [(true) (false) (null)] @constant
    (escape_sequence) @escape
    (comment) @comment
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Keyword,
    Conditional,
    Comment,
    Todo,
    String,
    Literal,
    Function,
    Type,
    Operator,
    Attribute,
    Punctuation,
    Property,
    Parameter,
    Receiver,
    Interpolation,
    Plain,
    EnumMember,
    Module,
    Emphasis,
    Strong,
    QuickfixPath,
    QuickfixLocation,
}

const CAPTURES: &[(&str, Role)] = &[
    ("keyword", Role::Keyword),
    ("den.python.conditional", Role::Conditional),
    ("conditional", Role::Keyword),
    ("repeat", Role::Keyword),
    ("comment", Role::Comment),
    ("string", Role::String),
    ("escape", Role::Literal),
    ("string.escape", Role::Literal),
    ("constant", Role::Literal),
    ("boolean", Role::Literal),
    ("number", Role::Literal),
    ("function", Role::Function),
    ("method", Role::Function),
    ("constructor", Role::Type),
    ("type", Role::Type),
    ("operator", Role::Operator),
    ("keyword.operator", Role::Operator),
    ("attribute", Role::Attribute),
    ("tag", Role::Type),
    ("tag.delimiter", Role::Punctuation),
    ("preproc", Role::Attribute),
    ("label", Role::Attribute),
    ("punctuation", Role::Punctuation),
    ("property", Role::Property),
    ("field", Role::Property),
    ("den.python.parameter", Role::Parameter),
    ("den.python.receiver", Role::Receiver),
    ("den.python.interpolation", Role::Interpolation),
    ("den.python.plain", Role::Plain),
    ("variable.builtin", Role::Literal),
    ("text.title", Role::Function),
    ("text.literal", Role::String),
    ("text.uri", Role::Property),
    ("text.reference", Role::Property),
    ("text.emphasis", Role::Emphasis),
    ("text.strong", Role::Strong),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    Rust,
    Python,
    Lua,
    Markdown,
    MarkdownInline,
    Toml,
    Json,
    Yaml,
    Bash,
    Dockerfile,
    JavaScript,
    TypeScript,
    Tsx,
    AngularHtml,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FenceLanguage(Language);

impl FenceLanguage {
    pub(crate) fn parse(tag: &str) -> Option<Self> {
        Some(Self(match tag.to_ascii_lowercase().as_str() {
            "rust" | "rs" => Language::Rust,
            "python" | "py" => Language::Python,
            "lua" => Language::Lua,
            "toml" => Language::Toml,
            "json" | "jsonc" => Language::Json,
            "yaml" | "yml" => Language::Yaml,
            "shell" | "sh" | "bash" => Language::Bash,
            "dockerfile" | "docker" => Language::Dockerfile,
            "javascript" | "js" | "jsx" => Language::JavaScript,
            "typescript" | "ts" => Language::TypeScript,
            "tsx" => Language::Tsx,
            "angular-html" => Language::AngularHtml,
            _ => return None,
        }))
    }
}

impl Language {
    fn for_path(path: &Path) -> Option<Self> {
        match path.file_name().and_then(|name| name.to_str()) {
            Some("Cargo.lock" | "uv.lock") => return Some(Self::Toml),
            Some("Dockerfile") => return Some(Self::Dockerfile),
            _ => {}
        }
        match path.extension()?.to_str()? {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "lua" => Some(Self::Lua),
            "md" | "markdown" => Some(Self::Markdown),
            "toml" => Some(Self::Toml),
            "json" | "jsonc" => Some(Self::Json),
            "yaml" | "yml" => Some(Self::Yaml),
            "sh" | "bash" => Some(Self::Bash),
            "js" | "jsx" => Some(Self::JavaScript),
            "ts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "html" if crate::angular::named_template(path) => Some(Self::AngularHtml),
            _ => None,
        }
    }

    fn for_source(path: &Path, text: impl FnOnce() -> Rope) -> Option<Self> {
        Self::for_path(path).or_else(|| {
            if path.extension().is_some() {
                return None;
            }
            let text = text();
            if text.line_len() == 0 {
                return None;
            }
            let first = text.line(0);
            // Avoid copying a large first line into the renderer for unknown files.
            if first.byte_len() > 256 {
                return None;
            }
            shell_shebang(&first.to_string()).then_some(Self::Bash)
        })
    }

    fn markdown_injection<'a>(name: &str) -> Option<&'a HighlightConfiguration> {
        // Only bundled languages with no further injections are eligible.
        match name {
            "markdown_inline" => Self::MarkdownInline,
            "rust" | "rs" => Self::Rust,
            "python" | "py" => Self::Python,
            "lua" => Self::Lua,
            "toml" => Self::Toml,
            _ => return None,
        }
        .config()
    }

    fn config(self) -> Option<&'static HighlightConfiguration> {
        static RUST: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static PYTHON: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static LUA: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static MARKDOWN: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static MARKDOWN_INLINE: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static TOML: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static JSON: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static YAML: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static BASH: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static DOCKERFILE: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static JAVASCRIPT: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static TYPESCRIPT: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static TSX: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        static ANGULAR: OnceLock<Option<HighlightConfiguration>> = OnceLock::new();
        let (cache, name, language, highlights, injections, locals) = match self {
            Self::JavaScript | Self::TypeScript | Self::Tsx => {
                use tree_sitter_javascript as js;
                use tree_sitter_typescript as ts;
                let (cache, name, language) = match self {
                    Self::JavaScript => (&JAVASCRIPT, "javascript", js::LANGUAGE),
                    Self::TypeScript => (&TYPESCRIPT, "typescript", ts::LANGUAGE_TYPESCRIPT),
                    _ => (&TSX, "tsx", ts::LANGUAGE_TSX),
                };
                return cache
                    .get_or_init(|| {
                        let mut highlights = js::HIGHLIGHT_QUERY.to_owned();
                        let mut locals = js::LOCALS_QUERY.to_owned();
                        if self != Self::JavaScript {
                            highlights.push_str(ts::HIGHLIGHTS_QUERY);
                            locals.push_str(ts::LOCALS_QUERY);
                        }
                        if self != Self::TypeScript {
                            highlights.push_str(js::JSX_HIGHLIGHT_QUERY);
                        }
                        let mut config = HighlightConfiguration::new(
                            language.into(),
                            name,
                            &highlights,
                            "",
                            &locals,
                        )
                        .ok()?;
                        config
                            .configure(&CAPTURES.iter().map(|(name, _)| *name).collect::<Vec<_>>());
                        Some(config)
                    })
                    .as_ref();
            }
            Self::AngularHtml => (
                &ANGULAR,
                "angular_html",
                tree_sitter_angular_html::LANGUAGE,
                tree_sitter_angular_html::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
            Self::Rust => (
                &RUST,
                "rust",
                tree_sitter_rust::LANGUAGE,
                tree_sitter_rust::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
            Self::Python => {
                return PYTHON
                    .get_or_init(|| {
                        let highlights = [
                            tree_sitter_python::HIGHLIGHTS_QUERY,
                            include_str!("syntax/python.scm"),
                        ]
                        .join("\n");
                        let mut config = HighlightConfiguration::new(
                            tree_sitter_python::LANGUAGE.into(),
                            "python",
                            &highlights,
                            "",
                            "",
                        )
                        .ok()?;
                        config
                            .configure(&CAPTURES.iter().map(|(name, _)| *name).collect::<Vec<_>>());
                        Some(config)
                    })
                    .as_ref();
            }
            Self::Lua => (
                &LUA,
                "lua",
                tree_sitter_lua::LANGUAGE,
                tree_sitter_lua::HIGHLIGHTS_QUERY,
                "",
                tree_sitter_lua::LOCALS_QUERY,
            ),
            Self::Markdown => (
                &MARKDOWN,
                "markdown",
                tree_sitter_md::LANGUAGE,
                tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
                MARKDOWN_INJECTIONS,
                "",
            ),
            Self::MarkdownInline => (
                &MARKDOWN_INLINE,
                "markdown_inline",
                tree_sitter_md::INLINE_LANGUAGE,
                tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
                "",
                "",
            ),
            Self::Toml => (
                &TOML,
                "toml",
                tree_sitter_toml_ng::LANGUAGE,
                tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
            Self::Json => (
                &JSON,
                "json",
                tree_sitter_json::LANGUAGE,
                JSON_HIGHLIGHTS,
                "",
                "",
            ),
            Self::Yaml => (
                &YAML,
                "yaml",
                tree_sitter_yaml::LANGUAGE,
                tree_sitter_yaml::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
            Self::Bash => (
                &BASH,
                "bash",
                tree_sitter_bash::LANGUAGE,
                tree_sitter_bash::HIGHLIGHT_QUERY,
                "",
                "",
            ),
            Self::Dockerfile => (
                &DOCKERFILE,
                "dockerfile",
                tree_sitter_containerfile::LANGUAGE,
                tree_sitter_containerfile::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        };
        cache
            .get_or_init(|| {
                let adjusted;
                let highlights = if self == Self::Dockerfile {
                    // The upstream spell-check capture would mask @comment on the same node.
                    adjusted = highlights.replace(" @spell", "");
                    &adjusted
                } else {
                    highlights
                };
                let mut config = HighlightConfiguration::new(
                    language.into(),
                    name,
                    highlights,
                    injections,
                    locals,
                )
                .ok()?;
                config.configure(&CAPTURES.iter().map(|(name, _)| *name).collect::<Vec<_>>());
                Some(config)
            })
            .as_ref()
    }
}

fn shell_shebang(line: &str) -> bool {
    let Some(line) = line.strip_prefix("#!") else {
        return false;
    };
    let mut words = line.split_ascii_whitespace();
    let Some(path) = words.next().filter(|word| word.starts_with('/')) else {
        return false;
    };
    let name = path.rsplit('/').next().unwrap_or_default();
    let shell = if name == "env" {
        match words.next() {
            Some("-S") => words.next().unwrap_or_default(),
            Some(command) => command,
            None => return false,
        }
    } else {
        name
    };
    matches!(shell, "sh" | "bash" | "dash" | "ash")
}

#[derive(Debug)]
pub(crate) struct Span {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) role: Role,
}

#[derive(Default)]
pub(crate) struct Layers<'a> {
    pub(crate) syntax: &'a [Span],
    pub(crate) semantic: &'a [Span],
}

impl Layers<'_> {
    pub(crate) fn role_at(&self, offset: usize) -> Option<Role> {
        let syntax = role_at(self.syntax, offset);
        let semantic = role_at(self.semantic, offset);
        match (syntax, semantic) {
            (Some(Role::Todo), _) | (Some(Role::Function), Some(Role::Receiver)) => syntax,
            _ => semantic.or(syntax),
        }
    }
}

pub(crate) fn preview_highlights(path: &Path, text: &Rope) -> Vec<Span> {
    Language::for_source(path, || text.clone())
        .and_then(|language| highlight(language, &text.to_string(), &AtomicUsize::new(0)))
        .unwrap_or_default()
}

/// Result-list snippets are already captured source lines, not file reads.
pub(crate) fn snippet_highlights(path: &Path, text: &str) -> Vec<Span> {
    Language::for_path(path)
        .and_then(|language| highlight(language, text, &AtomicUsize::new(0)))
        .unwrap_or_default()
}

fn highlight(language: Language, text: &str, cancel: &AtomicUsize) -> Option<Vec<Span>> {
    let mut highlighter = Highlighter::new();
    let mut stack = Vec::new();
    let mut spans = Vec::<Span>::new();
    for event in highlighter
        .highlight(
            language.config()?,
            text.as_bytes(),
            Some(cancel),
            Language::markdown_injection,
        )
        .ok()?
    {
        match event.ok()? {
            HighlightEvent::HighlightStart(h) => stack.push(CAPTURES[h.0].1),
            HighlightEvent::HighlightEnd => {
                stack.pop();
            }
            HighlightEvent::Source { start, end } if start < end => {
                if let Some(&role) = stack.last() {
                    if let Some(last) = spans.last_mut()
                        && last.end == start
                        && last.role == role
                    {
                        last.end = end;
                    } else if spans.len() < MAX_SPANS {
                        spans.push(Span { start, end, role });
                    } else {
                        return None;
                    }
                }
            }
            HighlightEvent::Source { .. } => {}
        }
    }
    decorate_todo_tags(spans, text)
}

fn decorate_todo_tags(spans: Vec<Span>, text: &str) -> Option<Vec<Span>> {
    if !spans.iter().any(|span| span.role == Role::Comment) {
        return Some(spans);
    }
    let mut decorated = Vec::with_capacity(spans.len());
    let tags: Vec<_> = TODO_TAGS.split('|').collect();
    let word = |c: char| c == '_' || c.is_alphanumeric();
    for mut span in spans {
        if span.role == Role::Comment {
            let mut words = text[span.start..span.end].char_indices().peekable();
            let base = span.start;
            while let Some((offset, ch)) = words.next() {
                if !word(ch) {
                    continue;
                }
                let start = base + offset;
                while words.next_if(|&(_, ch)| word(ch)).is_some() {}
                let end = words.peek().map_or(span.end, |&(offset, _)| base + offset);
                if !tags.contains(&&text[start..end]) {
                    continue;
                }
                if start > span.start {
                    decorated.push(Span {
                        start: span.start,
                        end: start,
                        role: Role::Comment,
                    });
                }
                decorated.push(Span {
                    start,
                    end,
                    role: Role::Todo,
                });
                span.start = end;
                if decorated.len() > MAX_SPANS {
                    return None;
                }
            }
        }
        if span.start < span.end {
            decorated.push(span);
        }
        if decorated.len() > MAX_SPANS {
            return None;
        }
    }
    Some(decorated)
}

/// Jumps use the same comment captures as highlighting, on the live buffer
/// rather than the potentially older spans still displayed during an edit.
pub(crate) fn todo_offsets(document: &Document) -> Vec<usize> {
    let Some(language) = document
        .source_path()
        .filter(|_| document.len() <= MAX_BYTES)
        .and_then(|path| Language::for_source(path, || document.snapshot()))
    else {
        return Vec::new();
    };
    highlight(
        language,
        &document.snapshot().to_string(),
        &AtomicUsize::new(0),
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|span| (span.role == Role::Todo).then_some(span.start))
    .collect()
}

pub(crate) fn role_at(spans: &[Span], offset: usize) -> Option<Role> {
    let span = spans.get(spans.partition_point(|span| span.end <= offset))?;
    (span.start <= offset).then_some(span.role)
}

/// Preserve the visible colors of surviving bytes, without coloring newly
/// inserted text or applying any offset from an obsolete worker response.
fn remap_spans(spans: &mut Vec<Span>, edit: Splice) {
    let old_end = edit.start + edit.removed;
    let new_end = edit.start + edit.inserted;
    let first = spans.partition_point(|span| span.end <= edit.start);
    let after = spans.partition_point(|span| span.start < old_end);
    for span in &mut spans[after..] {
        span.start = span.start - edit.removed + edit.inserted;
        span.end = span.end - edit.removed + edit.inserted;
    }
    if first == after {
        return;
    }
    let left = (spans[first].start < edit.start).then(|| Span {
        start: spans[first].start,
        end: edit.start,
        role: spans[first].role,
    });
    let last = &spans[after - 1];
    let room = spans.len() - (after - first) + usize::from(left.is_some()) < MAX_SPANS;
    let right = (last.end > old_end && room).then(|| Span {
        start: new_end,
        end: last.end - edit.removed + edit.inserted,
        role: last.role,
    });
    spans.splice(first..after, left.into_iter().chain(right));
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    id: DocumentId,
    revision: u64,
    kind: SyntaxKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyntaxKind {
    File(Language),
    Fences,
}

pub struct Request {
    key: Key,
    text: Rope,
    fences: Option<Arc<[CodeFence]>>,
}
pub struct Response {
    key: Key,
    spans: Vec<Span>,
    markdown_headings: Option<Vec<MarkdownHeading>>,
}

impl Request {
    pub fn run(self, cancel: &AtomicUsize) -> Response {
        let text = self.text.to_string();
        let markdown_headings = match self.key.kind {
            SyntaxKind::File(Language::Markdown) => source_headings_in(&text).ok(),
            _ => None,
        };
        let spans = match self.key.kind {
            SyntaxKind::File(language) => highlight(language, &text, cancel),
            SyntaxKind::Fences => self
                .fences
                .as_deref()
                .and_then(|fences| highlight_fences(&text, fences, cancel)),
        }
        .unwrap_or_default();
        Response {
            key: self.key,
            spans,
            markdown_headings,
        }
    }
}

fn highlight_fences(text: &str, fences: &[CodeFence], cancel: &AtomicUsize) -> Option<Vec<Span>> {
    let mut spans = Vec::new();
    for fence in fences {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return None;
        }
        let code = text.get(fence.range.clone())?;
        if let Some(colors) = highlight(fence.language.0, code, cancel) {
            if colors.len() > MAX_SPANS - spans.len() {
                break;
            }
            let base = fence.range.start;
            spans.extend(colors.into_iter().map(|span| Span {
                start: base + span.start,
                end: base + span.end,
                role: span.role,
            }));
        }
    }
    Some(spans)
}

struct Entry {
    key: Key,
    pending: Option<Request>,
    spans: Vec<Span>,
    markdown_headings: Option<Vec<MarkdownHeading>>,
    semantic: Option<SemanticLayer>,
    visible: bool,
}

struct SemanticLayer {
    source: Source,
    due: Option<Instant>,
    last_request: Option<Instant>,
    spans: Vec<Span>,
}

impl SemanticLayer {
    fn new(source: Source) -> Self {
        Self {
            source,
            due: Some(Instant::now()),
            last_request: None,
            spans: Vec::new(),
        }
    }
}

/// Retains only visible documents. Two panes on one document share their syntax spans.
#[derive(Default)]
pub struct Syntax {
    entries: BTreeMap<DocumentId, Entry>,
    last_started: Option<DocumentId>,
}

impl Syntax {
    pub(crate) fn observe(&mut self, id: DocumentId, doc: &Document) -> Layers<'_> {
        let fences = doc.rendered_markdown().map(|rendered| &rendered.fences);
        let kind = if doc.len() > MAX_BYTES {
            None
        } else if let Some(fences) = fences {
            (!fences.is_empty()).then_some(SyntaxKind::Fences)
        } else if doc.is_pi_draft() {
            Some(SyntaxKind::File(Language::Markdown))
        } else {
            doc.source_path()
                .and_then(|path| Language::for_source(path, || doc.snapshot()))
                .map(SyntaxKind::File)
        };
        let Some(kind) = kind else {
            self.entries.remove(&id);
            return Layers::default();
        };
        let key = Key {
            id,
            revision: doc.revision(),
            kind,
        };
        let request = || Request {
            key,
            text: doc.snapshot(),
            fences: fences.cloned(),
        };
        let new_entry = || Entry {
            key,
            pending: Some(request()),
            spans: Vec::new(),
            markdown_headings: None,
            semantic: Source::from_document(doc).map(SemanticLayer::new),
            visible: true,
        };
        let entry = self.entries.entry(id).or_insert_with(new_entry);
        if entry.key != key {
            let mut semantic = Source::from_document(doc).map(SemanticLayer::new);
            if let Some(layer) = &mut semantic {
                layer.due = Some(Instant::now() + SEMANTIC_DEBOUNCE);
            }
            if let Some(edits) = doc
                .edits_since(entry.key.revision)
                .filter(|_| entry.key.kind == kind && matches!(kind, SyntaxKind::File(_)))
            {
                if let (Some(old), Some(new)) = (&mut entry.semantic, &mut semantic) {
                    new.spans = std::mem::take(&mut old.spans);
                }
                for edit in edits {
                    remap_spans(&mut entry.spans, edit);
                    if let Some(layer) = &mut semantic {
                        remap_spans(&mut layer.spans, edit);
                    }
                }
            } else {
                entry.spans.clear();
            }
            entry.semantic = semantic;
            entry.markdown_headings = None;
            entry.key = key;
            entry.pending = Some(request());
        }
        entry.visible = true;
        Layers {
            syntax: &entry.spans,
            semantic: entry.semantic.as_ref().map_or(&[], |layer| &layer.spans),
        }
    }

    pub(crate) fn markdown_headings(
        &self,
        id: DocumentId,
        revision: u64,
    ) -> Option<&[MarkdownHeading]> {
        let entry = self.entries.get(&id)?;
        (entry.key.revision == revision).then_some(())?;
        entry.markdown_headings.as_deref()
    }

    pub fn refresh_semantics(&mut self, supports: impl Fn(&Path) -> bool) {
        self.refresh_semantics_at(Instant::now(), supports);
    }

    fn refresh_semantics_at(&mut self, now: Instant, supports: impl Fn(&Path) -> bool) {
        for layer in self
            .entries
            .values_mut()
            .filter_map(|entry| entry.semantic.as_mut())
        {
            if supports(&layer.source.path) {
                // Don't add latency to a server refresh unless requests are already
                // arriving in a burst. In particular, keep an edit's existing debounce.
                layer.due.get_or_insert_with(|| {
                    layer
                        .last_request
                        .map_or(now, |last| now.max(last + SEMANTIC_DEBOUNCE))
                });
            }
        }
    }

    pub fn semantic_is_current(&self, (id, revision): (DocumentId, u64)) -> bool {
        self.entries
            .get(&id)
            .and_then(|entry| entry.semantic.as_ref())
            .is_some_and(|layer| layer.source.revision == revision)
    }

    pub fn semantic_deadline(&self, supports: impl Fn(&Path) -> bool) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|entry| {
                let layer = entry.semantic.as_ref()?;
                layer.due.filter(|_| supports(&layer.source.path))
            })
            .min()
    }

    pub fn next_semantic_request(
        &mut self,
        supports: impl Fn(&Path) -> bool,
    ) -> Option<SemanticRequest> {
        let now = Instant::now();
        let (id, layer) = self
            .entries
            .iter_mut()
            .filter_map(|(&id, entry)| {
                let layer = entry.semantic.as_mut()?;
                let due = layer.due?;
                (due <= now && supports(&layer.source.path)).then_some((due, id, layer))
            })
            .min_by_key(|(due, _, _)| *due)
            .map(|(_, id, layer)| (id, layer))?;
        layer.due = None;
        layer.last_request = Some(now);
        Some(SemanticRequest {
            id,
            source: layer.source.clone(),
        })
    }

    pub fn finish_semantic(&mut self, response: SemanticResponse) {
        if let Some(layer) = self
            .entries
            .get_mut(&response.id)
            .and_then(|entry| entry.semantic.as_mut())
            && layer.source.revision == response.revision
        {
            if let Some(spans) = response.spans {
                layer.spans = spans;
                layer.due = None;
            } else {
                layer.due = Some(Instant::now() + SEMANTIC_DEBOUNCE);
            }
        }
    }

    pub(crate) fn end_frame(&mut self) {
        self.entries
            .retain(|_, entry| std::mem::take(&mut entry.visible));
    }

    /// At most one request is dispatched at a time by the frontend's event loop.
    pub fn next_request(&mut self) -> Option<Request> {
        let entry = self
            .entries
            .values_mut()
            .filter(|entry| entry.pending.is_some())
            .min_by_key(|entry| {
                (
                    self.last_started.is_some_and(|last| entry.key.id <= last),
                    entry.key.id,
                )
            })?;
        self.last_started = Some(entry.key.id);
        entry.pending.take()
    }

    pub fn finish(&mut self, response: Response) {
        if let Some(entry) = self.entries.get_mut(&response.key.id)
            && entry.key == response.key
        {
            // If the document was hidden and shown again during this request,
            // this matching response also satisfies its newly queued request.
            entry.pending = None;
            entry.spans = response.spans;
            entry.markdown_headings = response.markdown_headings;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_grammars_produce_highlights_without_runtime_assets() {
        for (language, text, string) in [
            (Language::Rust, "fn hello() { let s = \"世界\"; }", "世界"),
            (
                Language::Python,
                "def hello():\r\n    return '世界'",
                "世界",
            ),
            (Language::Lua, "local s = '世界'", "世界"),
            (
                Language::JavaScript,
                "const s = <Tag value='世界' />;",
                "世界",
            ),
            (Language::TypeScript, "const s: string = '世界';", "世界"),
            (
                Language::Tsx,
                "const s: Node = <Tag value='世界' />;",
                "世界",
            ),
        ] {
            let spans = highlight(language, text, &AtomicUsize::new(0))
                .expect("valid bundled grammar and query");
            assert_eq!(role_at(&spans, 0), Some(Role::Keyword));
            assert_eq!(
                role_at(&spans, text.find(string).unwrap()),
                Some(Role::String)
            );
        }
    }

    #[test]
    fn angular_component_template_highlights_tags_control_flow_and_bindings() {
        let text =
            "@if (ready) {<button (click)=\"pick()\" [disabled]=\"busy\">{{ name() }}</button>}";
        let language = Language::for_path(Path::new("app.component.html")).unwrap();
        assert_eq!(Language::for_path(Path::new("index.html")), None);
        let spans = highlight(language, text, &AtomicUsize::new(0)).unwrap();
        for (token, role) in [
            ("@if", Role::Keyword),
            ("button", Role::Type),
            ("click", Role::Function),
            ("disabled", Role::Property),
            ("name", Role::Function),
        ] {
            assert_eq!(
                role_at(&spans, text.find(token).unwrap()),
                Some(role),
                "{token}"
            );
        }
    }

    #[test]
    fn web_document_uses_the_same_syntax_as_a_local_file() {
        let web = Document::from_web(
            "interface Agent { name: string }",
            url::Url::parse("https://example.test/agent.ts?download=.md").unwrap(),
        );
        assert!(web.path().is_none());
        let language = Language::for_source(web.source_path().unwrap(), || web.snapshot());
        assert_eq!(language, Language::for_path(Path::new("agent.ts")));
        let spans = highlight(
            language.unwrap(),
            &web.snapshot().to_string(),
            &AtomicUsize::new(0),
        )
        .unwrap();
        assert_eq!(role_at(&spans, 0), Some(Role::Keyword));
        assert_eq!(role_at(&spans, 10), Some(Role::Type));
    }

    #[test]
    fn pathless_pi_draft_uses_markdown_source_syntax() {
        let source = "# Heading\n\n**bold** and `code`\n";
        let document = Document::from_pi_draft(source);
        let mut syntax = Syntax::default();
        let id = crate::workspace::Workspace::new(Document::from_text("")).active_document_id();
        syntax.observe(id, &document);
        let response = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
        syntax.finish(response);
        let layers = syntax.observe(id, &document);
        assert_eq!(
            role_at(layers.syntax, source.find("bold").unwrap()),
            Some(Role::Strong)
        );
        assert_eq!(
            role_at(layers.syntax, source.find("code").unwrap()),
            Some(Role::String)
        );
        assert!(document.path().is_none() && document.rendered_markdown().is_none());
        assert_eq!(document.snapshot().to_string(), source);
    }

    #[test]
    fn markdown_highlights_blocks_inline_markup_and_bundled_code_fences() {
        let text = "# Heading\n\nA *phrase*, **strong text**, `inline code`, and [link](https://example.org).\n\n```rust\nfn main() {}\n```\n\n```unknown\nfn stays_literal() {}\n```\n";
        let language = Language::for_path(Path::new("README.md")).unwrap();
        assert_eq!(
            Language::for_path(Path::new("notes.markdown")),
            Some(language)
        );
        let spans = highlight(language, text, &AtomicUsize::new(0)).unwrap();
        for (needle, role) in [
            ("Heading", Role::Function),
            ("phrase", Role::Emphasis),
            ("strong text", Role::Strong),
            ("inline code", Role::String),
            ("https://example.org", Role::Property),
            ("fn main", Role::Keyword),
            ("fn stays_literal", Role::String),
        ] {
            assert_eq!(
                role_at(&spans, text.find(needle).unwrap()),
                Some(role),
                "{needle}"
            );
        }
    }

    #[test]
    fn toml_highlights_table_names_keys_values_and_comments() {
        let text = "[package]\r\nname = \"世界\"\r\nactive = true\r\ncount = 17 # comment\r\n";
        let language = Language::for_path(Path::new("Cargo.toml")).unwrap();
        let spans = highlight(language, text, &AtomicUsize::new(0)).unwrap();
        for (needle, role) in [
            ("package", Role::Type),
            ("name", Role::Property),
            ("世界", Role::String),
            ("true", Role::Literal),
            ("17", Role::Literal),
            ("# comment", Role::Comment),
        ] {
            assert_eq!(
                role_at(&spans, text.find(needle).unwrap()),
                Some(role),
                "{needle}"
            );
        }
    }

    #[test]
    fn known_toml_lockfiles_use_toml_without_claiming_other_lock_files() {
        let path = Path::new("workspace/Cargo.lock");
        assert_eq!(Language::for_path(path), Some(Language::Toml));
        assert_eq!(
            Language::for_path(Path::new("project/uv.lock")),
            Some(Language::Toml)
        );
        for other in [
            "yarn.lock",
            "poetry.lock",
            "pdm.lock",
            "Pipfile",
            "NotCargo.lock",
            "cargo.lock",
        ] {
            assert_eq!(Language::for_path(Path::new(other)), None, "{other}");
        }
        let text = "# Generated by Cargo\nversion = 4\n\n[[package]]\nname = \"den\"\ndependencies = [\"crop\"]\n";
        let spans = highlight(
            Language::for_path(path).unwrap(),
            text,
            &AtomicUsize::new(0),
        )
        .unwrap();
        for (needle, role) in [
            ("# Generated", Role::Comment),
            ("version", Role::Property),
            ("4", Role::Literal),
            ("package", Role::Type),
            ("dependencies", Role::Property),
            ("crop", Role::String),
        ] {
            assert_eq!(
                role_at(&spans, text.find(needle).unwrap()),
                Some(role),
                "{needle}"
            );
        }
    }

    #[test]
    fn project_support_files_are_highlighted_with_bundled_grammars() {
        let jsonc = "{ // config\n  \"compilerOptions\": { \"strict\": true, },\n  \"extends\": \"./base\",\n}\n";
        for (name, text, checks) in [
            (
                "tsconfig.json",
                jsonc,
                &[
                    ("// config", Role::Comment),
                    ("strict", Role::Property),
                    ("true", Role::Literal),
                    ("./base", Role::String),
                ][..],
            ),
            (
                "settings.jsonc",
                "{ /* config */ \"name\": \"project\" }",
                &[
                    ("/* config", Role::Comment),
                    ("name", Role::Property),
                    ("project", Role::String),
                ][..],
            ),
            (
                ".github/workflows/check.yml",
                "# run CI\njobs:\n  test:\n    timeout-minutes: 5\n    name: \"Linux\"\n",
                &[
                    ("# run CI", Role::Comment),
                    ("jobs", Role::Property),
                    ("5", Role::Literal),
                    ("Linux", Role::String),
                ][..],
            ),
            (
                "scripts/build.sh",
                "# compile\nif true; then\n  echo \"done\"\nfi\n",
                &[
                    ("# compile", Role::Comment),
                    ("if", Role::Keyword),
                    ("echo", Role::Function),
                    ("done", Role::String),
                ][..],
            ),
            (
                "images/Dockerfile",
                "# image\nFROM alpine:3\nENV MODE=\"release\"\nEXPOSE 8080\n",
                &[
                    ("# image", Role::Comment),
                    ("FROM", Role::Keyword),
                    ("MODE", Role::Property),
                    ("release", Role::String),
                    ("8080", Role::Literal),
                ][..],
            ),
        ] {
            assert!(
                Language::for_path(Path::new(name))
                    .unwrap()
                    .config()
                    .is_some(),
                "{name}: highlight query must compile"
            );
            let spans = preview_highlights(Path::new(name), &Rope::from(text));
            for &(needle, role) in checks {
                assert_eq!(
                    role_at(&spans, text.find(needle).unwrap()),
                    Some(role),
                    "{name}: {needle}"
                );
            }
        }
    }

    #[test]
    fn shell_shebangs_only_classify_extensionless_files() {
        let detect = |name, text: &str| Language::for_source(Path::new(name), || Rope::from(text));
        for line in [
            "#!/bin/sh\n",
            "#!/usr/bin/env bash\n",
            "#!/usr/bin/env -S bash -eu\r\n",
            "#! /bin/dash -e",
        ] {
            assert_eq!(detect("scripts/build", line), Some(Language::Bash));
            assert_eq!(detect("example.py", line), Some(Language::Python));
            assert_eq!(detect("file.lock", line), None);
        }
        for line in [
            "",
            "#!/usr/bin/env python3\n",
            "\n#!/bin/sh",
            "#!bash",
            "#!/bin/bashish",
            "#!/usr/bin/env foo bash",
        ] {
            assert_eq!(detect("scripts/build", line), None, "{line}");
        }
        assert_eq!(
            detect("scripts/build", &format!("#!/bin/sh {}", " ".repeat(300))),
            None
        );
        assert_eq!(detect("Containerfile", "FROM alpine\n"), None);
    }

    #[test]
    fn server_refresh_is_immediate_after_a_quiet_period_and_coalesced_during_a_burst() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.rs");
        std::fs::write(&path, "fn f() {}").unwrap();
        let doc = Document::open(&path).unwrap();
        let mut syntax = Syntax::default();
        syntax.observe(0, &doc);
        syntax.next_semantic_request(|_| true).unwrap();
        let last = syntax.entries[&0]
            .semantic
            .as_ref()
            .unwrap()
            .last_request
            .unwrap();
        let limit = last + SEMANTIC_DEBOUNCE;
        syntax.refresh_semantics_at(last + Duration::from_millis(1), |_| true);
        syntax.refresh_semantics_at(last + Duration::from_millis(2), |_| true);
        assert_eq!(syntax.semantic_deadline(|_| true), Some(limit));
        syntax
            .entries
            .get_mut(&0)
            .unwrap()
            .semantic
            .as_mut()
            .unwrap()
            .due = None;
        let quiet = limit + Duration::from_secs(1);
        syntax.refresh_semantics_at(quiet, |_| true);
        assert_eq!(syntax.semantic_deadline(|_| true), Some(quiet));
    }

    #[test]
    fn python_calls_and_fstring_fields_refine_the_bundled_query() {
        let source = "if item.path.count(value=f\"Found {result!r} in {item.path}\"):\n    pass\n";
        let spans = highlight(Language::Python, source, &AtomicUsize::new(0)).unwrap();
        for (text, role) in [
            ("if", Role::Conditional),
            ("path", Role::Property),
            ("count", Role::Function),
            ("value", Role::Parameter),
            ("Found", Role::String),
            ("{", Role::Interpolation),
            ("result", Role::Plain),
            ("!r", Role::Interpolation),
            ("}", Role::Interpolation),
        ] {
            assert_eq!(
                role_at(&spans, source.find(text).unwrap()),
                Some(role),
                "{text}"
            );
        }
    }

    #[test]
    fn semantic_overlay_falls_back_and_remaps_surviving_spans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.rs");
        std::fs::write(&path, "fn f(arg: i32) {}").unwrap();
        let mut w = crate::workspace::Workspace::open(&path).unwrap();
        let mut syntax = Syntax::default();
        let revision = w.document.revision();
        syntax.observe(0, &w.document);
        let base = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
        syntax.finish(base);
        syntax.finish_semantic(SemanticResponse {
            id: 0,
            revision,
            spans: Some(vec![Span {
                start: 5,
                end: 8,
                role: Role::Parameter,
            }]),
        });
        let layers = syntax.observe(0, &w.document);
        assert_eq!(layers.role_at(0), Some(Role::Keyword));
        assert_eq!(layers.role_at(5), Some(Role::Parameter));
        w.handle(crate::editing::Input::Char('i'));
        w.handle(crate::editing::Input::Paste(" ".into()));
        w.handle(crate::editing::Input::Escape);
        assert_eq!(
            syntax.observe(0, &w.document).role_at(6),
            Some(Role::Parameter)
        );
        syntax.finish_semantic(SemanticResponse {
            id: 0,
            revision,
            spans: Some(vec![]),
        });
        assert_eq!(
            syntax.observe(0, &w.document).role_at(6),
            Some(Role::Parameter)
        );
        syntax.finish_semantic(SemanticResponse {
            id: 0,
            revision: w.document.revision(),
            spans: Some(vec![]),
        });
        let layers = syntax.observe(0, &w.document);
        assert!(layers.semantic.is_empty());
        assert_eq!(layers.role_at(1), Some(Role::Keyword));
    }

    #[test]
    fn outdated_worker_response_is_not_installed_after_an_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample.rs");
        std::fs::write(&path, "fn f() {}\n").unwrap();
        let mut doc = Document::open(&path).unwrap();
        let mut syntax = Syntax::default();
        assert!(syntax.observe(0, &doc).syntax.is_empty());
        syntax.end_frame();
        let old = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
        // Use the same path and document ID, but advance its revision through the editor.
        let mut workspace = crate::workspace::Workspace::new(doc);
        workspace.handle(crate::editing::Input::Char('x'));
        doc = workspace.document;
        assert!(syntax.observe(0, &doc).syntax.is_empty());
        syntax.finish(old);
        assert!(syntax.observe(0, &doc).syntax.is_empty());
        let latest = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
        syntax.finish(latest);
        assert_ne!(syntax.observe(0, &doc).role_at(0), Some(Role::Keyword));
        assert!(syntax.next_request().is_none());
    }
}
