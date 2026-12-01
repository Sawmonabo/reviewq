# ReviewQ

**AI code reviews for your merge requests, run on your own machine.**

[![CI](https://img.shields.io/github/actions/workflow/status/Sawmonabo/reviewq/ci.yml?branch=main&label=CI)](https://github.com/Sawmonabo/reviewq/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Sawmonabo/reviewq?label=release)](https://github.com/Sawmonabo/reviewq/releases)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-blue)](LICENSE)
[![Platform: Linux | WSL2](https://img.shields.io/badge/platform-Linux%20%7C%20WSL2-lightgrey)](docs/guide.md#what-you-need)
[![Rust](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2FSawmonabo%2Freviewq%2Fmain%2Frust-toolchain.toml&query=%24.toolchain.channel&label=rust&color=orange)](rust-toolchain.toml)
[![Works with: Claude Code | Codex](https://img.shields.io/badge/works%20with-Claude%20Code%20%7C%20Codex-blueviolet)](docs/guide.md#what-you-need)

ReviewQ lists the merge requests waiting on you and has an AI agent review each one in your local checkout. You read the findings in one dashboard, talk them through with the agent, and decide what gets posted.

**Supported today:** GitLab and Jira for your reviews, Claude Code and Codex as the agent. More are coming.

## How it works

1. **It finds your reviews.** ReviewQ watches your boards and repositories and lists the merge requests waiting on you.
2. **You start one, or ten.** ReviewQ opens an agent session in your local clone and hands it the instructions: a skill from the repository, one from your own setup, or a prompt you type.
3. **The agent reports back.** It saves its findings into ReviewQ as it works.
4. **You decide.** Read the report, question it, and tell the agent what to post. ReviewQ itself posts nothing.

## What a review gives you

- **A verdict** (`APPROVE`, `REQUEST CHANGES` or `BLOCKED`) with one line on why, and counts by severity, `P0` to `P3`.
- **A map of the change:** a diagram of the code it touches, and what behaves differently before and after.
- **One card per finding:** the file and line, the issue, why it matters, what the agent checked to confirm it, and the comment it would post.
- **A conversation.** Message the agent, answer its questions, push back on a finding. It updates the report and keeps the earlier versions.

## Day to day

- **One queue** with a status on every row, such as `Working`, `Awaiting input`, `Agent report ready` or `New reply`.
- **Follow-ups.** When the author replies or pushes new commits, the row says so. ReviewQ can re-check replies by itself.
- **Local.** The dashboard runs on `127.0.0.1`, your tokens stay on your machine, and ReviewQ only reads from GitLab and Jira.

## Install

You need Linux or WSL2, Claude Code or Codex signed in, and access to GitLab and Jira.

```sh
curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh
reviewq
```

The first line installs ReviewQ into your own profile, without sudo. The second opens the dashboard. Run the first line again to update. The [guide](docs/guide.md#what-you-need) lists what you need and the install options.

## Your first review

1. Run `reviewq` and press **Open settings**.
2. In **Connections**, fill in GitLab and Jira, press **Test connection** on each, then **Save changes**.
3. In **Review scope**, press **+ Add board**. In **Repositories**, press **+ Add repository** and set **Local review checkout** to your clone.
4. In **Review queue**, press **New review → Review MR**, choose a merge request and press **Prepare review**. Pick a **Skill** or a **Custom prompt**, then press **Preview review** and **Start review**.
5. Open the row. **Agent** shows the agent at work. **Findings** shows its report.

## Learn more

- [Guide](docs/guide.md): what you need, every screen, and what ReviewQ touches on your machine.
- [Development](docs/development.md): build from a checkout, run the checks, cut a release.

## Licence

ReviewQ is licensed under the [Apache License 2.0](LICENSE). You may use, change and share it. Keep the [NOTICE](NOTICE) file with any copy you pass on.
