use std::path::PathBuf;

use super::{Scope, diff::Visit};
use crate::workspace::{Effect, Workspace, panes::OpenIntent};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoverageCommand {
    File,
    Quickfix,
    Previous,
    Status,
    ToggleShading,
    Stop,
    Pause,
    Refresh,
    Mark(bool),
    Menu,
    Files,
    Exclude,
    Jump { backward: bool },
}

impl Workspace {
    pub(in crate::workspace) fn dispatch_coverage(
        &mut self,
        command: CoverageCommand,
    ) -> Option<Effect> {
        match command {
            CoverageCommand::Menu => self.open_exploration_menu(),
            CoverageCommand::Files => self.open_exploration_files(false),
            CoverageCommand::Exclude => self.open_exploration_files(true),
            CoverageCommand::Jump { backward } => {
                let Some((path, line)) = self.coverage_target(backward) else {
                    self.message = if self.active_coverage().is_none() {
                        "No active exploration; use Space xx"
                    } else if backward {
                        "No previous unexplored region"
                    } else {
                        "No next unexplored region"
                    }
                    .into();
                    return None;
                };
                self.visit_exploration(path, Visit::Row(line))
            }
            command => {
                self.coverage_command(command);
                None
            }
        }
    }

    pub(super) fn visit_exploration(&mut self, path: PathBuf, visit: Visit) -> Option<Effect> {
        if let Some(coverage) = self.active_coverage()
            && let Scope::Diff(spec) = &coverage.scope
        {
            return self.open_coverage_diff(
                coverage.root.clone(),
                spec.clone(),
                Some((path, visit)),
            );
        }
        let line = visit.ordinal();
        if self.diff_viewer(self.active_pane()).is_none()
            && self.document.path() == Some(path.as_path())
        {
            let origin = self.current_location();
            self.land_at(
                self.document
                    .line_start(line.min(self.document.line_count() - 1)),
            );
            self.record_jump(origin);
            return None;
        }
        let effect = self.request_open(path, None, OpenIntent::At((line, 0)))?;
        self.guard_command_open();
        Some(effect)
    }
}
