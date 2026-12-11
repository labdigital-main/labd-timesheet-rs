# Lazy — Log Automatically, Zero Yawns

**Lazy** logs your hours in Simplicate: in a window, or in the terminal. It books from your planning
and your Outlook calendar, and shows Jira ticket titles. It is a Rust rewrite of
[labd-timesheet](https://github.com/labdigital-main/labd-timesheet) and reads the same
`~/.timesheet` config.

The command is still `timesheet`. On a Mac the app is **Lazy**, in Applications.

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

Download from this repository's GitHub Releases page.

### macOS

Download `Lazy-X.Y.Z.pkg` and double-click it. The installer puts **Lazy** in
Applications and the `timesheet` command in `/usr/local/bin`, for the terminal UI. One package works
on Apple silicon and Intel Macs, macOS 10.13 and newer.

The installer isn't signed by Apple yet, so the first time macOS says it can't check it:

1. Click **Done** (not "Move to Trash").
2. Open **System Settings → Privacy & Security**, scroll down to the message about
   `Lazy-X.Y.Z.pkg`, and click **Open Anyway**.
3. Confirm, and the installer starts. Updates install the same way.

To uninstall, delete Lazy from Applications and run `sudo rm /usr/local/bin/timesheet`.

### Linux

Download the archive for your machine, unpack it, and put `timesheet` on your `PATH` (for example
`~/.local/bin`):

| platform                         | archive                                  |
|----------------------------------|------------------------------------------|
| Ubuntu 20.04+ / Linux, x86_64    | `timesheet-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` |
| Ubuntu 20.04+ / Linux, arm64     | `timesheet-vX.Y.Z-aarch64-unknown-linux-gnu.tar.gz` |

Then run `timesheet --install-desktop` once to add Lazy, with its icon, to your desktop's
application menu.

The Linux binaries link only glibc's core libraries (built against glibc 2.31) and need nothing
else installed: one binary runs on Ubuntu 20.04 and newer. The window loads X11 or Wayland and the
graphics drivers when it opens, so the same binary runs the terminal UI on servers without a
desktop.

The plain macOS binaries are also on the release page (`timesheet-vX.Y.Z-*-apple-darwin.tar.gz`),
for use without the installer.

Or build it yourself:

    cargo install --path .

## Usage

    timesheet              # log hours (in a window)
    timesheet --tui        # the same in the terminal (also -t)
    timesheet --dry-run    # real data, but nothing is posted, deleted or saved (also --dry, -n)
    timesheet --demo       # fake data, no network, no config needed
    timesheet --ls [TAG]   # show what TAG resolves to (or all open projects)
    timesheet --whoami     # which Simplicate employee your login belongs to
    timesheet --jira-login # log in to Jira in the browser (prints the link)
    timesheet --outlook-login  # log in to Outlook in the browser (prints the link)

Type `tag hours [note]` and press Enter:

    rensa 7.30 development
    tech 45m
    bmr 1                  # without a note, the previous note for the tag is reused

The line underneath shows what an entry will be logged as before you press Enter.

A tag (or a project picked from the suggestions) without hours asks for them in a small dialog.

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

### Window and terminal

`timesheet` opens a window. `timesheet --tui` runs the same thing in the terminal: the week, the
day's entries, the input line with its suggestions and preview, booking from the planning and the
calendar, and the week panel are in both.

- **Falls back to the terminal by itself:** with no desktop to show a window on (over SSH, or a
  server without a desktop), with a terminal-only build, or when the window can't open (it says
  why). `--gui` insists on the window instead.

- **First run:** setup and the Simplicate login happen in the window, so it also works when
  started without a terminal. The login link can be opened again or copied from the window.
- **Light and dark:** the window follows the system setting. `TIMESHEET_THEME=light` or `dark`
  overrides it.
- **Lab Digital style:**
  - **Fonts:** Archivo, Lab Digital's body font (SIL Open Font License, see
    `packaging/fonts/Archivo-OFL.txt`).
  - **Colours:** deep purple and the signature green: a purple background in dark mode, and white
    with purple text in light mode. Selections are green with purple text. All colours are tested
    for contrast.
- **Input field:** suggestions open in a dropdown above it. Tab takes the highlighted suggestion,
  and ↑/↓ move through them. Esc closes the dropdown, and then clears the field.
- **Keyboard:** everything works from the keyboard. Tab and Shift+Tab move between controls, and
  the terminal UI's shortcuts work with Cmd on macOS and Ctrl elsewhere (Cmd+P/Ctrl+P planned,
  Cmd+O/Ctrl+O calendar, Cmd+T/Ctrl+T today, Page Up/Down for days, F1 help, F2 week panel).
- **Screen readers:** every control has a text label for VoiceOver (macOS) and Orca (Linux).
  Status is given in words (`under by 8:30`, `Error: …`), never by colour alone. Tests check that
  each control has an accessible name.
- **Builds:** the window is the `gui` feature, on by default, and in every release binary.
  `cargo build --no-default-features` gives a terminal-only build (it can even be linked
  statically against musl).

### Languages

Lazy speaks English, Dutch, German, French and Spanish.

- **Default:** it follows the system's language: `LANGUAGE`, `LC_ALL`, `LC_MESSAGES` or `LANG`,
  else the system's preferred languages (on a Mac, System Settings → Language & Region). It uses
  the first supported one, else English.
- **Switching:** in the window, use the **Language** menu at the top, which shows each language's
  flag. It's also on the setup and login screens. F3 works in both the window and the terminal. Every language is listed in its own
  name, with **System (…)** first to follow the system again.
- **Remembered:** the choice is kept in `~/.config/timesheet-rs/settings.json`, but not with
  `--dry-run` or `--demo`.
- **What stays English:** `--help` and other command-line output, and error details that come from
  Simplicate, Jira or Microsoft. Notes written to Simplicate (`[TAG] …`) aren't translated either.
- **Translations:** they are in `locales/*.json`. A test checks that every text exists in every
  language with the same placeholders. Other tests draw the window and the terminal UI in each
  language: every control must have a screen-reader name, the font must have every symbol, and the
  terminal must fit 80×24.

### Week panel

On a terminal at least 104 columns wide, a panel next to the week lists the hours booked per
project that week, with the hours planned on it in Simplicate's capacity planner, if it's planned
at all:

    Rensa - Development Fase
      21:30 / 30:00  −8:30
    Tech meeting
      3:00  not planned

- **Colors:** yellow means booked under plan, green means on plan, red means over plan. Projects
  without planning stay white.
- **Bottom:** leave and holidays, the week's total against 40:00, and the total planned.
- **Toggle:** F2 shows or hides the panel.
- **Refresh:** the planning is read once per week you look at; Ctrl+R reads it again.

### Booking from your planning (^P) and your calendar (^O)

Both open a list for the selected day. Each item shows what it will be booked on. Nothing is
logged until you press a key:

| key        | action                                                               |
|------------|----------------------------------------------------------------------|
| ⏎ (or y)   | book the selected item (missing choices are asked as usual)          |
| n          | skip it                                                              |
| e          | put it in the input line to change it first, e.g. the hours          |
| ↑ / ↓      | move                                                                 |
| esc        | close                                                                |

**^P: planned in Simplicate.** Lists your assignments in Simplicate's capacity planner for the
day, with the project, service and hour type from the planning. Hours already logged on the same
project and service are subtracted, and fully logged assignments aren't shown. The note is
`[TAG] <assignment name>`, with the tag you use for that project, else its project number. This
uses Simplicate's API v3 (`planning.assignment.list`) with your normal login.

**^O: meetings in Outlook.** Lists the day's meetings, except all-day, cancelled, declined,
out-of-office and private ones, and ones you already booked. For each meeting:

- **Matching:** a choice you told it to remember comes first, then a known tag in the subject
  (`Acme standup` → `ACME`; `ABC-12 refinement` → ticket `ABC-12`).
- **No match:** ⏎ opens the project search. After the meeting is logged, you're asked whether to
  remember the project: for every occurrence of a recurring meeting, or for meetings with that
  subject.
- **Skipping (n):** skipping a recurring meeting asks whether to skip all its occurrences from
  now on. Skipped meetings stay in the list, struck through. **Unskip** (`u`) offers one again, and
  for a skipped series it offers the whole series again.
- **Hours:** the meeting's length, in minutes. The note is `[TAG] <subject>`.

These decisions are kept in `~/.config/timesheet-rs/calendar.json`. To undo one, remove its line
from `remember` (remembered projects) or `skip` (skipped series), or delete the file. With
`--dry-run` nothing is saved.

**Outlook login:** OAuth in the browser with Microsoft, using the app *timesheet (terminal)*
registered in Lab Digital's Entra tenant. Its ids are in `~/.timesheet`:

```ini
[outlook]
tenant=43624807-9192-4a5b-bc2b-4fa819a44bd5
client_id=02a2a938-07db-4322-a635-e6f30894be2e
```

They're added to an existing config on the next start (not with `--dry-run`). Set `client_id=`
(empty) to turn the calendar off. The first ^O opens the browser; `timesheet --outlook-login`
logs in from the shell instead and prints the link. Access is read-only (`Calendars.Read`). The
login is kept in `~/.config/timesheet-rs/outlook-oauth.json` (mode 600); delete it to log out.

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
| Ctrl+P                 | book what's planned for the day            |
| Ctrl+O                 | book the day's Outlook meetings            |
| F2                     | show / hide the week panel                 |
| F3                     | choose the language                        |
| F1                     | help                                       |
| Esc / Ctrl+C           | cancel / quit                              |

Leave, holidays and locked entries are shown, but you can't edit or delete them. As in the python
tool, you can't log on future dates or on dates more than 60 days back.

## Config (`~/.timesheet`)

On the first run, without a config file, a setup screen lets you log in with your Simplicate
account in the browser, or use an API key and secret instead (Ctrl+K in the terminal). It checks the
login with Simplicate and writes the file (mode 600) with
`url=https://labdigital.simplicate.nl/api/v2` and empty `project_aliases` and `project_numbers` sections.
An existing `[simplicate.tickets]` section (from the python tool) is still read.

**Who you are comes from Simplicate.** Lazy doesn't need your name. It asks Simplicate's MCP
server which employee is behind the login, and shows that person's full name from Simplicate,
including any prefix such as "van de".

- **API key:** needs "MCP usage" enabled in Simplicate (Settings → API keys) for this to work.
- **Older configs:** a `user=` line is no longer needed. It's only used when the API key can't
  identify you, and the python tool still needs it.

```ini
[simplicate]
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
    cargo run -- --tui --demo
    cargo build --no-default-features   # terminal only

## Updates

Lazy updates itself. When it starts (and every few hours while it runs) it looks in the public
releases for a newer version, downloads the one for your machine, checks its SHA-256 checksum and
replaces itself. You keep working: a message and a **↻ updated to X – restart** badge in the
header say when to restart to use the new version.

- **Where:** `[update] url` in `~/.timesheet` (a folder with `latest.json` and the binaries).
  `[update] auto=false`, or an empty `url=`, turns it off. `TIMESHEET_UPDATE_URL` overrides the url.
- **When not:** never with `--demo` or `--dry-run`, nor for a build from source or `cargo install`.
- **Can't replace itself?** If Lazy isn't allowed to write where it is installed, it says so once
  and points to the releases page. The macOS installer makes you the owner of `Lazy.app` so that it can;
  a version installed before updating existed needs one manual install first.
- **Problems:** the last thing that went wrong is in `update.log` in the cache folder
  (`~/Library/Caches/timesheet-rs/` on a Mac, `~/.cache/timesheet-rs/` on Linux).

## Releasing

Nothing is released automatically: merging a pull request only merges it. Releases are made by hand
with the **Release** workflow, and version numbers come from
[changesets](https://github.com/changesets/changesets).

1. **In each PR with a user-facing change:** describe it with `npx changeset`, choosing patch, minor
   or major. This adds a file under `.changeset/`.
2. **To release:** go to *Actions → Release → Run workflow*, on `main`. One run does everything:
   - **Version:** applies the pending changesets in a **chore: release vX.Y.Z** PR. That bumps the
     version in `package.json`, `Cargo.toml` and `Cargo.lock` and updates `CHANGELOG.md`.
     **Approve that PR** (the run links it): `main` wants a person to approve changes that no
     person made. The run then merges it through the merge queue.
   - **Build:** the four binaries (Linux x86_64 and arm64, macOS Apple silicon and Intel), each
     checked and archived.
   - **Installer:** `Lazy-X.Y.Z.pkg`, checked by installing it.
   - **Publish:** tag `vX.Y.Z` on the merged commit, and a GitHub release with every archive, the
     installer, their `.sha256` checksums, and the `CHANGELOG.md` section as notes.
   - **For the updater:** the release also holds `latest.json`, its signature `latest.json.sig`, and
     one plain binary per platform (`scripts/update-manifest.sh`, `scripts/sign-manifest.sh`).
     [Updates](#updates) read them from this repository's latest release, which only works while
     the repository is public.

The run waits up to an hour for the approval. With no pending changesets, the workflow releases
`main` as it is if its version hasn't been released yet, and otherwise fails with "already
released". So a run that failed, or whose release PR was merged by hand, can simply be run again.

**The release key.** Lazy only installs an update whose `latest.json` is signed with the release
key, so a compromised release can't push code to everyone. Make it once, with a recent `openssl`:

    openssl genpkey -algorithm ED25519 -out release-key.pem
    openssl pkey -in release-key.pem -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n'

Put the whole of `release-key.pem` in the repository secret **`RELEASE_SIGNING_KEY`** (*Settings →
Secrets and variables → Actions*), keep a copy somewhere safe, and delete the file. The second
command prints the public key (64 characters): that is `SIGNING_KEY` in `src/update.rs`. The Release
workflow refuses to run with a key the app doesn't have. A lost or leaked key can only be replaced
by releasing an app with a new public key, which everyone then installs by hand.

**What this needs:**
- **Workflow permissions:** *Settings → Actions → General → Workflow permissions* must allow "Read
  and write permissions" and "Allow GitHub Actions to create and approve pull requests".
- **No checks on the release PR:** a PR the workflow opens with the default `GITHUB_TOKEN` doesn't
  start other workflows, so CI doesn't run on it. That's fine while the merge queue requires no
  checks. If CI becomes a required check, give the Release workflow a GitHub App or personal token
  instead, or its PR will wait in the queue.
