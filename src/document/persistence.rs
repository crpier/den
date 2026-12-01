//! Private, bounded on-disk snapshots of the undo tree at the time of a save.
use super::{Change, Revision};
use crop::Rope;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const VERSION: u32 = 1;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_NODES: usize = 100_000;
type History = (Vec<Arc<Revision>>, usize);

#[derive(Deserialize, Serialize)]
struct File {
    version: u32,
    hash: [u8; 32],
    current: usize,
    nodes: Vec<Arc<Revision>>,
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
fn path_for(dir: &Path, path: &Path) -> PathBuf {
    let key = digest(path.as_os_str().as_encoded_bytes())
        .map(|byte| format!("{byte:02x}"))
        .concat();
    dir.join(format!("{key}.json"))
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or unsupported undo history",
    )
}
fn too_large() -> io::Error {
    io::Error::other("undo history exceeds persistence limit")
}

pub(super) fn load(
    dir: &Path,
    path: &Path,
    bytes: &[u8],
    text: &Rope,
) -> io::Result<Option<History>> {
    let path = path_for(dir, path);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) if !meta.is_file() => return Err(invalid()),
        Ok(meta) if meta.len() > MAX_BYTES as u64 => return Err(too_large()),
        Err(e) => return Err(e),
        _ => {}
    }
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > MAX_BYTES {
        return Err(too_large());
    }
    let file: File = serde_json::from_slice(&data).map_err(io::Error::other)?;
    if file.version != VERSION {
        return Err(invalid());
    }
    if file.hash != digest(bytes) {
        return Ok(None);
    }
    file.validate(text)?;
    Ok(Some((file.nodes, file.current)))
}

pub(super) fn save(
    dir: &Path,
    path: &Path,
    bytes: &[u8],
    current: usize,
    nodes: Vec<Arc<Revision>>,
) -> io::Result<()> {
    if nodes.len() > MAX_NODES {
        return Err(too_large());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    let file = File {
        version: VERSION,
        hash: digest(bytes),
        current,
        nodes,
    };
    {
        let mut writer = Limited {
            out: io::BufWriter::new(&mut temp),
            left: MAX_BYTES,
        };
        serde_json::to_writer(&mut writer, &file).map_err(io::Error::other)?;
        writer.flush()?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path_for(dir, path)).map_err(|e| e.error)?;
    Ok(())
}

struct Limited<W> {
    out: W,
    left: usize,
}
impl<W: Write> Write for Limited<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.left {
            return Err(too_large());
        }
        let n = self.out.write(data)?;
        self.left -= n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn apply(text: &mut Rope, change: &Change, forward: bool) -> io::Result<()> {
    let (old, new) = if forward {
        (&change.removed, &change.inserted)
    } else {
        (&change.inserted, &change.removed)
    };
    let end = change.start.checked_add(old.len()).ok_or_else(invalid)?;
    if end > text.byte_len()
        || !text.is_char_boundary(change.start)
        || !text.is_char_boundary(end)
        || text.byte_slice(change.start..end) != old.as_ref()
    {
        return Err(invalid());
    }
    text.replace(change.start..end, new);
    Ok(())
}

impl File {
    fn validate(&self, saved: &Rope) -> io::Result<()> {
        if self.nodes.len() > MAX_NODES || self.current >= self.nodes.len() {
            return Err(invalid());
        }
        let mut children = vec![Vec::new(); self.nodes.len()];
        for (id, node) in self.nodes.iter().enumerate() {
            if id == 0 {
                if node.parent != 0
                    || !node.changes.is_empty()
                    || node.cursor_after != 0
                    || node.cursor_before != 0
                {
                    return Err(invalid());
                }
            } else {
                if node.parent >= id || node.changes.is_empty() {
                    return Err(invalid());
                }
                children[node.parent].push(id);
            }
            if let Some(child) = node.preferred_child
                && (child <= id || self.nodes.get(child).is_none_or(|child| child.parent != id))
            {
                return Err(invalid());
            }
        }
        // Reconstruct the root from the matching saved contents, then walk every
        // branch. Do not trust offsets or accept unchecked sibling revisions.
        let mut text = saved.clone();
        let mut id = self.current;
        while id != 0 {
            let node = &self.nodes[id];
            for change in node.changes.iter().rev() {
                apply(&mut text, change, false)?;
            }
            id = node.parent;
        }
        let valid_cursor =
            |text: &Rope, cursor| cursor <= text.byte_len() && text.is_char_boundary(cursor);
        let mut walk = vec![(0, 0)];
        while let Some((id, next)) = walk.last_mut() {
            if let Some(&child) = children[*id].get(*next) {
                *next += 1;
                let node = &self.nodes[child];
                if !valid_cursor(&text, node.cursor_before) {
                    return Err(invalid());
                }
                for change in &node.changes {
                    apply(&mut text, change, true)?;
                }
                if !valid_cursor(&text, node.cursor_after) {
                    return Err(invalid());
                }
                walk.push((child, 0));
            } else {
                for change in self.nodes[*id].changes.iter().rev() {
                    apply(&mut text, change, false)?;
                }
                walk.pop();
            }
        }
        Ok(())
    }
}
