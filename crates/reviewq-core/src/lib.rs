//! Shared ReviewQ use-case contracts for service adapters, and `Core`, the one value that opens
//! the store with every feature's tables and holds the features' memory between calls.

use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use reviewq_protocol::tools::ToolNames;
use reviewq_protocol::tools::deadlines::LONG;
use reviewq_protocol::tools::validate::Validators;
use reviewq_store::events::{Subscription, Topic};
use reviewq_store::{Schema, StoppedStore, Store, StoreIdentity};
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::watch;

pub use error::{Error, Result};
pub use sessions::WATCH_TICK;

use crate::providers::agents::registry::AgentRegistration;
use crate::reports::DISPLAY_CACHE;

pub mod actions;
pub mod actor;
pub mod changes;
mod cursor;
pub mod decisions;
pub mod error;
pub mod events;
pub mod followups;
pub mod launch;
pub mod markdown;
pub mod notifications;
pub mod page_fit;
pub mod providers;
pub mod queue;
mod receipts;
pub mod reports;
pub mod retry;
mod rows;
pub mod search;
pub mod sessions;
pub mod settings;
pub mod settling;
pub mod system;
pub mod transcripts;

/// The running core. Cheap to clone; every clone is the same core.
#[derive(Clone)]
pub struct Core(Arc<Inner>);

impl Core {
    /// Builds the features' memory, opens the store with every owner's schema and SQL
    /// functions, and waits at most `LONG` for room in its queues. The store's own error is
    /// returned unchanged, because `reviewq serve` prints it.
    pub async fn open(options: Options) -> Result<Self, reviewq_store::Error> {
        let sessions = sessions::State::new();
        let store = Store::open(
            options.database,
            schemas(Some(&sessions), options.agents),
            LONG,
        )
        .await?;
        let reports = reports::State::new(store.cache(DISPLAY_CACHE));
        let directory = store.folder().path().parent().map(Path::to_owned);
        Ok(Self(Arc::new_cyclic(|inner| Inner {
            store,
            providers: OnceLock::new(),
            tool_names: OnceLock::new(),
            validators: OnceLock::new(),
            cursor_key: options.cursor_key,
            sends_allowed: options.sends_allowed,
            sessions,
            reports,
            markdown: markdown::State::new(),
            decisions: decisions::State::default(),
            queue: queue::State::default(),
            settings: settings::State::default(),
            launch: launch::State::new(!options.validation, options.stopping),
            settling: settling::Settling::default(),
            transcripts: transcripts::State::new(WeakCore(inner.clone()), directory),
        })))
    }

    /// Whether a stopped database opens with this build and its `agents`, without building any
    /// feature's memory. The store's own error, so the installer can tell another build's data
    /// apart.
    pub async fn probe(
        database: AbsolutePath,
        agents: &'static [AgentRegistration],
    ) -> Result<StoreIdentity, reviewq_store::Error> {
        Store::probe(database, schemas(None, agents)).await
    }

    /// The uninstaller's hold on a stopped data directory, checked against the same owners and
    /// steps as `probe`.
    pub fn hold_stopped(
        database: &AbsolutePath,
        agents: &'static [AgentRegistration],
    ) -> Result<Option<StoppedStore>, reviewq_store::Error> {
        Store::hold_stopped(database, &schemas(None, agents))
    }

    /// Holds the built providers. Called once at start-up, before any route or job starts; a
    /// second call is `Internal`.
    pub fn install_providers(&self, registries: providers::Registries) -> Result<(), Error> {
        self.0
            .providers
            .set(registries)
            .map_err(|_| Error::Internal)
    }

    /// Holds the provider names every text an agent reads from a tool gives, which
    /// `Registries::tool_names` builds once from the installed providers, and writes the
    /// reports' rules and compiles the reviewing tools' input validators with them. Called once
    /// at start-up, after `install_providers` and before the first tool call; a second call is
    /// `Internal`.
    pub fn install_tool_names(&self, names: ToolNames) -> Result<(), Error> {
        self.0.reports.install_rules(&names)?;
        self.0
            .validators
            .set(Validators::new(&names))
            .map_err(|_| Error::Internal)?;
        self.0.tool_names.set(names).map_err(|_| Error::Internal)
    }

    pub fn store(&self) -> &Store {
        &self.0.store
    }

    /// The built providers; `Unavailable` before start-up installed them.
    pub fn providers(&self) -> Result<&providers::Registries, Error> {
        self.0.providers.get().ok_or(Error::Unavailable)
    }

    /// The provider names the tool texts give; `Unavailable` before start-up installed them.
    pub fn tool_names(&self) -> Result<&ToolNames, Error> {
        self.0.tool_names.get().ok_or(Error::Unavailable)
    }

    /// The reviewing tools' input validators; `Unavailable` before start-up installed the
    /// provider names.
    pub fn validators(&self) -> Result<&Validators, Error> {
        self.0.validators.get().ok_or(Error::Unavailable)
    }

    /// Whether this service may send to agents and post: not in a validation run, and only
    /// with an agent set up here.
    pub fn sends_allowed(&self) -> bool {
        self.0.sends_allowed
    }

    pub fn markdown(&self) -> markdown::Markdown<'_> {
        markdown::Markdown { core: self }
    }

    /// Wakes after each commit that touched one of `topics`, such as `sessions::DELIVERY`.
    pub fn subscribe(&self, topics: &[Topic]) -> Subscription {
        self.0.store.subscribe(topics)
    }

    /// Refuses new work, drains what the store accepted and joins its workers.
    pub async fn close(&self) -> Result<(), Error> {
        Ok(self.0.store.close(Store::CLOSE_DEADLINE).await?)
    }

    /// A handle on this core that does not keep it open.
    pub fn downgrade(&self) -> WeakCore {
        WeakCore(Arc::downgrade(&self.0))
    }
}

/// The store and the memory features keep between calls.
struct Inner {
    store: Store,
    /// The agent, Git hosting and issue tracker registries, set once at start-up.
    providers: OnceLock<providers::Registries>,
    /// The provider names the tool texts give, built once from the registries at start-up.
    tool_names: OnceLock<ToolNames>,
    /// The reviewing tools' input validators, compiled once with the provider names.
    validators: OnceLock<Validators>,
    /// Seals page cursors.
    cursor_key: [u8; 32],
    /// Whether this service may send to agents and post.
    sends_allowed: bool,
    /// The presence watch behind `reviewq_presence_live` and `reviewq_presence_gone`.
    sessions: sessions::State,
    /// The report display index's build slots and its one side database.
    reports: reports::State,
    /// The prepared tables and the indexed long table.
    markdown: markdown::State,
    /// The checkpoints the review page handed out.
    decisions: decisions::State,
    /// The archive's membership cache and the sprint-load lock.
    queue: queue::State,
    /// The Git hosting and issue tracker connections open for the current settings revision.
    settings: settings::State,
    /// The line of launches.
    launch: launch::State,
    /// The steps the settling task reads until the agent's record settles them.
    settling: settling::Settling,
    /// The transcript file reads and the shared change watchers.
    transcripts: transcripts::State,
}

/// What the program passes in: what is not in the database.
pub struct Options {
    pub database: AbsolutePath,
    /// Random per process, so a page cursor never outlives a restart.
    pub cursor_key: [u8; 32],
    /// Whether this service may send to agents and post: not in a validation run, and only
    /// with an agent set up here.
    pub sends_allowed: bool,
    /// A validation run, whose line of launches refuses every launch at once.
    pub validation: bool,
    /// Turns true when the service begins to stop, before the store closes: a launch that ends
    /// then keeps its saved place, so the next start resumes it.
    pub stopping: watch::Receiver<bool>,
    /// Every agent this build registers, whose own tables the store makes after the features'.
    pub agents: &'static [AgentRegistration],
}

/// A core that what it holds reaches without keeping it open: its own memory, and the agents
/// in its registry.
#[derive(Clone)]
pub struct WeakCore(Weak<Inner>);

impl WeakCore {
    /// The core while it is open; `Unavailable` once it is gone.
    pub fn upgrade(&self) -> Result<Core, Error> {
        self.0.upgrade().map(Core).ok_or(Error::Unavailable)
    }
}

/// Every owner's schema after the store's own, in run order. With `sessions`, the owners
/// carry their SQL functions; a connection that only inspects a file needs none. `settings`,
/// `queue`, `sessions`, `launch`, `reports`, `followups`, `actions`, `decisions`,
/// `notifications` and `transcripts` run first, then each of `agents` in list order under its
/// ID: none of them makes an index or trigger on another's tables, and a view or a foreign key
/// may name a table a later step makes.
fn schemas(state: Option<&sessions::State>, agents: &'static [AgentRegistration]) -> Vec<Schema> {
    let queue = queue::SCHEMA;
    let sessions = sessions::SCHEMA;
    let (queue, sessions) = match state {
        Some(state) => (
            queue.with_functions(Arc::new(queue::sql_functions)),
            sessions.with_functions(state.sql_functions()),
        ),
        None => (queue, sessions),
    };
    let features = [
        settings::SCHEMA,
        queue,
        sessions,
        launch::SCHEMA,
        reports::SCHEMA,
        followups::SCHEMA,
        actions::SCHEMA,
        decisions::SCHEMA,
        notifications::SCHEMA,
        transcripts::SCHEMA,
    ];
    let agents = agents
        .iter()
        .map(|agent| Schema::new(agent.descriptor.id, agent.schema_steps));
    features.into_iter().chain(agents).collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use reviewq_protocol::api::actions::{ActionState, Approval, Evidence, Intent};
    use reviewq_protocol::api::decisions::Disposition;
    use reviewq_protocol::api::followups::{BatchState, MonitorState, NextAction, ResultKind};
    use reviewq_protocol::api::notifications::{NotificationKind, NotificationSource};
    use reviewq_protocol::api::queue::RefreshState;
    use reviewq_protocol::api::reports::{
        Coverage, FailureKind, FindingConclusion, PassKind, PassState, Publication, Severity,
        Verdict,
    };
    use reviewq_protocol::tools::Tool;
    use reviewq_utils::fs::AbsolutePath;

    use super::{Core, Error, Options};
    use crate::decisions::DecisionOperation;
    use crate::followups::ObservationKind;
    use crate::notifications::{DesktopReason, DesktopReceiptState};
    use crate::reports::{DraftFindingState, ReportFailureState};
    use crate::sessions::PollingLeaseState;

    /// A schema step's text is fixed, so each value list it repeats in a check or a partial index
    /// is compared with the one list the code reads and writes: the object, its column, and the
    /// values the `IN (...)` after that column must hold, in any order.
    #[test]
    fn schema_value_lists_match_their_enums() {
        let lists: Vec<(&str, &str, Vec<&str>)> = vec![
            ("actions", "intent", texts(Intent::ALL, Intent::as_str)),
            (
                "actions",
                "state",
                texts(ActionState::ALL, ActionState::as_str),
            ),
            (
                "actions",
                "approval_state",
                texts(Approval::ALL, Approval::as_str),
            ),
            (
                "action_due",
                "state",
                texts(ActionState::OPEN, ActionState::as_str),
            ),
            (
                "action_targets",
                "evidence_state",
                texts(Evidence::ALL, Evidence::as_str),
            ),
            (
                "followup_monitors",
                "state",
                texts(MonitorState::ALL, MonitorState::as_str),
            ),
            (
                "followup_observations",
                "kind",
                texts(ObservationKind::ALL, ObservationKind::as_str),
            ),
            (
                "followup_batches",
                "state",
                texts(BatchState::ALL, BatchState::as_str),
            ),
            (
                "followup_one_active",
                "state",
                texts(BatchState::ACTIVE, BatchState::as_str),
            ),
            (
                "followup_results",
                "kind",
                texts(ResultKind::ALL, ResultKind::as_str),
            ),
            (
                "followup_assessments",
                "next_action",
                texts(NextAction::ALL, NextAction::as_str),
            ),
            (
                "followup_command_receipts",
                "state",
                texts(MonitorState::ALL, MonitorState::as_str),
            ),
            (
                "review_decisions",
                "disposition",
                texts(Disposition::ALL, Disposition::as_str),
            ),
            (
                "review_decision_receipts",
                "operation",
                texts(DecisionOperation::ALL, DecisionOperation::as_str),
            ),
            (
                "review_decision_receipts",
                "disposition",
                texts(Disposition::ALL, Disposition::as_str),
            ),
            (
                "notifications",
                "source",
                texts(NotificationSource::ALL, NotificationSource::as_str),
            ),
            (
                "notifications",
                "kind",
                texts(NotificationKind::ALL, NotificationKind::as_str),
            ),
            (
                "desktop_receipts",
                "state",
                texts(DesktopReceiptState::ALL, DesktopReceiptState::as_str),
            ),
            (
                "desktop_receipts",
                "reason",
                texts(DesktopReason::ALL, DesktopReason::as_str),
            ),
            (
                "queue_refresh_attempts",
                "state",
                texts(RefreshState::ALL, RefreshState::as_str),
            ),
            (
                "report_versions",
                "verdict",
                texts(Verdict::ALL, Verdict::as_str),
            ),
            (
                "report_versions",
                "coverage",
                texts(Coverage::ALL, Coverage::as_str),
            ),
            (
                "report_draft_changes",
                "severity",
                texts(Severity::ALL, Severity::as_str),
            ),
            (
                "report_draft_changes",
                "conclusion",
                texts(FindingConclusion::ALL, FindingConclusion::as_str),
            ),
            (
                "finding_dispositions",
                "publication",
                texts(Publication::ALL, Publication::as_str),
            ),
            (
                "review_passes",
                "kind",
                texts(PassKind::ALL, PassKind::as_str),
            ),
            (
                "review_passes",
                "state",
                texts(PassState::ALL, PassState::as_str),
            ),
            (
                "report_tool_calls",
                "tool",
                Tool::ALL
                    .iter()
                    .filter(|tool| tool.is_recorded())
                    .map(|tool| tool.as_str())
                    .collect(),
            ),
            (
                "report_delivery_failures",
                "kind",
                texts(FailureKind::ALL, FailureKind::as_str),
            ),
            (
                "report_delivery_failures",
                "state",
                texts(ReportFailureState::ALL, ReportFailureState::as_str),
            ),
            (
                "report_draft_findings",
                "state",
                texts(DraftFindingState::ALL, DraftFindingState::as_str),
            ),
            (
                "polling_leases",
                "state",
                texts(PollingLeaseState::ALL, PollingLeaseState::as_str),
            ),
            (
                "polling_leases_one_open",
                "state",
                texts(PollingLeaseState::OPEN, PollingLeaseState::as_str),
            ),
        ];
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(temp.path().join("lists.sqlite3")).unwrap();
        let mut schema = runtime.block_on(async {
            let core = Core::open(Options {
                database: path,
                cursor_key: [0; 32],
                sends_allowed: false,
                validation: false,
                stopping: tokio::sync::watch::channel(false).1,
                agents: &[],
            })
            .await
            .unwrap();
            let mut names: Vec<String> = lists
                .iter()
                .map(|(name, _, _)| (*name).to_owned())
                .collect();
            names.push("report_tool_call_closing".to_owned());
            let schema = core
                .store()
                .read(move |db| {
                    names
                        .iter()
                        .map(|name| {
                            db.query_row(
                                "SELECT sql FROM sqlite_schema WHERE name=?1",
                                [name],
                                |row| row.get::<_, String>(0),
                            )
                            .map_err(Error::from)
                        })
                        .collect::<Result<Vec<_>, Error>>()
                })
                .await
                .unwrap();
            core.close().await.unwrap();
            schema
        });
        let closing = schema.pop().unwrap();
        let closing_tool = format!("WHERE tool = '{}'", Tool::SubmitReview.as_str());
        assert!(closing.contains(&closing_tool), "{closing}");
        // The settle view repeats the pass-state rule: both copies stay one text.
        assert!(
            include_str!("reports/tables.sql").contains(crate::reports::passes::EFFECTIVE_STATE)
        );
        for ((name, column, expected), sql) in lists.into_iter().zip(schema) {
            let mut expected = expected;
            expected.sort_unstable();
            assert_eq!(listed(&sql, column), Some(expected), "{name}.{column}");
        }
    }

    fn texts<T: Copy>(values: &[T], text: fn(T) -> &'static str) -> Vec<&'static str> {
        values.iter().map(|value| text(*value)).collect()
    }

    /// The sorted values of the `IN (...)` that follows `column` as a whole word in `sql`.
    fn listed<'sql>(sql: &'sql str, column: &str) -> Option<Vec<&'sql str>> {
        let pattern = format!("{column} IN (");
        let start = sql.match_indices(&pattern).find_map(|(at, _)| {
            let before = sql[..at].chars().next_back();
            (!before.is_some_and(|c| c.is_alphanumeric() || c == '_')).then_some(at + pattern.len())
        })?;
        let end = start + sql[start..].find(')')?;
        let mut values: Vec<&str> = sql[start..end]
            .split(',')
            .map(|value| value.trim().trim_matches('\''))
            .collect();
        values.sort_unstable();
        Some(values)
    }
}
