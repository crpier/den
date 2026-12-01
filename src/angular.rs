//! Angular workspace and external-template conventions. File names alone are
//! sufficient for syntax/formatting, but not for attaching a language server.
use std::{ffi::OsString, io, path::Path};

pub(crate) fn named_template(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".component.html"))
}

pub(crate) fn workspace_root(directory: &Path) -> Option<&Path> {
    directory
        .ancestors()
        .find(|dir| dir.join("angular.json").is_file())
}

pub(crate) fn probe_arguments() -> io::Result<[OsString; 4]> {
    // ngserver resolves packages from each location. Use a relative first
    // probe so that commas in the workspace path don't split it into entries.
    let mut locations = OsString::from(".");
    if let Some(extra) = std::env::var_os("DEN_ANGULAR_PROBE") {
        if !Path::new(&extra).is_absolute() || extra.as_encoded_bytes().contains(&b',') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "DEN_ANGULAR_PROBE must be one absolute path without commas",
            ));
        }
        locations.push(",");
        locations.push(extra);
    }
    Ok([
        OsString::from("--tsProbeLocations"),
        locations.clone(),
        OsString::from("--ngProbeLocations"),
        locations,
    ])
}
