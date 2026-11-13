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

    cargo install --path .

## Usage

    timesheet              # log hours
    timesheet --dry-run    # real data, but posting and deleting are simulated
    timesheet --demo       # fake data, no network, no config needed
    timesheet --ls [TAG]   # show what TAG resolves to (or all open projects)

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
  typed becomes its tag and is remembered after the first entry. If a tag already points at that project,
  that tag is inserted instead.

### Ambiguous tags get saved to the config

If a tag's search finds more than one project and the one you pick has no tag yet, you're asked for a
tag. The prompt is prefilled with what you typed. If the tag is not already used (in `project_numbers`,
`project_aliases` or for another remembered project), it is added to `~/.timesheet` as
`TAG=project-number` under `[simplicate.project_numbers]`. Nothing else in the file changes. Esc skips
this, and the entry is still logged.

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

On the first run, without a config file, a setup screen asks for your name, API key and secret. It
checks them against Simplicate and writes the file (mode 600) with
`url=https://labdigital.simplicate.nl/api/v2` and empty `project_aliases` and `project_numbers` sections.

```ini
[simplicate]
user=<Full Name as defined in Simplicate>
url=https://labdigital.simplicate.nl/api/v2
key=<api key>
secret=<api secret>

[simplicate.project_numbers]
TECH=103-265

[simplicate.project_aliases]
LSF=LFS

[simplicate.tickets]
LABD-144=LDI-293
```

## Development

    cargo test
    cargo run -- --demo
