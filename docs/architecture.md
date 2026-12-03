# ReviewQ architecture

ReviewQ runs one local Rust service. The browser, the `reviewq` command, the agents' plugins and ordinary Codex and Claude Code chats address the same reviews, runs and durable receipts. SQLite holds ReviewQ's own state. GitLab owns the merge request, Jira owns the ticket, and each agent owns its conversation. Opening a review reads those sources through the service. It never starts a second conversation.

```text
Browser on loopback ──── HTTP + events ─────┐
reviewq command / agent plugin callbacks ───┼─ daemon routes → core features → store (SQLite)
Ordinary agent chats ──── shared HTTP /mcp ─┘                    │
                                                  agents · GitLab · Jira (providers)
```

## Working review

A user tracks an open MR, registers a terminal conversation as a lead or starts a new one, and can return to that exact run from Queue or Runs. The drawer obtains the MR overview, selected run, file index and the agent's transcript independently. Selecting one file fetches its revision-bound patch. Opening Findings fetches the accepted receipt for that run. The Queue projection carries small summaries. A large patch, report body or transcript has its own read, limit and identity. [Wire and resource contracts](specs/data-contracts.md) · [Browser behavior](specs/browser-experience.md)

When the user sends feedback, the client freezes the displayed run, session and submission ID. The service commits a delivery intent, contacts the addressed agent, and records the agent's outcome. A reconnect reads the same receipt. After an ambiguous result, recovery looks for evidence of that submission before it can dispatch again. The lead files each finding into the review's report draft through a ReviewQ tool call, and each call has its own stored result. A published version records the composed text's hash, revision evidence and verdict. A local review decision, a private verdict, a published GitLab comment and a GitLab approval have separate evidence and permission. [Agent sessions](specs/agent-sessions.md) · [Review workflow](specs/review-workflow.md)

## Crates and how a request flows

The ten crates and who may use whom are in the [crate table](../crates/AGENTS.md); what each holds is in the [project layout](project-layout.md#crates). A request takes one path through them:

1. A route in `reviewq-daemon` checks the caller (the browser's session, the agent key or a run's proof), reads the request into a `reviewq-protocol` type and applies its size limits.
2. The route calls a function of one feature in `reviewq-core`. The feature runs its rule, writes its own tables in one store transaction, and records the change events in the same commit.
3. Work that leaves the machine, such as a GitLab read or a message to an agent, runs outside that transaction through the provider contract core holds. The agents, GitLab and Jira providers implement those contracts; the daemon builds them at start-up and hands them to core.
4. The route turns the typed outcome into the reply. The browser's live event stream and the agents' tools read the same committed state.

An agent's tool call takes the same path: the MCP server and the tool routes in `reviewq-agents` check the caller and call the same core functions the browser uses. The `reviewq` command reaches the running service over the same loopback HTTP. An HTTP handler cannot call SQLite, and a provider cannot open a database connection of its own. [Dependency bans](../deny.toml) · [Dependency decisions](dependency-decisions.md)

## Connections and backpressure

One installation has **one shared MCP service** on the daemon’s loopback HTTP listeners. Codex reaches it from any folder through its ReviewQ plugin with the installation's one agent key, and the Claude Code plugin reaches the same operations through its bridge. The service listens on `127.0.0.1:<port>` and, when available, `[::1]:<port>`, and Codex gets `http://localhost:<port>/mcp`: the name proxy settings conventionally leave direct, on both loopback families. Codex connects to what the machine's `localhost` resolves to; where that is IPv4 alone and WSL relays loopback in a proxied networking mode, more than 10 brand-new connections in the same instant are refused. Open connections are not limited, Codex tries three times within about 1.3 seconds, and a session that still fails gets its tools back in a new session. Each listener holds up to 4,096 new connections until the service accepts them, so a burst waits its turn. Each request checks its key and uses the existing core functions. Total registered reviews, agent sessions and ordinary management chats have no product quota. Cost grows with active work. Idle chats have no dedicated worker, connection pool, transcript watcher or agent process owned by ReviewQ. Sessions of one agent share its connections. Every agent call sees only the currently configured projects. [Shared MCP service](specs/operations.md#shared-mcp-service)

The service bounds simultaneous upstream requests, pending database work, subscriber replay batches and retained document bytes. An operation that finds a bounded queue or slot full waits its turn, up to its own deadline or the longest tool deadline (55 seconds); only a wait past that returns a retryable busy result. The 55-second bound counts only time spent waiting, so a browser search or read that has started runs to its answer under its own read and stop bounds. A cache holds one place per entry in use, so callers of the same page or document share it. Real limits still answer at once, such as a new live event stream past the 32 open, because a stream keeps its place until it closes. A report display index that cannot start building because another report's is being built answers building at once, so the reader uses the whole document meanwhile. After durable admission, the stored submission and its outcome remain available even if the requester disconnects. Provider I/O, transcript file scanning, hashing of large documents and desktop delivery happen outside SQLite transactions. Files and credentials are private to the OS account. [Persistence](specs/persistence.md) · [Reading GitLab and Jira](specs/queue-and-settings.md#reading-gitlab-and-jira) · [Operations](specs/operations.md)

## State, updates and recovery

- **Workspace.** A complete scoped GitLab and Jira observation can publish a new queue generation. A failed or partial scan keeps the last good snapshot with its age and error. Registration, report versions, decisions and alert receipts survive rediscovery. [Queue and Settings](specs/queue-and-settings.md)
- **Updates.** Committing a change writes its invalidations atomically. A small durable SSE journal lets a browser catch up. Missing retained events trigger authoritative reads for mounted views. Live transcript updates use the separately selected session and its transcript generation. Reopening the shell restores the confirmed selection only after verifying its identities. [Wire contract](specs/data-contracts.md)
- **Provider work.** A restart rechecks outstanding deliveries, open review passes, unpublished report drafts, author-thread observations and interrupted sessions against the exact stored agent session. Recovery fences stale workers. An unavailable provider keeps its work visible with a reason. [Workflow transitions](specs/review-workflow.md)
- **Installation.** Create a private database or reopen one whose schema steps this build knows. An unrecognized file stays untouched. Release activation checks the store and the installed agent files before enabling writes. [Install and update](specs/operations.md)
