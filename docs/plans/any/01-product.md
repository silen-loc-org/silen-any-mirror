# Product: any

## Problem

A developer runs several coding threads on the same repositories, on more than one machine (for example a laptop and a desktop). Today, threads working on the same repository step on each other, and the state of work does not follow the developer from one machine to another. They want one command that starts their coding environment on any device. Their work, threads, and history should be the same on every device, and parallel threads should never interfere with each other.

## Success metric

A new device goes from install to a working thread with no setup beyond authenticating to the VPS leader: under 2 minutes from `any` on a fresh Linux machine to the first agent reply, with zero manual steps after authentication.

How it is measured: a scripted run on a fresh Linux VM (or container). The script installs `any`, authenticates to the leader, creates a thread on a test repository, and waits for the first agent reply. Pass means the time is under 2 minutes and the script needed no manual step. The run is repeated on every release.

Secondary check: concurrent threads on the same repository produce zero conflicts.

## Announcement — the blog post before the feature

Introducing `any`: one command that opens your coding agent on every machine you use. Start `any` and your threads, history, and repositories are already there, synced from your own always-on server. Every new thread gets its own fresh clone of the repository, so parallel work never collides. Your keys stay on the server, and you run it on Linux today.

## Decisions so far

- `any` starts a background service on the device and opens the TUI by default.
- One leader runs on a Linux VPS. Each device syncs from it.
- Thread lifetime: a thread is one agent conversation plus its fresh clone. The clone is kept until the user deletes the thread. Nothing is removed automatically.
- Deleting a thread is one action, from the TUI or the command line. It removes the conversation and its clone. If the clone has unpushed work, the TUI asks once for confirmation, and nothing else gets in the way.
- Agents run on the device that starts the thread. Each thread's fresh clone lives on that device.
- Devices can write while offline and merge later when they reconnect. Conflict handling must be designed in Gate 2.
- Central secrets, with the meanings confirmed by the owner:
  - `API_KEY`: device-to-leader authentication.
  - `OPENCODE_API_KEY`: the model API key the agent uses.
  - `TWIG_TOKEN`: the git host token used to clone repositories.
  - Every other env var gets a good default.
- SQLite is the only storage and sync mechanism. The owner approved an exception: the SQLite C source is vendored and compiled by the project's build. This overrides "no C libraries" and AGENTS.md's std-only and no-vendoring rules for SQLite only. The AGENTS.md amendment is recorded in Gate 2.

## Screens

- Terminal UI, opened by `any`: `mockups/tui-threads.html`. A thread list per repository and a thread view.

## Open questions (blocking Gate 1 approval)

None. All answered. Pending: owner approval of Gate 1.
