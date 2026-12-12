//! An opt-in PATH inventory. Do not run any of the tools being reported.
use std::path::{Path, PathBuf};

pub(crate) fn report(tool: Option<&str>) -> Vec<String> {
    let path = std::env::var_os("PATH");
    let dirs: Vec<_> = path.iter().flat_map(std::env::split_paths).collect();
    let mut rows = vec!["External tools on PATH".into(), String::new()];
    let mut add = |name, purpose, fallback| {
        if tool.is_none_or(|tool| tool == name) {
            append_tool(&mut rows, &dirs, name, purpose, fallback);
        }
    };
    add(
        "git",
        "Git files, project bookmarks, hunks and branches",
        "Use sF for filesystem files (requires rg) or :e PATH",
    );
    add(
        "rg",
        "Filesystem, project text search and TODO pickers",
        "Use / for file-local search or :e PATH to open a file",
    );
    add(
        "cargo",
        "Rust workspace metadata",
        "File editing and bundled syntax highlighting still work",
    );
    add(
        "rust-analyzer",
        "Rust navigation, diagnostics and completion",
        "Local word completion and bundled highlighting still work",
    );
    add(
        "rustfmt",
        "Explicit Rust formatting",
        "Manual editing and indentation still work",
    );
    add(
        "ty",
        "Python language-server features",
        "Bundled syntax, structural editing and local word completion still work",
    );
    add(
        "ruff",
        "Python cleanup and diagnostic-only linting",
        "Manual editing and indentation still work",
    );
    add(
        "typescript-language-server",
        "JS, JSX, TS and TSX navigation, diagnostics and completion",
        "Local word completion and bundled highlighting still work",
    );
    add(
        "prettier",
        "Explicit JS, JSX, TS, TSX and Angular component template formatting",
        "Manual editing and indentation still work",
    );
    add(
        "ngserver",
        "Angular template completion, diagnostics and navigation (requires project packages)",
        "Bundled component template highlighting and Prettier remain available",
    );
    add(
        "node",
        "Runtime for TypeScript server, Angular server and Prettier",
        "Built-in editing and syntax highlighting still work",
    );
    add(
        "hunspell",
        "Prose spelling (also needs a local dictionary)",
        "Prose editing and wrapping still work",
    );
    add(
        "lazygit",
        "Optional LazyGit terminal",
        "Den's own Git commands still work if Git is present",
    );
    add(
        crate::clipboard::paste_helper().0,
        "System clipboard paste",
        "Editor puts still work",
    );
    add(
        "curl",
        "Open HTTP(S) documents",
        "Local file editing still works",
    );
    #[cfg(target_os = "linux")]
    add(
        "gio",
        "Move explorer deletions to Trash",
        "Explorer browsing and renames still work",
    );
    add("pi", "Pi conversations", "Install pi and retry :pi");
    if tool.is_none() {
        rows.push("OSC 5522: text copy via outer terminal (support not probed)".into());
    } else if rows.len() == 2 {
        rows.push("Unknown tool. Use :health to list supported tools.".into());
    }
    rows.push(String::new());
    rows.push(
        "Checks executable paths only, not versions, dictionaries, or service readiness.".into(),
    );
    rows
}

fn append_tool(
    rows: &mut Vec<String>,
    dirs: &[PathBuf],
    name: &str,
    purpose: &str,
    fallback: &str,
) {
    rows.push(match executable(dirs, name) {
        Some(path) => {
            let path: String = path
                .to_string_lossy()
                .chars()
                .map(|c| if c.is_control() { '�' } else { c })
                .collect();
            format!("Found    {name}  {path}")
        }
        None => format!("Missing  {name}"),
    });
    rows.push(format!("         {purpose}."));
    rows.push(format!("         {fallback}."));
}

fn executable(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(name))
        .find(|path| is_executable_file(path))
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn targeted_health_reports_only_the_requested_tool_and_its_fallback() {
        let rows = report(Some("rg"));
        assert_eq!(rows[2].split_whitespace().nth(1), Some("rg"));
        assert!(rows[4].contains("Use /"));
        assert!(!rows.iter().any(|row| row.contains("rustfmt")));
        assert!(report(Some("unknown"))[2].contains("Unknown tool"));
    }

    #[test]
    fn skips_directories_and_non_executable_entries_and_respects_path_order() {
        let temp = tempfile::tempdir().unwrap();
        let dirs: Vec<_> = (0..4).map(|i| temp.path().join(i.to_string())).collect();
        for dir in &dirs {
            fs::create_dir(dir).unwrap();
        }
        fs::create_dir(dirs[0].join("example")).unwrap();
        for dir in &dirs[1..] {
            fs::write(dir.join("example"), "not executed").unwrap();
        }
        for dir in &dirs[2..] {
            fs::set_permissions(dir.join("example"), fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(executable(&dirs, "example"), Some(dirs[2].join("example")));
        let mut rows = Vec::new();
        append_tool(
            &mut rows,
            &dirs,
            "missing-tool",
            "Example operation",
            "Manual editing still works",
        );
        assert_eq!(rows[0], "Missing  missing-tool");
        assert!(rows[2].contains("Manual editing still works"));
    }
}
