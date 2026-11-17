# timesheet-rs

A fast terminal UI for logging hours in Simplicate. It is a Rust/ratatui rewrite of
[labd-timesheet](https://github.com/labdigital-main/labd-timesheet) and reads the same `~/.timesheet` config.

```
 ◷ timesheet   Jane Doe                         Thursday 12 November 2026  today
╭ week 46 ───────────────────────────────────────────────────── 26:00 / 40:00 ╮
│   Mon 9      Tue 10     Wed 11     Thu 12     Fri 13     Sat 14     Sun 15  │
│ ━━━━━━━━━━ ━━━━━━━━━━ ━━━━━━━━━━ ━━━─────── ────────── ────────── ──────────│
│    8:00       8:00       8:00       2:00        ·          ·          ·     │
╰─────────────────────────────────────────────────────────────────────────────╯
╭ Thursday 12 Nov ────────────────────────────────── 2:00 logged · 6:00 to go ╮
│   2:00 ● RENSA     Rensa - Development Fase › Development   api work        │
╰─────────────────────────────────────────────────────────────────────────────╯
╭ log hours ──────────────────────────────────────────────────────────────────╮
│ ❯ rensa 1.30                                                                │
│ 1:30 → ● Rensa - Development Fase › Development › Backend developer         │
╰─────────────────────────────────────────────────────────────────────────────╯
```

## Install

Download the archive for your platform from this repository's GitHub Releases page, unpack it and put
`timesheet` on your `PATH`:

| platform                         | archive                                  |
|----------------------------------|------------------------------------------|
| Ubuntu / any Linux, x86_64       | `timesheet-vX.Y.Z-x86_64-unknown-linux-musl.tar.gz` |
| Ubuntu / any Linux, arm64        | `timesheet-vX.Y.Z-aarch64-unknown-linux-musl.tar.gz` |
| macOS 11+, Apple silicon         | `timesheet-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
| macOS 10.13+, Intel              | `timesheet-vX.Y.Z-x86_64-apple-darwin.tar.gz` |

The Linux binaries are fully static (musl, rustls with ring), so one binary runs on every Ubuntu
release. The macOS binaries only link system libraries. On macOS, if Gatekeeper blocks the
unsigned binary, run `xattr -d com.apple.quarantine timesheet` once.

Or build it yourself:

    cargo install --path .

## Usage

    timesheet              # log hours
    timesheet --dry-run    # real data, but nothing is posted, deleted or saved (also --dry, -n)
    timesheet --demo       # fake data, no network, no config needed
    timesheet --ls [TAG]   # show what TAG resolves to (or all open projects)
    timesheet --jira-login # log in to Jira in the browser (prints the link)

Type `tag hours [note]` and press Enter:

    rensa 7.30 development
    tech 45m
    bmr 1                  # without a note, the previous note for the tag is reused

The line underneath shows what an entry will be logged as before you press Enter.

### Completion

While you type the tag, a dropdown suggests:

- **Tags** you know, either remembered or from config. They match on the tag itself or on their project name,
  so `operate` finds `ACME`.
- **Open Simplicate projects**, matched on number, name or organisation. If you pick a project, the word you
  typed becomes its tag and is saved to `~/.timesheet` when you log the entry. If a tag already points at that project,
  that tag is inserted instead.

### Picked projects are saved to the config

If a tag matches several projects, or none, you pick one from a list. The choice is saved to
`~/.timesheet` as `TAG=project-number` under `[simplicate.project_numbers]`, with the tag in capitals
and without asking. Next time the tag goes straight to that project. Some details:

- An existing line for the tag is replaced, never duplicated. Nothing else in the file changes.
- Ticket-style tags store their prefix: picking a project for `abc-123` saves `ABC=…`, so `abc-456` works too.
- For an alias (`[simplicate.project_aliases]`), the alias target is saved.
- Picking a project from the completion dropdown saves it the same way when you press Enter to log.
- Picked the wrong one? `tag!` (or Alt+Enter) shows all open projects again, and the new choice replaces the line.
- With `--dry-run` nothing is written: the toast says what would have been added.

### Jira tickets

A tag that looks like a Jira ticket (`abc-123`: letters, a dash, a number) gets the ticket's title
from Jira as the description of the booking. Numbers like `103-265` are project numbers, not tickets.

The part before the dash is an ordinary tag: `abc-123` resolves exactly like `abc`. It uses the same
`~/.timesheet` entry, the same remembered project, service and hour type, and the same pickers. So once
`abc` is known, every `abc-…` ticket is logged without questions. `abc-123/dev` picks a service as
usual.

    abc-123 1.30           # → [ABC-123] Fix the login page
    abc-123 1.30 pairing   # → [ABC-123] Fix the login page — pairing

- **Preview:** the title is looked up while you type and shown in the preview line.
- **Typed notes:** what you type is added after the title, not dropped. A ticket never reuses the
  remembered note of `abc`, since that was about something else.
- **Editing:** a note that already starts with the title isn't given the title a second time.
- **Jira problems never block logging:** without a Jira login, for an unknown ticket, or when Jira
  doesn't answer within about 12 seconds, the entry is logged with your typed (or remembered) note,
  and the toast says why.
- **Login:** OAuth in the browser, through Atlassian's MCP login server, so no Atlassian app or API
  token is needed. The first ticket tag you type opens the browser. To log in from the shell
  instead, where you can copy the link, run `timesheet --jira-login`. The login is kept in
  `~/.config/timesheet-rs/jira-oauth.json` (mode 600). Delete that file to log out.
- **Site:** `[jira] url` in `~/.timesheet`, default `https://labdigital.atlassian.net`. It's added to
  an existing config on the next start (not with `--dry-run`). Set `url=` (empty) to turn Jira off.
- `--demo` never contacts Jira. `--dry-run` still reads titles, since that's read-only.

### Hours

| input            | means                                    |
|------------------|------------------------------------------|
| `1`              | 1:00                                     |
| `1.30` `1:30` `1h30` | 1:30                                 |
| `1.05`           | 1:05                                     |
| `1.5`            | 1:05 (minutes are literal, as in the python tool) |
| `.20` `20` `20m` | 0:20 (whole numbers ≥ 10 are minutes)    |
| `90m`            | 1:30                                     |

### Keys

| key                    | action                                     |
|------------------------|--------------------------------------------|
| Enter                  | log the entry (or edit the selected entry when the input is empty) |
| Tab / →                | accept completion / ghost text             |
| PgUp / PgDn, Alt+← / → | previous / next day                        |
| Alt+↑ / ↓              | previous / next week                       |
| Ctrl+T                 | today                                      |
| ↑ / ↓                  | select an entry                            |
| Ctrl+E                 | edit the selected entry (re-posts it, then removes the old one) |
| Ctrl+D                 | delete the selected entry (asks first)     |
| Ctrl+R                 | reload from Simplicate                     |
| F1                     | help                                       |
| Esc / Ctrl+C           | cancel / quit                              |

Leave, holidays and locked entries are shown, but you can't edit or delete them. As in the python
tool, you can't log on future dates or on dates more than 60 days back.

## Config (`~/.timesheet`)

On the first run, without a config file, a setup screen asks for your name and lets you log in with
your Simplicate account in the browser. Ctrl+K switches to an API key and secret instead. It checks
your name against Simplicate and writes the file (mode 600) with
`url=https://labdigital.simplicate.nl/api/v2` and empty `project_aliases` and `project_numbers` sections.
An existing `[simplicate.tickets]` section (from the python tool) is still read.

```ini
[simplicate]
user=<Full Name as defined in Simplicate>
url=https://labdigital.simplicate.nl/api/v2
auth=oauth
# or, instead of auth=oauth:
# key=<api key>
# secret=<api secret>

[simplicate.project_numbers]
TECH=103-265

[simplicate.project_aliases]
LSF=LFS

[jira]
url=https://labdigital.atlassian.net
```

### Browser login (OAuth)

With `auth=oauth`, timesheet uses Simplicate's OAuth login (authorization code + PKCE). This is the
login Simplicate's MCP server uses; its tokens also work for API v2.

- **First use:** timesheet registers itself with Simplicate and opens your browser to log in. The
  browser then returns to `http://localhost:<port>/callback`.
- **Storage:** the login is kept in `~/.config/timesheet-rs/oauth.json` (mode 600), not in `~/.timesheet`.
- **Expiry:** access tokens last an hour and are refreshed automatically, also across several running
  timesheets. When Simplicate no longer accepts the refresh token, the browser opens again the next
  time timesheet starts. If that happens while it's running, you get a message to restart it.
- **Storage location:** `oauth.json` lives under `$XDG_CONFIG_HOME` when that's set, also on macOS.
- **Switching an existing config:** replace `key`/`secret` with `auth=oauth`.
- **Log out:** delete `oauth.json`.
- **Python tool:** it doesn't support `auth=oauth`, so keep `key`/`secret` if you still use it.

## Development

    cargo test
    cargo run -- --demo

## Releasing

Releases use [changesets](https://github.com/changesets/changesets):

1. In a PR, describe user-facing changes with `npx changeset` (choose patch/minor/major). This adds a
   file under `.changeset/`.
2. After it's merged to `main`, the Release workflow opens or updates a **chore: release** PR. That PR
   bumps the version in `package.json`, `Cargo.toml` and `Cargo.lock` and updates `CHANGELOG.md`.
3. Merging that PR builds the four static binaries, creates tag `vX.Y.Z` and publishes a GitHub release
   with `.tar.gz` archives, `.sha256` checksums and the changelog as notes.

A release is only made when no changesets are pending and tag `v<Cargo.toml version>` doesn't exist
yet, so re-running the workflow is safe.

Repository settings this needs: *Settings → Actions → General → Workflow permissions* must allow
"Read and write permissions" and "Allow GitHub Actions to create and approve pull requests". PRs
created with the default `GITHUB_TOKEN` don't trigger the CI workflow. To get checks on the release PR,
close and reopen it, or give the action a PAT or GitHub App token.
