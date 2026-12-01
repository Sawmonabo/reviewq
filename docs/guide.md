# ReviewQ guide

New here? Check [what you need](#what-you-need), install ReviewQ with the line in the [README](../README.md#install), then read this top to bottom once. Each part is short.

- [What you need](#what-you-need)
- [Install options](#install-options)
- [Words you'll see](#words-youll-see)
- [Set it up](#set-it-up)
- [A tour of the screens](#a-tour-of-the-screens)
- [Three ways to start a review](#three-ways-to-start-a-review)
- [A skill or a prompt](#a-skill-or-a-prompt)
- [Read the findings and talk to the agent](#read-the-findings-and-talk-to-the-agent)
- [Finish a review](#finish-a-review)
- [Follow-ups and notifications](#follow-ups-and-notifications)
- [From any chat](#from-any-chat)
- [What it touches](#what-it-touches)
- [Update, stop, remove](#update-stop-remove)
- [Stuck?](#stuck)

## What you need

- **Linux, or Windows with WSL2**, with systemd 242 or newer running user services. On WSL, [turn systemd on](#stuck) first.
- **Claude Code or Codex**, installed and signed in. One is enough.
- **GitLab**: your address and a personal access token. ReviewQ only reads, so a read-only token is the one to give. GitLab calls that scope `read_api`.
- **Jira Cloud**: your site, account email and an API token.
- **A local clone** of each repository you review.

## Install options

The [install line](../README.md#install) takes options after `sh -s --`:

```sh
# one release
curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh -s -- --version 0.1.0
# a branch, built from source
curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh -s -- --branch main
# only print what it would do
curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh -s -- --dry-run
```

The installer puts everything in your own profile. It never uses sudo and refuses to run as root.

While the project has no release yet, the plain line builds the `main` branch from source and says so. A source build takes a few minutes, needs about 4 GB of free disk while it runs, and needs `git`, a C compiler and `make`. When one is missing, the installer prints the one package line to run and stops. Rust, Node and pnpm are fetched into a work folder when your machine lacks them, and deleted afterwards. If you already use rustup, the pinned Rust version is added to it instead.

## Words you'll see

| Word | Meaning |
| --- | --- |
| MR | A GitLab merge request. |
| Agent | Claude Code or Codex. It does the reading and writes the findings. |
| Run | One agent session reviewing one MR. An MR can have several runs. |
| Lead | The main agent of a run. It may hand parts of the work to helpers. |
| Skill | Saved review instructions the agent follows. |
| Finding | One problem the agent reports, with an ID such as `F-01`. |
| Severity | `P0` to `P3`. `P0` is the most serious. |
| Blocking | A finding that should stop the merge. The others are `Nonblocking`. |
| Verdict | The report's bottom line: `APPROVE`, `REQUEST CHANGES` or `BLOCKED`. |

## Set it up

Run `reviewq` to open the dashboard, then open **Settings**. Work down the list on the left. Press **Save changes** at the bottom when you have edited something.

### Connections

Fill in both cards, then press **Test connection** on each. The badge goes from `Disconnected` to `Test passed`, and to `Configured` once you save.

| Card | Field | Example |
| --- | --- | --- |
| GitLab | GitLab address | `https://gitlab.example.com` |
| GitLab | Personal access token | a read-only token (GitLab's `read_api` scope) |
| Jira Cloud | Jira site | `https://team.atlassian.net` |
| Jira Cloud | Account email | the email you sign in to Jira with |
| Jira Cloud | API token | a token from your Atlassian account |
| Jira Cloud | Token type | `Unscoped` for a classic API token, `Scoped` for one you gave scopes |

ReviewQ only reads from GitLab and Jira, so read access is enough for both tokens.

### Review scope

This decides what lands in your queue. A merge request shows up when its title or branch names a ticket on one of your boards, for example `RQ-41 Fix the retry` or `feature/RQ-41-retry`.

1. Press **+ Add board** and search for your Jira board.
2. Keep **Include this board in the review queue** on.
3. Under **Ticket statuses in review**, pick the statuses that mean "ready for review" on that board.
4. Optional: under **Team reviewers**, press **Add reviewers** and add teammates who review alongside you. Their merge requests then show under **My MRs**, and their approval counts like yours for follow-ups.

### Repositories

1. Press **+ Add repository** and search by name, path, project URL or ID.
2. Set **Local review checkout** to your clone of that repository, for example `/home/you/repos/project`. The agent works in that folder.
3. Optional: under Codex or Claude Code, press **Find skills** and choose a **Default skill**. Leave it blank to choose each time.

### Agents, Appearance, System

- **Agents**: turn on **Automatically review replies** if you want ReviewQ to check replies to your comments by itself. **Simultaneous follow-ups** limits how many run at once.
- **Appearance**: colour theme, light or dark, and queue spacing.
- **System**: the version and address, **Start when I log in**, **Quit** and **Uninstall**.

## A tour of the screens

**Review queue** is the home screen: one row per merge request. The filters across the top narrow it by board, sprint, repository, owner, author and state. A row's tags tell you where it stands:

| Tag | Meaning |
| --- | --- |
| `No review run started` | Nobody has reviewed it with ReviewQ yet. |
| `Working` | The agent is reviewing now. |
| `Awaiting input` | The agent asked you a question. |
| `Agent report ready` | The findings are waiting for you. |
| `New commits need review` | The author pushed after your last review. |
| `New replies · 2` | Two new replies to your comments. |
| `✓ Reviewed` | You are done with it for now. |

**Review runs** lists the agent sessions themselves, in four tabs: **Awaiting input**, **Working**, **Waiting** and **Archived**. Start here when you want to know what the agents are doing right now.

**Click a row** to open the review beside the list. It has four tabs:

| Tab | Shows |
| --- | --- |
| Overview | The facts of the review: the MR, its state, the run and the session. |
| Agent | The conversation with the agent, and a box to message it. |
| Findings | The report: verdict, counts, each finding, open questions. |
| Changes | The MR's diff with its GitLab conversations. |

**Notifications** collects what changed while you were away. Press **Enable browser alerts** to get them on your desktop.

## Three ways to start a review

All three are under **New review** at the top right of the queue.

### Review MR: one merge request

1. Choose the merge request and press **Prepare review**.
2. Pick the **Agent provider**: Codex or Claude Code.
3. Pick a **Skill**, or switch to **Custom prompt** and type what you want checked.
4. Optional: add **Additional context**, or choose the **Lead model** and **Lead effort**.
5. Press **Preview review**, then **Start review**.

The MR is not in the list? Open **Track MR by URL**, paste its GitLab link and press **Add to my tracked reviews**.

### Select MRs: several at once

Tick the rows you want, or press **Select all shown**. Then press **Prepare reviews**, fill in the form, press **Preview reviews**, then the start button, which reads for example **Start 3 reviews**. **Auto-review updates** on the same bar turns on automatic follow-ups for the ticked merge requests.

### Register run: a session you already have

Already reviewing an MR in a Claude Code or Codex chat? Link that chat instead of starting a new one. In that conversation, type:

| In | Type |
| --- | --- |
| Claude Code | `/reviewq RQ-41` or `/reviewq <MR link>` |
| Codex | `$reviewq RQ-41` or `$reviewq <MR link>` |

`RQ-41` stands for your ticket key. The session then shows up in ReviewQ like any other run.

## A skill or a prompt

A **skill** is a saved set of review instructions. ReviewQ finds skills in two places:

- in the repository you are reviewing, so a team can share one way of reviewing;
- in your own Claude Code or Codex setup.

A **custom prompt** is for a one-off. Type what you want, for example:

> Check this migration for data loss and for locks on large tables.

In **Skill arguments**, `{ticket}` stands for the ticket of the MR being reviewed. ReviewQ has no skill editor: write a skill the way Claude Code or Codex documents, and it appears under **Find skills**.

## Read the findings and talk to the agent

Open the **Findings** tab. The top holds the verdict and the counts, for example `P1: 2 · P3: 1 · Blocking: 2`. Below it is one card for each finding:

- **Location**: the file and line.
- **Issue** and **Why it matters**: the problem in plain words.
- **Confirmed**: what the agent checked to be sure.
- **Proposed comment**: what it would post on the MR.

Disagree with a finding, or want more? You have three ways to answer:

- **Message the agent** in the **Agent** tab. Enter sends, Shift+Enter starts a new line.
- **Comment on a finding**: select text in the report, press **Quote selection**, write your feedback and press **Send to review agent**.
- **Answer a question**: when a row says `Awaiting input`, open it, press **Reply** on the question and choose or type an answer.

The agent then updates the report. **History** shows the earlier versions.

Under **Finding dispositions** you can overrule the agent yourself: press **Edit disposition** to mark a finding `Blocking` or `Nonblocking`, or to hold its comment back with `Withheld`.

ReviewQ itself posts nothing to GitLab. A comment goes out when you tell the agent to post it.

## Finish a review

Open **⋯ Review actions** at the top of the review and choose:

| Choice | Use it when |
| --- | --- |
| Review complete | You are done reviewing this version of the MR. |
| Waiting on author | You asked for changes and the next move is theirs. |
| Follow-up handled | You dealt with a reply or new commits. |
| Clear local review record | You want ReviewQ to forget this review. |

The same menu has **Open in terminal**, to continue in the agent's own window, and **Open MR in GitLab**.

## Follow-ups and notifications

After you comment, the author answers or pushes new commits. The row's tag changes to `New reply` or `New commits need review`, and a notification appears.

To let ReviewQ check replies for you:

- for every MR: turn on **Automatically review replies** in **Settings → Agents**;
- for one MR: choose **Enable automatic follow-ups for this MR** in its review.

In the **Changes** tab, **Edit selected threads** picks which conversations are watched, and **Review selected updates now** checks them right away.

## From any chat

| You type | It does |
| --- | --- |
| `/reviewq` in Claude Code | Shows ReviewQ's status. |
| `/reviewq RQ-41` in Claude Code | Links this chat to that review. |
| `$reviewq` in Codex | Opens the dashboard. |
| `$reviewq RQ-41` in Codex | Links this chat to that review. |

After installing or updating, run `/reload-plugins` in an open Claude Code session, and start a new Codex session.

## What it touches

- **Your machine only.** The dashboard listens on `127.0.0.1`. There is no ReviewQ server and no account.
- **Your tokens stay local.** The GitLab and Jira tokens are kept in a private file under `~/.local/share/reviewq` that only your user can read.
- **GitLab and Jira are read, not written.** ReviewQ itself only fetches. A comment or an approval is posted by the agent, through its own access, when you ask it to. A review skill steers the agent, so read a skill you did not write.
- **Your code goes where your agent sends it.** The merge request's code and ticket text reach Claude Code's or Codex's provider through your own signed-in session, the same as when you use that tool yourself.
- **What the install adds:** a user service, the `reviewq` command in `~/.local/bin`, a ReviewQ plugin in Claude Code and in Codex, two Codex hooks, and approvals for ReviewQ's own tools so they never stop to ask.
- **Removing it:** `reviewq uninstall` takes all of that out and keeps your data. Add `--delete-data` to remove the data too.

## Update, stop, remove

| To | Run |
| --- | --- |
| Open the dashboard | `reviewq` |
| Check that it is running | `reviewq status` |
| Stop or start the service | `reviewq stop`, `reviewq start` |
| Read its log | `reviewq logs` |
| Update | the [install line](../README.md#install) again |
| Remove it and keep your data | `reviewq uninstall` |
| Remove it and your data | `reviewq uninstall --delete-data` |

## Stuck?

**The installer says `"systemctl --user" does not answer`.** ReviewQ runs as a systemd user service. On WSL, add these two lines to `/etc/wsl.conf`:

```ini
[boot]
systemd=true
```

Then run `wsl.exe --shutdown` from Windows, open your distribution again and run the installer once more.

**It says `Claude Code unavailable` or `Codex unavailable`.** ReviewQ looks for `claude` and `codex` in `~/.local/bin`. If yours is somewhere else, open `~/.config/reviewq/runtime.json`, set `claudeCommand` or `codexCommand` to the full path, and run the installer again. The line looks like this:

```json
"claudeCommand": "/opt/tools/bin/claude"
```

If you have neither, install one, sign in to it, and run the installer again.

**It says it needs systemd 242 or newer.** Your Linux is too old for ReviewQ's service. Use a newer distribution.

**The dashboard does not open.** Run `reviewq status`. If the service is stopped, `reviewq start`. `reviewq logs` shows what went wrong.

**The queue is empty.** Check that **Settings → Connections** shows `Configured` on both cards and that **Review scope** has a board. Then set the **State** filter to **All open**.

**The agent cannot find the code.** Set **Local review checkout** for that repository in **Settings → Repositories**.

**`/reviewq` is missing in Claude Code.** Run `/reload-plugins`, or start a new session.
