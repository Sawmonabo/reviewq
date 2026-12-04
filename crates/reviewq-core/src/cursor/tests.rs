use std::os::unix::fs::PermissionsExt;

use reviewq_utils::fs::AbsolutePath;

use crate::{Core, Error};

/// A cursor handed out before a restart opens after it: the key is kept in the database, so a
/// "Next page" click after an update shows the next page, not "cursor expired".
#[tokio::test]
async fn a_cursor_sealed_before_a_restart_opens_after_it() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = AbsolutePath::from_canonical(temp.path().join("cursor.sqlite3")).unwrap();
    let open = || {
        Core::open(crate::Options {
            database: path.clone(),
            sends_allowed: false,
            validation: false,
            stopping: tokio::sync::watch::channel(false).1,
            agents: &[],
        })
    };
    let core = open().await.unwrap();
    let sealed = core.encode_cursor(b"page", &(4_u32, "after")).unwrap();
    core.close().await.unwrap();
    let core = open().await.unwrap();
    let opened: (u32, String) = core.decode_cursor(b"page", &sealed).unwrap();
    assert_eq!(opened, (4, "after".to_owned()));
    assert!(matches!(
        core.decode_cursor::<(u32, String)>(b"other", &sealed),
        Err(Error::CursorExpired)
    ));
    core.close().await.unwrap();
}
