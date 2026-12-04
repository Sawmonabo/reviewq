use std::os::unix::fs::PermissionsExt;

use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_utils::fs::AbsolutePath;

use super::publish;
use crate::queue::refresh::RefreshAttempt;
use crate::{Core, Error};

/// A follow-up that saved a merge request's new commit while the refresh ran keeps it, with the
/// tickets it links now: the refresh's older read of that row is not published, and every other
/// row is.
#[tokio::test]
async fn a_row_saved_during_the_refresh_keeps_its_newer_facts() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = AbsolutePath::from_canonical(temp.path().join("publish.sqlite3")).unwrap();
    let core = Core::open(crate::Options {
        database: path,
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: &[],
    })
    .await
    .unwrap();
    let attempt = RefreshAttempt {
        id: EventCursor::try_from(5_u64).unwrap(),
        settings_revision: Revision::try_from(1_u64).unwrap(),
    };
    let rows = core
        .store()
        .write(move |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO settings_projects VALUES('https://git.example','1');
                 INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,
                   state,updated_at_ms,draft,observation_cursor) VALUES
                   ('saved','https://git.example','1','1','group/app','Saved','{b}','open',2000,0,9),
                   ('older','https://git.example','1','2','group/app','Older','{b}','open',1000,0,1);
                 INSERT INTO scoped_issues(board_id,ticket_key,title,project_key,status_id,status)
                   VALUES('7','K-1','One','K','1','Open'),('7','K-2','Two','K','1','Open');
                 INSERT INTO scoped_review_issues VALUES('saved','7','K-1');
                 INSERT INTO staging_owners(owner,kind) VALUES(1,'refresh');
                 INSERT INTO staged_issues(owner,board_id,ticket_key,title,project_key,status_id,status)
                   VALUES(1,'7','K-1','One','K','1','Open'),(1,'7','K-2','Two','K','1','Open');
                 INSERT INTO staged_links VALUES(1,'https://git.example','1','1','7','K-2',1),
                   (1,'https://git.example','1','2','7','K-2',1);
                 INSERT INTO staged_reviews(owner,origin,project_id,iid,project_path,title,head_sha,
                   state,updated_at_ms,draft,discovered) VALUES
                   (1,'https://git.example','1','1','group/app','Saved','{a}','open',1500,0,0),
                   (1,'https://git.example','1','2','group/app','Older','{a}','open',3000,0,0);",
                a = "a".repeat(40),
                b = "b".repeat(40),
            ))?;
            publish(tx, attempt, 1)?;
            let mut rows = tx.prepare(
                "SELECT r.review_id,r.head_sha,a.ticket_key FROM reviews r
                 JOIN scoped_review_issues a USING(review_id) ORDER BY r.review_id",
            )?;
            let rows = rows
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<Result<Vec<(String, String, String)>, _>>()?;
            Ok::<_, Error>(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        rows,
        [
            ("older".to_owned(), "a".repeat(40), "K-2".to_owned()),
            ("saved".to_owned(), "b".repeat(40), "K-1".to_owned()),
        ]
    );
    core.close().await.unwrap();
}
