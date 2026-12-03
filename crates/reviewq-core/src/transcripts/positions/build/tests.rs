use std::fs::{File, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use reviewq_protocol::ids::{AgentSessionId, SessionKey};
use reviewq_utils::fs::AbsolutePath;

use super::build;
use crate::providers::agents::identity::AgentBinding;
use crate::providers::agents::transcript::{FileLayout, ToolProof, TranscriptFormat};
use crate::transcripts::file::FileSource;
use crate::transcripts::file::locate::IdentityRecord;
use crate::transcripts::file::position;
use crate::transcripts::file::positions::{Mark, RowMarks, Targets};
use crate::transcripts::file::records::{
    BodyField, BodySink, Part, Projection, Record, RecordScope, RowReader, Window,
};
use crate::transcripts::positions::{Lookup, rows};
use crate::transcripts::session::TranscriptParent;
use crate::{Core, Error, Result};

/// The bytes of every row of the test file, its newline included.
const ROW: u64 = 32;
/// The rows that hold a call, each keyed `p<row>`.
const HOLDERS: [u64; 4] = [5, 10, 40, 60];

static FORMAT: Plain = Plain {
    marked: AtomicUsize::new(0),
};

/// One step 2 lookup and the build it asks for, by row: the holder looked for, the row looked
/// before, the row the lookup says the build starts from, and the stored ranges after it.
struct Request {
    holder: u64,
    before: u64,
    from: u64,
    ranges: &'static [(u64, u64)],
}

/// Rows of plain text, where `call <key>` holds a call; it counts the rows it reads for marks.
struct Plain {
    marked: AtomicUsize,
}

impl TranscriptFormat for Plain {
    fn agent(&self) -> &'static str {
        "agent"
    }

    fn layout(&self) -> FileLayout {
        unreachable!("A build never walks the layout.")
    }

    fn names_session(&self, _name: &str, _session: &str) -> bool {
        unreachable!("A build never walks the layout.")
    }

    fn discovers(&self, _parent: Option<&TranscriptParent>) -> bool {
        unreachable!("A build never walks the layout.")
    }

    fn path_fits(
        &self,
        _candidate: &Path,
        _depth: usize,
        _session: &str,
        _parent: Option<&TranscriptParent>,
    ) -> bool {
        unreachable!("A build never walks the layout.")
    }

    fn read_identity(&self, _input: &mut dyn Read) -> Result<IdentityRecord> {
        unreachable!("A build never proves the session.")
    }

    fn identity_matches(
        &self,
        _record: &IdentityRecord,
        _binding: &AgentBinding,
        _parent: Option<&TranscriptParent>,
    ) -> bool {
        unreachable!("A build never proves the session.")
    }

    fn root_session(&self, _parent: Option<&TranscriptParent>) -> Option<AgentSessionId> {
        None
    }

    fn project(
        &self,
        _reader: &mut RowReader<'_>,
        _scope: RecordScope<'_>,
        _window: Window,
        _output: &mut BodySink<'_>,
    ) -> Result<Projection> {
        unreachable!("A build reads only marks.")
    }

    fn body_field(&self, _record: &Record, _part: &Part) -> Result<BodyField> {
        unreachable!("A build reads only marks.")
    }

    fn tool_proof<'a>(&self, _file: &'a File, _cancel: &'a AtomicBool) -> Box<dyn ToolProof + 'a> {
        unreachable!("A build reads only marks.")
    }

    fn marks(&self, input: &mut dyn Read) -> RowMarks {
        self.marked.fetch_add(1, Ordering::Relaxed);
        let mut row = String::new();
        let _ = input.read_to_string(&mut row);
        RowMarks {
            call_holder: row.trim_end().strip_prefix("call ").map(str::to_owned),
            plan: false,
        }
    }
}

// A build that started at the start of a stored range made a second range below it, which the
// lookup never reads: the far result stayed an empty row, and every later read started an
// empty build. A join then passed over the range below it.
#[tokio::test]
async fn a_build_extends_the_range_it_starts_at_and_joins_the_one_below() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), Permissions::from_mode(0o700)).unwrap();
    let database = AbsolutePath::from_canonical(temp.path().join("q.sqlite3")).unwrap();
    let core = Core::open(crate::Options {
        database,
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: &[],
    })
    .await
    .unwrap();
    core.store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO settings_projects VALUES('https://git.example',1);
                 INSERT INTO reviews(review_id,origin,project_id,iid,project_path,title,head_sha,
                   state,updated_at_ms)
                   VALUES('review','https://git.example',1,7,'billing/api','Retries',
                   printf('%040d',0),'open',0);
                 INSERT INTO runs VALUES('run','review','agent:lead',0);
                 INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,state,
                   delivery,reports_presence,run_activity_holds_messages)
                   VALUES('agent:lead','run','agent',CAST('/agent' AS BLOB),'lead',
                   CAST('/work' AS BLOB),'idle','direct',0,1);",
            )?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    let path = temp.path().join("transcript");
    let mut file = File::create(&path).unwrap();
    for row in 0..100 {
        let text = if HOLDERS.contains(&row) {
            format!("call p{row}")
        } else {
            format!("row {row}")
        };
        writeln!(file, "{text:<31}").unwrap();
    }
    let generation = position::generation(&source(&path)).unwrap();
    let key = SessionKey::new("agent:lead").unwrap();
    let weak = core.downgrade();
    let requests = [
        Request {
            holder: 60,
            before: 80,
            from: 80,
            ranges: &[(60, 80)],
        },
        // The range reaches row 70 but stops at row 60, so the build starts at its start.
        Request {
            holder: 40,
            before: 70,
            from: 60,
            ranges: &[(40, 80)],
        },
        Request {
            holder: 10,
            before: 20,
            from: 20,
            ranges: &[(10, 20), (40, 80)],
        },
        // From row 40 the build meets the range below at row 20 and reads on from row 10.
        Request {
            holder: 5,
            before: 70,
            from: 40,
            ranges: &[(5, 80)],
        },
    ];
    for Request {
        holder,
        before,
        from,
        ranges,
    } in requests
    {
        let parent = format!("p{holder}");
        assert!(
            matches!(lookup(&core, &generation, &parent, before).await,
                Lookup::NotKnown { from: start } if start == from * ROW),
            "p{holder} was not asked for from row {from}"
        );
        let request = || {
            let targets = Targets {
                parents: [parent.clone()].into(),
                plan: false,
            };
            let path = path.clone();
            build(&weak, &key, &generation, (from * ROW, targets), move |_| {
                Ok(source(&path))
            })
        };
        request().await.unwrap();
        assert!(
            matches!(lookup(&core, &generation, &parent, before).await,
                Lookup::Rows { offsets, .. } if offsets == [holder * ROW]),
            "the lookup did not find p{holder} after its build"
        );
        let state = stored(&core).await;
        let expected: Vec<(u64, u64)> = ranges
            .iter()
            .map(|(start, end)| (start * ROW, end * ROW))
            .collect();
        assert_eq!(
            state.0, expected,
            "the ranges after the build for p{holder}"
        );
        let marked = FORMAT.marked.load(Ordering::Relaxed);
        request().await.unwrap();
        assert_eq!(
            FORMAT.marked.load(Ordering::Relaxed),
            marked,
            "a repeated request for p{holder} read rows"
        );
        assert_eq!(
            stored(&core).await,
            state,
            "a repeated request for p{holder} stored something"
        );
    }
}

/// The test file as a build opens it.
fn source(path: &Path) -> FileSource {
    FileSource {
        file: File::open(path).unwrap(),
        format: &FORMAT,
        session_id: AgentSessionId::new("session").unwrap(),
        fingerprint: [0; 32],
        root_session: None,
        path: path.to_owned(),
    }
}

async fn lookup(core: &Core, generation: &str, parent: &str, before: u64) -> Lookup {
    let (generation, parent) = (generation.to_owned(), parent.to_owned());
    core.store()
        .read(move |db| {
            rows::lookup(
                db,
                ("agent:lead", &generation),
                (Mark::CallHolder, &parent),
                before * ROW,
            )
        })
        .await
        .unwrap()
}

/// The stored ranges, the stored rows and the event journal's head.
async fn stored(core: &Core) -> (Vec<(u64, u64)>, i64, u64) {
    core.store()
        .read(|db| {
            let mut query = db.prepare(
                "SELECT start_offset,end_offset FROM transcript_position_ranges
                 ORDER BY start_offset",
            )?;
            let ranges = query
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?
                .map(|range| {
                    let (start, end) = range?;
                    Ok((u64::try_from(start).unwrap(), u64::try_from(end).unwrap()))
                })
                .collect::<rusqlite::Result<Vec<(u64, u64)>>>()?;
            let marks = db.query_row("SELECT count(*) FROM transcript_positions", [], |row| {
                row.get(0)
            })?;
            Ok::<_, Error>((ranges, marks, reviewq_store::events::head(db)?))
        })
        .await
        .unwrap()
}
