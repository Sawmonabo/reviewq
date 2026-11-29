use std::os::unix::fs::PermissionsExt;

use reviewq_app::access::AppError;
use reviewq_app::sources::{HistoryPage, ProjectHistoryRow, ProjectHistoryStore};
use reviewq_app::workspace::ConfiguredProject;
use reviewq_domain::identity::{GitLabOrigin, MergeRequestIid, ProjectId, TicketKey};
use reviewq_domain::session::AbsolutePath;

use crate::SqliteStore;

fn key(text: &str) -> TicketKey {
    text.parse().unwrap()
}

fn row(iid: u64, updated_at_ms: i64, closed: bool, ticket: &str) -> ProjectHistoryRow {
    ProjectHistoryRow {
        iid: MergeRequestIid::try_from(iid).unwrap(),
        title: format!("{ticket} Retry the export"),
        branch: "feature/export".into(),
        updated_at_ms,
        closed,
        keys: vec![key(ticket)],
    }
}

/// Two scans of one project can save pages in any order, so a page never undoes a newer one,
/// brings back a merge request a newer one removed, or moves the watermark back; a page that no longer joins the stored history, or one
/// read under other settings, is refused.
#[test]
fn saved_pages_keep_the_newest_update_and_refuse_a_gap() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("history.sqlite3")).unwrap();
        let store = SqliteStore::open(path).await.unwrap();
        store
            .write(|tx| {
                tx.sql.execute(
                    "INSERT INTO configured_projects VALUES('https://git.example',1)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let project = ConfiguredProject {
            origin: GitLabOrigin::from_canonical("https://git.example").unwrap(),
            project_id: ProjectId::try_from(1_u64).unwrap(),
        };
        let start = store.project_history_start(project.clone()).await.unwrap();
        assert_eq!(start.watermark, None);
        let save = |from, rows, watermark| {
            store.save_project_history(
                project.clone(),
                HistoryPage {
                    settings: start.settings,
                    from,
                    rows,
                    watermark,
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
                    .map(|candidate| candidate.iid.get())
                    .collect::<Vec<_>>()
            }
        };
        let watermark = || async {
            store
                .project_history_start(project.clone())
                .await
                .unwrap()
                .watermark
        };

        save(
            None,
            vec![row(1, 1_000, true, "RQ-1"), row(2, 2_000, true, "RQ-2")],
            2_000,
        )
        .await
        .unwrap();
        assert_eq!(holding("RQ-1").await, [1]);

        // A slower scan saves an older read of !1 after: the newer one stays.
        save(Some(400), vec![row(1, 500, true, "RQ-9")], 500)
            .await
            .unwrap();
        assert_eq!(holding("RQ-1").await, [1]);
        assert_eq!(holding("RQ-9").await, Vec::<u64>::new());
        assert_eq!(watermark().await, Some(2_000));

        // !1 reopened later: the history no longer holds it.
        save(Some(1_940), vec![row(1, 3_000, false, "RQ-1")], 3_000)
            .await
            .unwrap();
        assert_eq!(holding("RQ-1").await, Vec::<u64>::new());
        assert_eq!(watermark().await, Some(3_000));

        // A slower scan that read !1 before it reopened saves after: it stays out.
        save(Some(400), vec![row(1, 1_000, true, "RQ-1")], 1_000)
            .await
            .unwrap();
        assert_eq!(holding("RQ-1").await, Vec::<u64>::new());

        // A page read from past the watermark would leave a gap.
        assert!(matches!(
            save(Some(3_001), vec![row(3, 3_500, true, "RQ-3")], 3_500).await,
            Err(AppError::Conflict)
        ));
        store
            .write(|tx| {
                tx.sql.execute(
                    "UPDATE service_state SET settings_revision=settings_revision+1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            save(Some(2_940), vec![row(3, 3_500, true, "RQ-3")], 3_500).await,
            Err(AppError::StaleRevision)
        ));
        assert_eq!(watermark().await, Some(3_000));
        assert_eq!(holding("RQ-2").await, [2]);
    });
}
