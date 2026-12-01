//! Optional user settings, loaded before the terminal frontend starts.
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const MAX_BYTES: u64 = 64 * 1024;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) shell: Option<String>,
}

impl Config {
    pub(crate) fn load(directory: Option<&Path>) -> io::Result<Self> {
        let Some(directory) = directory else {
            return Ok(Self::default());
        };
        let path = directory.join("config.toml");
        let wrap = |error: io::Error| {
            io::Error::new(error.kind(), format!("config {}: {error}", path.display()))
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(wrap(error)),
        };
        Self::parse(file).map_err(wrap)
    }

    fn parse(file: impl Read) -> io::Result<Self> {
        let mut source = String::new();
        file.take(MAX_BYTES + 1).read_to_string(&mut source)?;
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
        if source.len() as u64 > MAX_BYTES {
            return Err(invalid("config exceeds 64 KiB"));
        }
        let config: Self = toml::from_str(&source)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if config
            .shell
            .as_ref()
            .is_some_and(|shell| shell.trim().is_empty() || shell.contains('\0'))
        {
            return Err(invalid("shell must be a nonempty executable name or path"));
        }
        Ok(config)
    }
}
