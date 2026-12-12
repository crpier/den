//! The optional semantic-token overlay. Tree-sitter does not depend on it.
use super::{Client, Encoding, Language, Source, file_uri, line_text};
use crate::{
    syntax::{MAX_SPANS, Role, Span},
    workspace::DocumentId,
};
use crop::Rope;
use serde_json::{Value, json};
use std::{io, path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    time::timeout,
};

pub struct SemanticRequest {
    pub(crate) id: DocumentId,
    pub(crate) source: Source,
}

impl SemanticRequest {
    pub fn target(&self) -> (DocumentId, u64) {
        (self.id, self.source.revision)
    }
}

pub struct SemanticResponse {
    pub(crate) id: DocumentId,
    pub(crate) revision: u64,
    // None means an interactive request preempted this job; retry when idle.
    pub(crate) spans: Option<Vec<Span>>,
}

const TOKEN_TYPES: &[&str] = &[
    "namespace",
    "type",
    "class",
    "enum",
    "interface",
    "struct",
    "typeParameter",
    "parameter",
    "variable",
    "property",
    "enumMember",
    "event",
    "function",
    "method",
    "macro",
    "keyword",
    "modifier",
    "comment",
    "string",
    "number",
    "regexp",
    "operator",
    "decorator",
    // ty distinguishes implicit receiver parameters and builtin constants.
    "selfParameter",
    "clsParameter",
    "builtinConstant",
];

pub(super) fn capability() -> Value {
    json!({
        "requests": {"full": true}, "formats": ["relative"],
        "tokenTypes": TOKEN_TYPES, "tokenModifiers": ["defaultLibrary"],
        "overlappingTokenSupport": false, "multilineTokenSupport": false,
        "augmentsSyntaxTokens": true,
    })
}

pub(super) struct Legend {
    roles: Vec<Option<Role>>,
    builtin: u64,
}

impl Legend {
    pub(super) fn parse(provider: &Value, language: Language) -> Option<Self> {
        if !matches!(&provider["full"], Value::Bool(true) | Value::Object(_)) {
            return None;
        }
        let types = provider["legend"]["tokenTypes"].as_array()?;
        let modifiers = provider["legend"]["tokenModifiers"].as_array()?;
        if types.len() > 256 || modifiers.len() > 32 {
            return None;
        }
        let roles = types
            .iter()
            .map(|name| match name.as_str().unwrap_or_default() {
                "namespace" => Some(Role::Module),
                "type" | "class" | "enum" | "interface" | "struct" | "event" | "typeParameter" => {
                    Some(Role::Type)
                }
                "parameter" => Some(Role::Parameter),
                "selfParameter" | "clsParameter" if language == Language::Python => {
                    Some(Role::Receiver)
                }
                // ty distinguishes ordinary variables from actual properties.
                "variable" if language == Language::Python => Some(Role::Plain),
                "property" => Some(Role::Property),
                "enumMember" => Some(Role::EnumMember),
                "function" | "method" => Some(Role::Function),
                "macro" | "keyword" | "modifier" => Some(Role::Keyword),
                "decorator" => Some(Role::Attribute),
                "comment" => Some(Role::Comment),
                "string" | "regexp" => Some(Role::String),
                "number" | "builtinConstant" => Some(Role::Literal),
                "operator" => Some(Role::Operator),
                _ => None,
            })
            .collect();
        let builtin = modifiers
            .iter()
            .enumerate()
            .filter(|(_, name)| matches!(name.as_str(), Some("builtin" | "defaultLibrary")))
            .fold(0, |mask, (bit, _)| mask | (1 << bit));
        Some(Self { roles, builtin })
    }

    fn decode(&self, encoding: Encoding, text: &Rope, reply: &Value) -> Option<Vec<Span>> {
        let data = reply["data"].as_array()?;
        let (tokens, remainder) = data.as_chunks::<5>();
        if !remainder.is_empty() || tokens.len() > MAX_SPANS {
            return None;
        }
        let (mut row, mut column) = (0usize, 0usize);
        let mut indexed_row = None;
        let mut boundaries = Vec::new();
        let mut line_start = 0;
        let mut spans: Vec<Span> = Vec::new();
        let mut previous_end = 0;
        for token in tokens {
            let number = |i: usize| usize::try_from(token[i].as_u64()?).ok();
            let advance = number(0)?;
            row = row.checked_add(advance)?;
            column = if advance == 0 {
                column.checked_add(number(1)?)?
            } else {
                number(1)?
            };
            if indexed_row != Some(row) {
                let line = line_text(text, row)?;
                line_start = if row < text.line_len() {
                    text.byte_of_line(row)
                } else {
                    text.byte_len()
                };
                indexed_row = Some(row);
                boundaries.clear();
                boundaries.push(0);
                let mut byte = 0;
                for ch in line.chunks().flat_map(str::chars) {
                    byte += ch.len_utf8();
                    boundaries.resize(boundaries.len() + encoding.width(ch) - 1, usize::MAX);
                    boundaries.push(byte);
                }
            }
            let offset = |unit| {
                boundaries
                    .get(unit)
                    .copied()
                    .filter(|&byte| byte != usize::MAX)
            };
            let start = line_start + offset(column)?;
            let end = line_start + offset(column.checked_add(number(2)?)?)?;
            if start < previous_end || end <= start {
                return None;
            }
            previous_end = end;
            let modifiers = token[4].as_u64()?;
            if let Some(mut role) = *self.roles.get(number(3)?)? {
                if role == Role::Function && modifiers & self.builtin != 0 {
                    role = Role::Literal;
                }
                spans.push(Span { start, end, role });
            }
        }
        Some(spans)
    }
}

impl Client {
    pub fn can_highlight(&self, path: &Path) -> bool {
        self.server.as_ref().is_some_and(|server| {
            server.semantic.is_some() && !server.connection.closed() && server.owns(path)
        })
    }

    pub fn semantic_refresh(&mut self) -> Option<&mut watch::Receiver<()>> {
        self.server
            .as_mut()
            .filter(|server| server.semantic.is_some())
            .map(|server| &mut server.connection.semantic_refresh)
    }

    pub async fn semantic_tokens(
        &mut self,
        request: SemanticRequest,
        sources: Vec<Source>,
        mut cancel: oneshot::Receiver<()>,
    ) -> SemanticResponse {
        let revision = request.source.revision;
        let spans = match self
            .semantic_inner(&request.source, &sources, &mut cancel)
            .await
        {
            Ok(result) => result,
            Err(err) => {
                if !matches!(
                    err.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Interrupted
                ) {
                    self.discard_server(); // A timed-out write may have left a partial frame.
                }
                Some(Vec::new())
            }
        };
        SemanticResponse {
            id: request.id,
            revision,
            spans,
        }
    }

    async fn semantic_inner(
        &mut self,
        source: &Source,
        sources: &[Source],
        cancel: &mut oneshot::Receiver<()>,
    ) -> io::Result<Option<Vec<Span>>> {
        let Some(server) = &mut self.server else {
            return Ok(Some(Vec::new()));
        };
        if !server.owns(&source.path) {
            return Ok(Some(Vec::new()));
        }
        let Some(legend) = server.semantic.as_ref().map(Arc::clone) else {
            return Ok(Some(Vec::new()));
        };
        // Local semantic information can be available before dependency indexing
        // finishes. The server can ask us to refresh when its analysis changes.
        let wanted = server.bounded_sources(sources).await;
        if !wanted
            .iter()
            .any(|doc| doc.path == source.path && doc.revision == source.revision)
        {
            return Ok(Some(Vec::new()));
        }
        timeout(Duration::from_secs(2), server.sync(wanted.into_iter())).await??;
        if cancel.try_recv().is_ok() {
            return Ok(None);
        }
        // Never interrupt a partially written frame. Once the request is sent,
        // gd can reclaim the connection without waiting for the token reply.
        let id = timeout(
            Duration::from_millis(250),
            server.connection.start_request(
                "textDocument/semanticTokens/full",
                json!({"textDocument": {"uri": file_uri(&source.path)}}),
            ),
        )
        .await??;
        let canceled = tokio::select! {
            biased;
            _ = &mut *cancel => true,
            result = timeout(Duration::from_secs(10), server.connection.reply(id)) => {
                if let Ok(result) = result {
                    return Ok(Some(legend.decode(server.encoding, &source.text, &result?).unwrap_or_default()));
                }
                false
            }
        };
        timeout(
            Duration::from_millis(250),
            server
                .connection
                .notify("$/cancelRequest", json!({"id": id})),
        )
        .await??;
        Ok((!canceled).then(Vec::new))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legend() -> Legend {
        Legend::parse(
            &json!({"full": true, "legend": {
                "tokenTypes": ["variable", "parameter", "enumMember", "method"],
                "tokenModifiers": ["declaration", "defaultLibrary"],
            }}),
            Language::Rust,
        )
        .unwrap()
    }

    #[test]
    fn decodes_relative_tokens_using_the_servers_encoding_and_legend() {
        let text = Rope::from("😀abcde\r\n界F");
        for (encoding, prefix_width, cjk_width) in [
            (Encoding::Utf16, 2, 1),
            (Encoding::Utf8, 4, 3),
            (Encoding::Utf32, 1, 1),
        ] {
            let spans = legend()
                .decode(
                    encoding,
                    &text,
                    &json!({"data": [
                        0, prefix_width, 1, 1, 0, // parameter a
                        0, 1, 1, 0, 0, // unstyled b
                        0, 2, 2, 2, 0, // enum member de
                        1, cjk_width, 1, 3, 2, // builtin F
                    ]}),
                )
                .unwrap();
            let decoded: Vec<_> = spans
                .into_iter()
                .map(|span| (span.start, span.end, span.role))
                .collect();
            assert_eq!(
                decoded,
                [
                    (4, 5, Role::Parameter),
                    (7, 9, Role::EnumMember),
                    (14, 15, Role::Literal)
                ]
            );
        }
    }

    #[test]
    fn malformed_or_unsupported_semantic_tokens_do_not_paint() {
        assert!(Legend::parse(&json!({"range": true}), Language::Rust).is_none());
        let text = Rope::from("😀abc\r\nlast");
        for data in [
            vec![0, 1, 1, 1, 0],
            vec![0, 2, 100, 1, 0],
            vec![0, 2, 1, 99, 0],
            vec![50, 0, 1, 1, 0],
            vec![0, 2, 1],
            vec![0, 2, 2, 1, 0, 0, 1, 1, 1, 0],
        ] {
            assert!(
                legend()
                    .decode(Encoding::Utf16, &text, &json!({"data": data}))
                    .is_none()
            );
        }
    }
}
