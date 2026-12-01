//! GitHub links based strictly on the locally available upstream snapshot.
use crate::workspace::{git::SOURCE_LIMIT, subprocess};
use std::{
    ffi::{OsStr, OsString},
    fmt::Write,
    ops::RangeInclusive,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

pub(super) async fn copy_link(
    directory: &Path,
    name: &OsStr,
    selection: Option<(&str, RangeInclusive<usize>)>,
) -> Result<String, String> {
    let head = local_git(directory, &["symbolic-ref", "-q", "HEAD"], 4096)
        .await
        .map_err(|_| "no branch with a configured upstream")?;
    let head = trim_lf(&head);
    let upstream = local_git(
        directory,
        &[
            OsStr::new("for-each-ref"),
            OsStr::new("--format=%(refname)%00%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream)"),
            OsStr::from_bytes(head),
        ],
        16 * 1024,
    )
    .await?;
    let (remote, branch, tracking_ref) = upstream
        .split(|&byte| byte == b'\n')
        .find_map(|line| {
            let mut fields = line.split(|&byte| byte == 0);
            if fields.next()? != head {
                return None;
            }
            let remote = fields
                .next()
                .filter(|remote| !remote.is_empty() && *remote != b".")?;
            let branch = fields
                .next()?
                .strip_prefix(b"refs/heads/")
                .filter(|branch| !branch.is_empty())?;
            let tracking_ref = fields
                .next()
                .filter(|tracking_ref| !tracking_ref.is_empty())?;
            Some((remote, branch, tracking_ref))
        })
        .ok_or("no configured remote upstream branch")?;
    let remote_url = local_git(
        directory,
        &[
            OsStr::new("remote"),
            OsStr::new("get-url"),
            OsStr::new("--"),
            OsStr::from_bytes(remote),
        ],
        8192,
    )
    .await
    .map_err(|_| "cannot read the upstream remote URL")?;
    let (owner, repo) = github_repo(trim_lf(&remote_url))
        .ok_or("upstream remote is not a supported github.com URL")?;
    let prefix = local_git(directory, &["rev-parse", "--show-prefix"], 8192).await?;
    let mut path = trim_lf(&prefix).to_vec();
    path.extend(name.as_bytes());
    let path_arg = OsString::from_vec(path);
    let entry = local_git(
        directory,
        &[
            OsStr::new("ls-tree"),
            OsStr::new("-z"),
            OsStr::new("--full-tree"),
            OsStr::from_bytes(tracking_ref),
            OsStr::new("--"),
            &path_arg,
        ],
        16 * 1024,
    )
    .await
    .map_err(|_| "upstream snapshot is unavailable locally; fetch it separately")?;
    let oid = blob_oid(&entry, path_arg.as_bytes())
        .ok_or("file is not present as a regular file on the locally known upstream branch")?;
    let mut link = format!("https://github.com/{owner}/{repo}/blob/");
    push_url_path(&mut link, branch);
    link.push('/');
    push_url_path(&mut link, path_arg.as_bytes());
    if let Some((live, lines)) = selection {
        let upstream = local_git(directory, &["cat-file", "blob", oid], SOURCE_LIMIT)
            .await
            .map_err(
                |_| "cannot verify selected lines against the local upstream file (limit: 1 MiB)",
            )?;
        let upstream = std::str::from_utf8(&upstream).map_err(|_| "upstream file is not UTF-8")?;
        if upstream.contains('\0') || !lines_match(live, upstream, lines.clone()) {
            return Err("selected lines do not match upstream at those line numbers".into());
        }
        let first = lines.start() + 1;
        let last = lines.end() + 1;
        write!(link, "#L{first}").expect("writing to String cannot fail");
        if last != first {
            write!(link, "-L{last}").expect("writing to String cannot fail");
        }
    }
    Ok(link)
}

async fn local_git(
    directory: &Path,
    args: &[impl AsRef<OsStr>],
    limit: usize,
) -> Result<Vec<u8>, String> {
    let args: Vec<_> = std::iter::once(OsStr::new("--literal-pathspecs"))
        .chain(args.iter().map(AsRef::as_ref))
        .collect();
    let output = subprocess::run_with_env(
        "git",
        &args,
        directory,
        None,
        limit,
        &[
            ("GIT_NO_LAZY_FETCH", "1"),
            // Older Git can ignore NO_LAZY_FETCH; disallow all transport protocols too.
            ("GIT_ALLOW_PROTOCOL", ""),
        ],
    )
    .await?;
    if !output.status.success() {
        return Err("cannot read local Git metadata".into());
    }
    Ok(output.stdout)
}

fn trim_lf(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

fn github_repo(remote: &[u8]) -> Option<(&str, &str)> {
    let remote = std::str::from_utf8(remote).ok()?;
    let path = if let Some((scheme, rest)) = remote.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let valid = match scheme {
            "https" => {
                authority.eq_ignore_ascii_case("github.com")
                    || authority.eq_ignore_ascii_case("github.com:443")
            }
            "ssh" => {
                authority.eq_ignore_ascii_case("git@github.com")
                    || authority.eq_ignore_ascii_case("git@github.com:22")
            }
            _ => false,
        };
        valid.then_some(path)?
    } else {
        let (authority, path) = remote.split_once(':')?;
        authority
            .eq_ignore_ascii_case("git@github.com")
            .then_some(path)?
    };
    let (owner, repo) = path.strip_suffix('/').unwrap_or(path).split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let valid = |component: &str| {
        !matches!(component, "" | "." | "..")
            && component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    (valid(owner) && valid(repo)).then_some((owner, repo))
}

fn blob_oid<'a>(entry: &'a [u8], path: &[u8]) -> Option<&'a str> {
    let mut fields = entry.strip_suffix(&[0])?.splitn(2, |&byte| byte == b'\t');
    let (metadata, name) = (fields.next()?, fields.next()?);
    if name != path {
        return None;
    }
    let metadata = std::str::from_utf8(metadata).ok()?;
    let oid = metadata
        .strip_prefix("100644 blob ")
        .or_else(|| metadata.strip_prefix("100755 blob "))?;
    (matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(oid)
}

fn push_url_path(link: &mut String, path: &[u8]) {
    for &byte in path {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            link.push(char::from(byte));
        } else {
            write!(link, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
}

fn lines_match(live: &str, upstream: &str, lines: RangeInclusive<usize>) -> bool {
    let mut live = live.lines().skip(*lines.start());
    let mut upstream = upstream.lines().skip(*lines.start());
    lines
        .into_iter()
        .all(|_| matches!((live.next(), upstream.next()), (Some(a), Some(b)) if a == b))
}
