use std::os::unix::fs::PermissionsExt;

use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use reviewq_utils::fs::AbsolutePath;

use crate::Core;
use crate::Error;
use crate::providers::git_hosting::GitHostingOrigin;
use crate::providers::git_hosting::provider::ProjectHistoryRow;
use crate::providers::git_hosting::reviews::ConfiguredProject;
use crate::queue::history::{HistoryPage, ProjectHistoryStore};

fn key(text: &str) -> TicketKey {
    text.parse().unwrap()
}

fn row(iid: u64, updated_at_ms: i64, closed: bool, ticket: &str) -> ProjectHistoryRow {
    ProjectHistoryRow {
        iid: MergeRequestIid::new(&iid.to_string()).unwrap(),
        title: format!("{ticket} Retry the export"),
        branch: "feature/export".into(),
        updated_at_ms,
        closed,
        keys: vec![key(ticket)],
    }
}

/// Two scans of one project can save pages in any order, so a page never undoes a newer one,
/// brings back a merge request a newer one removed, or moves the watermark back. A scan that
/// resumed past the watermark saves its rows but leaves the watermark, and a page read from a
/// time into a cleared history, or one read under other settings, is refused.
#[test]
fn saved_pages_keep_the_newest_update_and_join_up() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("history.sqlite3")).unwrap();
        let store = Core::open(crate::Options {
            database: path,
            cursor_key: [0; 32],
            sends_allowed: false,
            validation: false,
            stopping: tokio::sync::watch::channel(false).1,
            agents: &[],
        })
        .await
        .unwrap();
        store
            .store()
            .write(|tx| {
                tx.execute(
                    "INSERT INTO settings_projects VALUES('https://git.example',1)",
                    [],
                )?;
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
        let project = ConfiguredProject {
            origin: GitHostingOrigin::from_canonical("https://git.example").unwrap(),
            project_id: ProjectId::new("1").unwrap(),
        };
        let start = store.project_history_start(project.clone()).await.unwrap();
        assert_eq!(start.watermark, None);
        let save = |from, rows, watermark, resume| {
            store.save_project_history(
                project.clone(),
                HistoryPage {
                    settings: start.settings,
                    from,
                    rows,
                    watermark,
                    resume,
                },
            )
        };
        let holding = |ticket: &str| {
            let project = project.clone();
            let ticket = key(ticket);
            let store = &store;
            async move {
                store
                    .project_history_candidates(project, vec![ticket])
                    .await
                    .unwrap()
                    .unwrap()
                    .into_iter()
                    .map(|candidate| candidate.iid.as_str().parse::<u64>().unwrap())
                    .collect::<Vec<_>>()
            }
        };
        let position = || async {
            let start = store.project_history_start(project.clone()).await.unwrap();
            (start.watermark, start.resume)
        };

        save(
            None,
            vec![row(1, 1_000, true, "RQ-1"), row(2, 2_000, true, "RQ-2")],
            2_000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(holding("RQ-1").await, [1]);

        // A slower scan saves an older read of !1 after: the newer one stays.
        save(Some(400), vec![row(1, 500, true, "RQ-9")], 500, None)
            .await
            .unwrap();
        assert_eq!(holding("RQ-1").await, [1]);
        assert_eq!(holding("RQ-9").await, Vec::<u64>::new());
        assert_eq!(position().await, (Some(2_000), None));

        // !1 reopened later: the history no longer holds it.
        save(
            Some(1_940),
            vec![row(1, 3_000, false, "RQ-1")],
            3_000,
            Some(2_999),
        )
        .await
        .unwrap();
        assert_eq!(holding("RQ-1").await, Vec::<u64>::new());
        assert_eq!(position().await, (Some(3_000), Some(2_999)));

        // A slower scan that read !1 before it reopened saves after: it stays out.
        save(
            Some(400),
            vec![row(1, 1_000, true, "RQ-1")],
            1_000,
            Some(2_999),
        )
        .await
        .unwrap();
        assert_eq!(holding("RQ-1").await, Vec::<u64>::new());

        // A scan that resumed past the watermark read to the end: its rows are kept, but what
        // it skipped is not proven read, so the watermark stays and the next scan starts there.
        save(Some(3_001), vec![row(3, 3_500, true, "RQ-3")], 3_500, None)
            .await
            .unwrap();
        assert_eq!(holding("RQ-3").await, [3]);
        assert_eq!(position().await, (Some(3_000), None));

        // A history cleared since a scan began takes no page read from a time.
        store
            .store()
            .write(|tx| {
                tx.execute("UPDATE project_history SET valid=0", [])?;
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
        assert!(matches!(
            save(Some(3_000), vec![row(3, 3_500, true, "RQ-3")], 3_500, None).await,
            Err(Error::Conflict)
        ));
        store
            .store()
            .write(|tx| {
                tx.execute("UPDATE settings_revision SET revision=revision+1", [])?;
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
        assert!(matches!(
            save(None, vec![row(3, 3_500, true, "RQ-3")], 3_500, None).await,
            Err(Error::StaleRevision)
        ));
        assert_eq!(position().await, (None, None));
    });
}
