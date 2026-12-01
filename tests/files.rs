use den::document::{Document, Transaction};

#[test]
fn no_op_save_preserves_bytes_including_final_newline_and_mixed_endings() {
    let dir = tempfile::tempdir().unwrap();
    for (i, bytes) in [
        b"".as_slice(),
        b"abc",
        b"abc\n",
        b"abc\r\n",
        b"a\r\nb\nc",
        "e\u{301}👩‍💻\r\n".as_bytes(),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.path().join(format!("{i}.txt"));
        std::fs::write(&path, bytes).unwrap();
        let mut d = Document::open(&path).unwrap();
        let request = d.prepare_save(0).unwrap();
        d.finish_save(request.write().unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(!d.is_dirty());
    }
}

#[test]
fn new_file_is_not_created_until_save_and_failed_utf8_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.txt");
    let mut d = Document::open(&path).unwrap();
    assert!(!path.exists());
    d.apply(Transaction::replace(0..0, "new"), 0, 3).unwrap();
    let saved = d.prepare_save(3).unwrap().write().unwrap();
    d.finish_save(saved);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    assert!(Document::open(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);
}

#[cfg(unix)]
#[test]
fn save_preserves_permissions_and_existing_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let link = dir.path().join("link");
    std::fs::write(&target, "before").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&target, &link).unwrap();
    let mut d = Document::open(&link).unwrap();
    d.apply(Transaction::replace(0..6, "after"), 0, 0).unwrap();
    d.prepare_save(0).unwrap().write().unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "after");
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o640
    );
}
