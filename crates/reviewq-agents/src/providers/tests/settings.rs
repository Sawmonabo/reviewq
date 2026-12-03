//! The settings answers with the built Git host and issue tracker, their network reads standing
//! in: which refusal a test, a save or a disconnect gives, and saved settings read back.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use futures_util::future::{BoxFuture, FutureExt};
use reviewq_core::actor::Actor;
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::error::ProblemKind;
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, Identity, SavedConnection,
    VerifiedAccount,
};
use reviewq_core::providers::git_hosting::GitHostingOrigin;
use reviewq_core::providers::git_hosting::descriptor::GitHostingDescriptor;
use reviewq_core::providers::git_hosting::links::LinkTarget;
use reviewq_core::providers::git_hosting::provider::{
    GitHostingConnection, GitHostingIdKind, GitHostingProvider, VerifiedProjects,
};
use reviewq_core::providers::git_hosting::registry::{GitHostingRegistration, GitHostingRegistry};
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::descriptor::IssueTrackerDescriptor;
use reviewq_core::providers::issue_trackers::provider::{
    BoardScope, IssueTrackerConnection, IssueTrackerIdKind, IssueTrackerProvider, VerifiedBoards,
};
use reviewq_core::providers::issue_trackers::registry::{
    IssueTrackerRegistration, IssueTrackerRegistry,
};
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::providers::{ProviderTexts, Registries};
use reviewq_core::settings::workspace::{
    BoardSelectionDraft, CheckoutBinding, RepositoryBinding, RepositoryDraft, WorkspaceDraft,
};
use reviewq_core::settings::{CHANGED, ConnectionLease};
use reviewq_core::{Core, Error, Options};
use reviewq_git_hosting::GIT_HOSTING_PROVIDERS;
use reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS;
use reviewq_protocol::api::settings::{BoardType, Disconnect, SaveSettings, TestConnection};
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_utils::fs::AbsolutePath;
use serde_json::{Map, Value, json};

use crate::providers::{AGENT_PROVIDERS, absent_agents};

const TENANT: &str = "0b0c6d4e-1111-4222-8333-944455556666";

/// A private folder with two checkouts.
struct Folder {
    _root: tempfile::TempDir,
    path: std::path::PathBuf,
    one: String,
}

impl Folder {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), Permissions::from_mode(0o700)).unwrap();
        let path = fs::canonicalize(root.path()).unwrap();
        fs::create_dir(path.join("one")).unwrap();
        let one = path.join("one").to_str().unwrap().to_owned();
        Self {
            _root: root,
            path,
            one,
        }
    }
}

/// The built Git host, its verify and project reads answered here.
struct Hosting(Arc<dyn GitHostingProvider>);

impl GitHostingProvider for Hosting {
    fn descriptor(&self) -> &'static GitHostingDescriptor {
        self.0.descriptor()
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        self.0.normalize(draft)
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move { Ok(account(authority, None)) })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        self.0.catalog(authority, query)
    }

    fn verify_draft_checkout<'a>(
        &'a self,
        connection: &'a SavedConnection,
        project: ProjectId,
        checkout: AbsolutePath,
    ) -> BoxFuture<'a, Result<CheckoutBinding, Error>> {
        self.0.verify_draft_checkout(connection, project, checkout)
    }

    fn verify_projects<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        skill_rule: &'a (dyn Fn(&RepositoryDraft) -> Result<(), Error> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedProjects, Error>> {
        Box::pin(async move {
            let mut repositories = Vec::new();
            for repository in &draft.repositories {
                if repository.checkout.is_none() {
                    skill_rule(repository)?;
                }
                repositories.push(RepositoryBinding {
                    project: repository.project.clone(),
                    path: format!("group/{}", repository.project),
                    checkout: repository.checkout.clone().map(|root| CheckoutBinding {
                        common_dir: AbsolutePath::from_canonical(root.as_path().join(".git"))
                            .unwrap(),
                        root,
                    }),
                    board_selection: repository.board_selection,
                    default_skills: repository.default_skills.clone(),
                });
            }
            Ok(VerifiedProjects { repositories })
        })
    }

    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
        discussions: Arc<DiscussionCache>,
    ) -> Result<GitHostingConnection, Error> {
        self.0.connect(connection, lease, discussions)
    }

    fn canonical_id(&self, kind: GitHostingIdKind, text: &str) -> Option<String> {
        self.0.canonical_id(kind, text)
    }

    fn link(&self, origin: &GitHostingOrigin, target: LinkTarget<'_>) -> Result<String, Error> {
        self.0.link(origin, target)
    }
}

/// The built issue tracker, its verify and board reads answered here.
struct Tracker(Arc<dyn IssueTrackerProvider>);

impl IssueTrackerProvider for Tracker {
    fn descriptor(&self) -> &'static IssueTrackerDescriptor {
        self.0.descriptor()
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        self.0.normalize(draft)
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move { Ok(account(authority, Some(TENANT))) })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        self.0.catalog(authority, query)
    }

    fn valid_board_fields(&self, board: &BoardSelectionDraft) -> bool {
        self.0.valid_board_fields(board)
    }

    fn verify_boards<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        enabled_rule: &'a (dyn Fn(&BoardScope) -> Result<(), Error> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedBoards, Error>> {
        Box::pin(async move {
            let mut boards = Vec::new();
            for selection in &draft.boards {
                let board = BoardScope {
                    label: format!("Board {}", selection.board_id),
                    board_type: BoardType::Scrum,
                    selection: selection.clone(),
                };
                if board.selection.enabled {
                    enabled_rule(&board)?;
                }
                boards.push(board);
            }
            Ok(VerifiedBoards { boards })
        })
    }

    fn canonical_id(&self, kind: IssueTrackerIdKind, text: &str) -> Option<String> {
        self.0.canonical_id(kind, text)
    }

    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>, Error> {
        self.0.connect(connection, lease)
    }

    fn is_key(&self, text: &str) -> bool {
        self.0.is_key(text)
    }
}

/// Each refusal the settings checks name, and drafts breaking two rules, answer as they did:
/// connections first in kind order, then the workspace's local checks, its projects, its boards
/// and its default skills. Only a stored save has woken the settings' subscribers on answering.
#[tokio::test]
async fn settings_refusals_keep_their_order() {
    let folder = Folder::new();
    let core = open(&folder).await;
    let hosting = GIT_HOSTING_PROVIDERS[0].descriptor;
    let tracker = ISSUE_TRACKER_PROVIDERS[0].descriptor;
    let sentence = |texts: &'static ProviderTexts| {
        let error = Error::Provider(texts.problem(ProblemKind::InvalidAddress, None));
        format!("invalid_request \"{error}\"")
    };
    let (address, site) = (sentence(hosting.texts), sentence(tracker.texts));
    let invalid = || "invalid_request \"Invalid request.\"".to_owned();
    let stale = || "stale_revision \"Source revision changed.\"".to_owned();
    let precondition = || "precondition_failed \"Resource precondition failed.\"".to_owned();
    let ok = || "ok".to_owned();
    let (hosting, tracker) = (hosting.id, tracker.id);
    let h = || json!({"origin": "https://h.example"});
    let t = |email: Value, token_type: &str| json!({"site": "https://t.example", "email": email, "tokenType": token_type});
    let t0 = || t(json!("ada@example.com"), "unscoped");
    let replace = || json!({"action": "replace", "value": "secret"});
    let skill = || json!({"name": "review", "path": folder.one.clone()});
    let repo = |id: &str, checkout: Option<&str>, skills: Value| {
        json!({"projectId": id, "path": format!("group/{id}"), "checkout": checkout,
            "boardSelection": "selected", "defaultSkills": skills})
    };
    let plain_repo = || repo("1", None, json!({}));
    let board = |enabled: bool, projects: Value, statuses: Value, keys: Value| {
        json!({"scopeId": "s-1", "boardId": "10", "name": "Board 10", "type": "scrum",
            "enabled": enabled, "projectIds": projects, "reviewStatusIds": statuses,
            "ticketProjectKeys": keys, "teamFilterId": null, "storyPointsField": null})
    };
    let workspace = |boards: Value, repositories: Value, reviewers: Value| json!({"boards": boards, "repositories": repositories, "additionalReviewerIds": reviewers});
    let repos = |repositories: Vec<Value>| workspace(json!([]), json!(repositories), json!([]));
    let on_board = |board: Value| workspace(json!([board]), json!([plain_repo()]), json!([]));
    let both = |hv: Value, tv: Value| vec![(hosting.to_owned(), hv), (tracker.to_owned(), tv)];
    let tokens = || {
        vec![
            (hosting.to_owned(), replace()),
            (tracker.to_owned(), replace()),
        ]
    };
    let save_values =
        |hv: Value, tv: Value| save_body(0, both(hv, tv), tokens(), repos(vec![plain_repo()]));
    let save_workspace = |workspace: Value| save_body(0, both(h(), t0()), tokens(), workspace);
    let twice = || repos(vec![plain_repo(), plain_repo()]);
    let mut skills = Map::new();
    skills.insert(AGENT_PROVIDERS[0].descriptor.id.to_owned(), skill());
    let skills = Value::Object(skills);
    let many = (1..=257)
        .map(|id| repo(&id.to_string(), None, json!({})))
        .collect();
    let long_origin = format!("https://{}.example", "h".repeat(497));
    let long_email = format!("{}@example.com", "a".repeat(309));

    let tests = [
        ("verified", ok(), test_body(0, hosting, h(), replace())),
        (
            "bad address",
            address.clone(),
            test_body(0, hosting, json!({"origin": "nope"}), replace()),
        ),
        (
            "keep with no token saved",
            precondition(),
            test_body(0, hosting, h(), json!({"action": "keep"})),
        ),
        (
            "tracker email",
            invalid(),
            test_body(0, tracker, t(json!("x"), "scoped"), replace()),
        ),
        (
            "unknown provider",
            invalid(),
            test_body(0, "nope", h(), replace()),
        ),
        (
            "tracker with Git hosting values",
            invalid(),
            test_body(0, tracker, h(), replace()),
        ),
        ("stale", stale(), test_body(4, hosting, h(), replace())),
    ];
    let saves = [
        ("257 repositories", invalid(), save_workspace(repos(many))),
        (
            "reviewer ID",
            invalid(),
            save_workspace(workspace(json!([]), json!([]), json!(["abc"]))),
        ),
        (
            "repeated reviewer",
            invalid(),
            save_workspace(workspace(json!([]), json!([]), json!(["5", "5"]))),
        ),
        ("repeated project", invalid(), save_workspace(twice())),
        (
            "board ticket project key",
            invalid(),
            save_workspace(on_board(board(
                false,
                json!([]),
                json!([]),
                json!(["not a key"]),
            ))),
        ),
        (
            "default skill needs a checkout",
            invalid(),
            save_workspace(repos(vec![repo("1", None, skills.clone())])),
        ),
        (
            "enabled board without statuses",
            invalid(),
            save_workspace(on_board(board(true, json!(["1"]), json!([]), json!([])))),
        ),
        (
            "enabled board without a configured project",
            invalid(),
            save_workspace(on_board(board(true, json!([]), json!(["3"]), json!([])))),
        ),
        (
            "bad address",
            address.clone(),
            save_values(json!({"origin": "nope"}), t0()),
        ),
        (
            "empty address",
            address.clone(),
            save_values(json!({"origin": ""}), t0()),
        ),
        (
            "513-byte address",
            address.clone(),
            save_values(json!({"origin": long_origin}), t0()),
        ),
        (
            "bad tracker site",
            site,
            save_values(
                h(),
                json!({"site": "http://t.example", "email": "ada@example.com", "tokenType": "unscoped"}),
            ),
        ),
        (
            "empty email",
            invalid(),
            save_values(h(), t(json!(""), "unscoped")),
        ),
        (
            "321-byte email",
            invalid(),
            save_values(h(), t(json!(long_email), "unscoped")),
        ),
        (
            "token type outside its choices",
            invalid(),
            save_values(h(), t(json!("ada@example.com"), "other")),
        ),
        (
            "missing value",
            invalid(),
            save_values(
                h(),
                json!({"site": "https://t.example", "tokenType": "unscoped"}),
            ),
        ),
        (
            "extra value",
            invalid(),
            save_values(json!({"origin": "https://h.example", "x": "1"}), t0()),
        ),
        (
            "value not text",
            invalid(),
            save_values(h(), t(json!(5), "unscoped")),
        ),
        (
            "unknown provider",
            invalid(),
            save_body(
                0,
                [both(h(), t0()), vec![("nope".to_owned(), h())]].concat(),
                tokens(),
                repos(vec![plain_repo()]),
            ),
        ),
        (
            "missing connection",
            invalid(),
            save_body(
                0,
                vec![(hosting.to_owned(), h())],
                tokens(),
                repos(vec![plain_repo()]),
            ),
        ),
        (
            "missing token",
            invalid(),
            save_body(
                0,
                both(h(), t0()),
                vec![(hosting.to_owned(), replace())],
                repos(vec![plain_repo()]),
            ),
        ),
        (
            "skill for no agent",
            invalid(),
            save_workspace(repos(vec![repo(
                "1",
                Some(&folder.one),
                json!({"nope": skill()}),
            )])),
        ),
        (
            "stale",
            stale(),
            save_body(9, both(h(), t0()), tokens(), repos(vec![plain_repo()])),
        ),
        (
            "bad address and repeated project",
            address.clone(),
            save_body(0, both(json!({"origin": "nope"}), t0()), tokens(), twice()),
        ),
        (
            "stale and repeated project",
            stale(),
            save_body(9, both(h(), t0()), tokens(), twice()),
        ),
        (
            "tracker email and bad address, tracker first",
            address,
            save_body(
                0,
                vec![
                    (tracker.to_owned(), t(json!("x"), "unscoped")),
                    (hosting.to_owned(), json!({"origin": "nope"})),
                ],
                tokens(),
                twice(),
            ),
        ),
        (
            "default skill of an agent without its program",
            precondition(),
            save_workspace(repos(vec![repo("1", Some(&folder.one), skills)])),
        ),
        (
            "verified",
            ok(),
            save_workspace(workspace(
                json!([board(true, json!(["1"]), json!(["3"]), json!(["ABC"]))]),
                json!([
                    repo("1", Some(&folder.one), json!({})),
                    repo("2", None, json!({}))
                ]),
                json!(["5"]),
            )),
        ),
    ];
    let disconnects = [
        ("stale", stale(), 0, hosting),
        ("unknown provider", invalid(), 1, "nope"),
        ("verified", ok(), 1, hosting),
        ("no token saved", ok(), 2, hosting),
    ];
    let mut rows = Vec::new();
    for (label, expected, body) in tests {
        rows.push((format!("test: {label}"), expected, test(&core, body).await));
    }
    let mut saved = core.subscribe(&[CHANGED]);
    for (label, expected, body) in saves {
        let answer = save(&core, body).await;
        let woke = saved.changed().now_or_never().is_some();
        assert_eq!(woke, answer == "ok", "save: {label}");
        rows.push((format!("save: {label}"), expected, answer));
    }
    for (label, expected, revision, provider) in disconnects {
        let body = json!({"expectedRevision": revision.to_string(), "provider": provider});
        rows.push((
            format!("disconnect: {label}"),
            expected,
            disconnect(&core, body).await,
        ));
    }
    for (label, expected, answer) in &rows {
        assert_eq!(answer, expected, "{label}");
    }
}

/// Saved settings, written as the tables hold them, read back as the same view; a save of that
/// view writes the same rows, on the path that only narrows and on the path that verifies.
#[tokio::test]
async fn saved_settings_read_back_the_same() {
    let folder = Folder::new();
    let core = open(&folder).await;
    let hosting = GIT_HOSTING_PROVIDERS[0].descriptor.id;
    let tracker = ISSUE_TRACKER_PROVIDERS[0].descriptor.id;
    let agent = AGENT_PROVIDERS[1].descriptor.id;
    let common = format!("{}/.git", folder.one);
    let skill_path = format!("{}/SKILL.md", folder.one);
    let fixture = format!(
        "INSERT INTO connections VALUES('git_hosting','{hosting}','https://h.example','7','Ada',
            NULL,'{{}}');
         INSERT INTO connections VALUES('issue_tracker','{tracker}','https://t.example','acc-1',
            'Ada T','{TENANT}','{{\"email\":\"ada@example.com\",\"token_type\":\"scoped\"}}');
         INSERT INTO credentials VALUES('git_hosting','tok-h'),('issue_tracker','tok-t');
         INSERT INTO settings_repositories VALUES('1','group/1',CAST('{one}' AS BLOB),
            CAST('{common}' AS BLOB),'any'),('2','group/2',NULL,NULL,'selected');
         INSERT INTO settings_repository_skills VALUES('1','{agent}','review',
            CAST('{skill_path}' AS BLOB));
         INSERT INTO settings_boards VALUES('s-1','10','Board 10','scrum',1,'[\"1\"]','[\"3\"]',
            '[\"ABC\"]','20','customfield_10016'),('s-2','11','Board 11','kanban',0,'[]','[]',
            '[]',NULL,NULL);
         INSERT INTO settings_reviewers VALUES('5');
         INSERT INTO settings_projects VALUES('https://h.example','1'),('https://h.example','2');
         UPDATE settings_revision SET revision=3;",
        one = folder.one,
    );
    core.store()
        .write(move |tx| Ok::<_, Error>(tx.execute_batch(&fixture)?))
        .await
        .unwrap();
    let before = rows(&core).await;

    let view = serde_json::to_value(
        core.settings()
            .read(Actor::local_operator())
            .await
            .unwrap()
            .value,
    )
    .unwrap();
    let mut skills = Map::new();
    skills.insert(
        agent.to_owned(),
        json!({"name": "review", "path": skill_path}),
    );
    let boards = json!([
        {"scopeId": "s-1", "boardId": "10", "name": "Board 10", "type": "scrum", "enabled": true,
            "projectIds": ["1"], "reviewStatusIds": ["3"], "ticketProjectKeys": ["ABC"],
            "teamFilterId": "20", "storyPointsField": "customfield_10016"},
        {"scopeId": "s-2", "boardId": "11", "name": "Board 11", "type": "kanban", "enabled": false,
            "projectIds": [], "reviewStatusIds": [], "ticketProjectKeys": [], "teamFilterId": null,
            "storyPointsField": null},
    ]);
    let expected = json!({
        "settingsRevision": "3",
        "mode": "connected",
        "connections": [
            {"provider": hosting, "kind": "git_hosting", "values": {"origin": "https://h.example"},
                "configured": true, "identity": {"id": "7", "label": "Ada"}},
            {"provider": tracker, "kind": "issue_tracker", "values": {"site": "https://t.example",
                "email": "ada@example.com", "tokenType": "scoped"},
                "configured": true, "identity": {"id": "acc-1", "label": "Ada T"}},
        ],
        "boards": boards,
        "repositories": [
            {"projectId": "1", "path": "group/1", "checkout": folder.one, "boardSelection": "any",
                "defaultSkills": skills},
            {"projectId": "2", "path": "group/2", "checkout": null, "boardSelection": "selected",
                "defaultSkills": {}},
        ],
        "additionalReviewerIds": ["5"],
    });
    assert_eq!(view, expected);

    // Without the disabled board, the save only narrows the saved workspace.
    let mut narrowed = view.clone();
    narrowed["boards"].as_array_mut().unwrap().truncate(1);
    let answer = save(&core, draft_of(&narrowed, 3)).await;
    assert_eq!(answer, "ok");
    let after = rows(&core).await;
    let expected = before
        .iter()
        .filter(|row| !row.starts_with("settings_boards: [\"s-2\""))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(after, expected);

    // Without the default skill the save verifies, keeping both tokens.
    narrowed["repositories"][0]["defaultSkills"] = json!({});
    let answer = save(&core, draft_of(&narrowed, 4)).await;
    assert_eq!(answer, "ok");
    let after = rows(&core).await;
    let expected = expected
        .into_iter()
        .filter(|row| !row.starts_with("settings_repository_skills:"))
        .collect::<Vec<_>>();
    assert_eq!(after, expected);
}

/// A save request of the settings `view` with both tokens kept, at `revision`.
fn draft_of(view: &Value, revision: u64) -> Value {
    let mut connections = Vec::new();
    let mut tokens = Vec::new();
    for saved in view["connections"].as_array().unwrap() {
        let provider = saved["provider"].as_str().unwrap().to_owned();
        connections.push((provider.clone(), saved["values"].clone()));
        tokens.push((provider, json!({"action": "keep"})));
    }
    let workspace = json!({"boards": view["boards"], "repositories": view["repositories"],
        "additionalReviewerIds": view["additionalReviewerIds"]});
    save_body(revision, connections, tokens, workspace)
}

fn test_body(revision: u64, provider: &str, values: Value, token: Value) -> Value {
    json!({"expectedRevision": revision.to_string(), "provider": provider, "values": values,
        "token": token})
}

fn save_body(
    revision: u64,
    connections: Vec<(String, Value)>,
    tokens: Vec<(String, Value)>,
    workspace: Value,
) -> Value {
    let mut draft = workspace.as_object().unwrap().clone();
    let connections = connections
        .into_iter()
        .map(|(provider, values)| json!({"provider": provider, "values": values}))
        .collect();
    draft.insert("connections".to_owned(), Value::Array(connections));
    json!({"expectedRevision": revision.to_string(), "draft": draft,
        "tokens": tokens.into_iter().collect::<Map<_, _>>()})
}

async fn test(core: &Core, body: Value) -> String {
    let answer = match serde_json::from_value::<TestConnection>(body) {
        Ok(request) => core
            .settings()
            .test(Actor::local_operator(), request)
            .await
            .map(drop),
        Err(_) => Err(Error::InvalidRequest),
    };
    answer_text(answer)
}

async fn save(core: &Core, body: Value) -> String {
    let answer = match serde_json::from_value::<SaveSettings>(body) {
        Ok(request) => core
            .settings()
            .save(Actor::local_operator(), request)
            .await
            .map(drop),
        Err(_) => Err(Error::InvalidRequest),
    };
    answer_text(answer)
}

async fn disconnect(core: &Core, body: Value) -> String {
    let answer = match serde_json::from_value::<Disconnect>(body) {
        Ok(request) => core
            .settings()
            .disconnect(Actor::local_operator(), request)
            .await
            .map(drop),
        Err(_) => Err(Error::InvalidRequest),
    };
    answer_text(answer)
}

fn answer_text(answer: Result<(), Error>) -> String {
    match answer {
        Ok(()) => "ok".to_owned(),
        Err(error) => {
            let code = serde_json::to_value(error.code()).unwrap();
            format!("{} \"{error}\"", code.as_str().unwrap())
        }
    }
}

/// Every settings row, one line each, in key order.
async fn rows(core: &Core) -> Vec<String> {
    core.store()
        .read(|db| {
            let mut lines = Vec::new();
            for table in [
                "connections",
                "credentials",
                "settings_repositories",
                "settings_repository_skills",
                "settings_boards",
                "settings_reviewers",
                "settings_projects",
            ] {
                let mut query = db.prepare(&format!("SELECT * FROM {table} ORDER BY 1"))?;
                let width = query.column_count();
                let mut found = query.query([])?;
                while let Some(row) = found.next()? {
                    let values = (0..width)
                        .map(|at| match row.get_ref(at)? {
                            rusqlite::types::ValueRef::Text(text)
                            | rusqlite::types::ValueRef::Blob(text) => {
                                Ok(Value::String(String::from_utf8_lossy(text).into_owned()))
                            }
                            rusqlite::types::ValueRef::Integer(number) => Ok(json!(number)),
                            rusqlite::types::ValueRef::Null => Ok(Value::Null),
                            rusqlite::types::ValueRef::Real(_) => Err(Error::Internal),
                        })
                        .collect::<Result<Vec<_>, Error>>()?;
                    lines.push(format!("{table}: {}", Value::Array(values)));
                }
            }
            Ok::<_, Error>(lines)
        })
        .await
        .unwrap()
}

/// The store with both agents absent, and the built Git host and issue tracker with their
/// network reads standing in.
async fn open(folder: &Folder) -> Core {
    let core = Core::open(Options {
        database: AbsolutePath::from_canonical(folder.path.join("reviewq.sqlite3")).unwrap(),
        cursor_key: [0; 32],
        sends_allowed: false,
        validation: false,
        stopping: tokio::sync::watch::channel(false).1,
        agents: crate::AGENT_PROVIDERS,
    })
    .await
    .unwrap();
    let http = Arc::new(HttpClient::new().unwrap());
    let agents = AgentRegistry::new(absent_agents(&core));
    let hosting = GitHostingServices {
        http: http.clone(),
        scratch_dir: folder.path.clone(),
        validation: false,
        is_key: Arc::new(|_| false),
    };
    let trackers = IssueTrackerServices {
        http,
        validation: false,
    };
    let hosting_list = [GitHostingRegistration {
        descriptor: GIT_HOSTING_PROVIDERS[0].descriptor,
        build: |services| Arc::new(Hosting((GIT_HOSTING_PROVIDERS[0].build)(services))),
    }];
    let tracker_list = [IssueTrackerRegistration {
        descriptor: ISSUE_TRACKER_PROVIDERS[0].descriptor,
        build: |services| Arc::new(Tracker((ISSUE_TRACKER_PROVIDERS[0].build)(services))),
    }];
    let registries = Registries::new(
        agents.unwrap(),
        GitHostingRegistry::new(&hosting_list, &hosting).unwrap(),
        IssueTrackerRegistry::new(&tracker_list, &trackers).unwrap(),
    );
    core.install_providers(registries.unwrap()).unwrap();
    core
}

/// The account a verify answers for: the pinned one when the draft keeps it.
fn account(authority: ConnectionAuthority, tenant: Option<&str>) -> VerifiedAccount {
    match authority.pinned_account {
        Some(pinned) => VerifiedAccount {
            connection: authority.connection,
            ..pinned
        },
        None => VerifiedAccount {
            connection: authority.connection,
            identity: Identity {
                id: "7".to_owned(),
                label: "Ada".to_owned(),
            },
            tenant: tenant.map(str::to_owned),
        },
    }
}
