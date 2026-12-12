//! File arguments use the launch directory, not the current project or buffer.
use super::{MAX_COMMAND_BYTES, Mode, Workspace};
use crate::{document::is_web_url, lsp::CompletionResponse, workspace::PathCompletionRequest};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct CommandPaths {
    request: Option<u64>,
    pub(super) rows: Vec<String>,
}

pub(super) struct Argument<'a> {
    pub(super) directory: PathBuf,
    query: &'a str,
    directories_only: bool,
}

pub(super) fn argument<'a>(text: &'a str, cwd: Option<&Path>) -> Option<Argument<'a>> {
    let (name, rest) = text.trim_start().split_once(char::is_whitespace)?;
    let directories_only = match name {
        "project" => true,
        "e" | "edit" | "w" | "write" | "split" | "sp" | "vsplit" | "vs" | "new" | "vnew"
        | "tabnew" | "tabedit" | "copyfile" => false,
        _ => return None,
    };
    let path = rest.trim_start();
    if is_web_url(path) {
        return None;
    }
    let (parent, query) = path.split_at(path.rfind('/').map_or(0, |at| at + 1));
    let directory = if parent.starts_with('/') {
        PathBuf::from(parent)
    } else {
        cwd?.join(parent)
    };
    Some(Argument {
        directory,
        query,
        directories_only,
    })
}

impl Workspace {
    /// Called when the shared path worker is free. This also covers a seeded
    /// save prompt without a keystroke, and coalesces edits during a slow read.
    pub fn next_prompt_path_completion(&mut self) -> Option<PathCompletionRequest> {
        let prompt = self.prompt.as_mut()?;
        if self.modal.prompt_prefix() != ':'
            || self.prompt_limit.is_some()
            || prompt.editor.modal.mode() != Mode::Insert
            || prompt.visual_origin.is_some()
            || prompt.paths.request.is_some()
        {
            return None;
        }
        let arg = argument(&prompt.text, self.launch_directory.as_deref())?;
        self.completion_id = self.completion_id.wrapping_add(1);
        prompt.paths.request = Some(self.completion_id);
        Some(PathCompletionRequest::command(
            self.completion_id,
            arg.directory,
            prompt.text.len() - arg.query.len(),
            arg.query.to_owned(),
            arg.directories_only,
        ))
    }

    pub(in crate::workspace) fn finish_prompt_paths(
        &mut self,
        response: &CompletionResponse,
    ) -> bool {
        let Some(prompt) = &mut self.prompt else {
            return false;
        };
        if prompt.paths.request != Some(response.id) {
            return false;
        }
        // Edits reset the request ID. Append paths after history so a late
        // response cannot move a row already previewed by the user.
        prompt.paths.rows = response
            .items
            .iter()
            .filter(|item| item.start + item.label.len() <= MAX_COMMAND_BYTES)
            .map(|item| format!("{}{}", &prompt.text[..item.start], item.label))
            .collect();
        true
    }
}
