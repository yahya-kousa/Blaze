use blaze::backend::local::{load, save, SaveResult};
use ropey::Rope;
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
};
use tempfile::tempdir;
#[test]
fn atomic_save_conflicts_and_new_files() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("sample");
    let empty = load(&p).unwrap();
    assert!(empty.stamp.is_none());
    let doc = Rope::from_str("original");
    assert!(matches!(
        save(&p, &doc, None, false).unwrap(),
        SaveResult::Saved(_)
    ));
    let opened = load(&p).unwrap();
    fs::write(&p, "external").unwrap();
    assert!(matches!(
        save(&p, &doc, opened.stamp.as_ref(), false).unwrap(),
        SaveResult::Conflict
    ));
    assert_eq!(fs::read(&p).unwrap(), b"external");
    assert!(matches!(
        save(&p, &doc, opened.stamp.as_ref(), true).unwrap(),
        SaveResult::Saved(_)
    ));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
#[test]
#[cfg(unix)]
fn mode_and_symlink_survive() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempdir().unwrap();
    let p = dir.path().join("real");
    let link = dir.path().join("link");
    fs::write(&p, "a").unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&p, &link).unwrap();
    let doc = load(&link).unwrap();
    save(
        &doc.path,
        &Rope::from_str("updated"),
        doc.stamp.as_ref(),
        false,
    )
    .unwrap();
    assert!(link.is_symlink());
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o640
    );
}
#[test]
fn binary_and_large_streaming_utf8() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("data");
    fs::write(&p, [0xff, 0]).unwrap();
    assert!(load(&p).unwrap().read_only);
    let mut file = fs::File::create(&p).unwrap();
    let block = vec![b'a'; 1 << 20];
    for _ in 0..64 {
        file.write_all(&block).unwrap();
    }
    file.seek(SeekFrom::Start(65538)).unwrap();
    file.write_all("🔥".as_bytes()).unwrap();
    let doc = load(&p).unwrap();
    assert!(!doc.read_only);
    assert_eq!(doc.rope.char(65538), '🔥');
    assert_eq!(doc.rope.len_bytes(), 64 << 20);
}
