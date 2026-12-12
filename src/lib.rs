//! Den's synchronous editing modules and terminal frontend.
mod angular;
pub mod document;
pub mod editing;
pub mod lsp;
mod project_path;
#[doc(hidden)] // Shared with the Den binary's private stores.
pub mod state_file;
pub mod syntax;
pub mod terminal_ui;
pub mod theme;
pub mod workspace;
