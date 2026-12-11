# timesheet

## 1.4.0

### Minor Changes

- 9c0d0d2: - **Updates:** Lazy updates itself. On every start (and every few hours while it runs) it looks for a newer version in the public releases, downloads the one for your machine, checks it and replaces itself. You keep working; a message and a "restart for X" badge in the header say when to restart to use the new version. It never runs with `--demo` or `--dry-run`, nor for a build from source or `cargo install`.
  - **Where it looks:** `[update] url` in `~/.timesheet` (default: the public releases). `[update] auto=false` (or an empty `url=`) turns it off. If Lazy isn't allowed to replace itself where it's installed, it says so once and points to the releases page. The macOS installer now makes you the owner of `Lazy.app`, so that it can; versions installed before this need one manual install first.
  - **Signed releases:** `latest.json` is signed with a key only the repository's secret `RELEASE_SIGNING_KEY` holds, and Lazy installs nothing that isn't signed with the matching public key built into it. Every release also holds `latest.json`, its signature and the plain binaries the updater reads, from this repository's latest release (it must stay public).

### Patch Changes

- 5129a69: - **Order:** the day list runs from the earliest start to the latest (Simplicate sends the latest first). Entries booked without a time keep their order at the top.

## 1.3.0

### Minor Changes

- 1322668: - **Start time:** entries are no longer all booked at 00:00 (which put them in the middle of the night in Simplicate's time-based views and made them overlap). A working day starts at **8:30** and each new entry starts where the last one of that day ends. Change the time with the "Day start…" button next to "Work week…" (or F7): type e.g. `9:00` or `9:15`. It applies to entries you book from then on; the ones already booked stay where they are. Leave doesn't count and an entry always fits within the day. Meetings booked from the calendar follow the same rule, so they don't overlap.
  - **Editing:** an edited entry keeps its start time. If it gets longer and runs into the entries after it, those are moved later, in order (each is booked again at its new time and the old one is deleted, so it gets a new id). Locked entries are never moved; if one would be in the way, or a moved entry would end after midnight, the edited entry goes after the day's last entry instead.
  - **Start times column:** a checkbox "Show start times in the day list" in the Day start popup adds a column with the start time of every entry to the day list (off by default). Entries that were booked without a time show 00:00.

## 1.2.0

### Minor Changes

- d7cceac: - **Work week:** the 40 hours a week are now a setting. Press F4 (or "Work week…" at the right of the toolbar) and type the hours for Monday to Friday, e.g. `8 8 8 8 0`, or one number for the whole week (`36`). It applies from the current week onwards, or from a start date typed after the hours (`8 8 8 8 0 15-1-2027`). Earlier weeks keep what they had (8 hours a weekday before your first setting), so changing your hours doesn't turn old weeks red; type an older start date to cover them too. It is remembered in `settings.json`.
  - **Narrow windows:** the language menu and "Work week…" stay at the right edge when the window gets narrower; the other buttons wrap beside them.
  - **Days off:** a day without hours in your work week (weekends too) is dimmed and has no bar. A day fully covered by leave counts as done.
  - **Underbooked days:** a day under its target is orange today and red when it's in the past (a day with no hours booked yet counts), for up to 60 days back. Flagging is **off by default**: tick "Flag underbooked days" in the work week popup (Tab in the terminal) to turn it on. The choice is kept in `~/.timesheet`, as `[underbooked]` `flag=true` (or `false`); without it, nothing is flagged.
  - **Next underbooked day:** the week header says how many days of the week on show are flagged (nothing when there are none); click it or press F6, which looks across the last 60 days, to go to the next flagged day.
  - **Dismiss:** a "Dismiss" button (F5) stops flagging a past underbooked day; "Flag again" brings it back.
  - **Overbooked:** a day (or a week) with more than its target gets a slightly different colour. Nothing else changes.

## 1.1.2

### Patch Changes

- 9bd67b1: - **Calendar review:** a meeting only counts as already booked while Simplicate has an entry for it that day (a note with the meeting's subject). The local memory alone no longer hides a meeting whose booking was never made or has been removed since.
- a62444d: - **Week arrows:** `‹ ›` before the week number move a week back or on, to the same weekday (like Shift+Page Up/Down). They stop at today and at the oldest day the app shows, and have the accessible names "Previous week" and "Next week".
- 73c6d74: - **Entries table:** the header row is in the semibold face on a band of its own (egui's "strong" style was only a colour, so it looked like the body text); the entries are striped below it.
  - **Week panel:** the week total comes first, on a band with a bar. Projects are cards with a bar coloured by how they stand against the plan, grouped under **Planned** and **Not planned** headings with a subtotal. The heading no longer says "by project" and the "Booked against planned" line is gone.

## 1.1.1

### Patch Changes

- 31ee051: - **Language menu order:** it now reads "Language, flag, menu" everywhere (it was reversed on the setup screens).
  - **Header:** the window header is two rows, with who you are and the language menu first and the buttons below. Tab and screen readers follow the same order as the eye, and the menu never covers the app name, even when zoomed in.
  - **Carry-over:** a language chosen on the setup screens carries over to the timesheet, also in `--demo` and `--dry-run`.
  - **Saving:** if the language can't be saved there, the setup screens now say so.
  - **Messages:** setup and connection messages appear in the chosen language rather than always in English.

## 1.1.0

### Minor Changes

- b0cb692: - Your name now comes from your Simplicate person record, including prefixes ("Wouter van de Kamp", not "Wouter Kamp").
  - The calendar leaves out out-of-office and private meetings.
  - Skipped meetings stay listed, struck through, with an Unskip button (`u`).
  - Entering a tag or project without hours asks for them in a dialog.
  - Planned and Calendar always open, whatever is typed in the input field, which is kept.
  - The window: suggestions open in a dropdown, Tab takes a suggestion, Esc clears the field, the language menu has flags, and it follows Lab Digital's style (Archivo, deep purple and green), with a matching app icon.
  - The app is now called **Lazy** (Log Automatically, Zero Yawns): the window, the Mac app (`Lazy.app`, `Lazy-X.Y.Z.pkg`; the installer removes an older `Timesheet.app`) and the Linux menu entry. The command stays `timesheet`.

## 1.0.0

### Major Changes

- 1e3bda5: Timesheet 1.0: the window and the terminal UI now speak English, Dutch, German, French and Spanish. By default they follow the system's language (falling back to English); the Language menu in the window (or F3, in both) switches language and remembers the choice. Together with the window, the macOS installer, booking from the planning and the Outlook calendar, and the week panel, this is the first stable release.

## 0.8.0

### Minor Changes

- fbf8195: macOS installer: each release now has `Timesheet-X.Y.Z.pkg`, which puts Timesheet (one app for Apple silicon and Intel, with an icon) in Applications and the `timesheet` command in `/usr/local/bin`. It isn't signed by Apple yet, so macOS asks once to allow it. On Linux, `timesheet --install-desktop` adds Timesheet to the application menu. The window has an icon.
- fbf8195: `user=` is no longer needed in `~/.timesheet`: timesheet asks Simplicate which employee is behind your login (through Simplicate's MCP server) and shows the name Simplicate has. Setup no longer asks for your name. An API key needs "MCP usage" enabled in Simplicate for this; an existing `user=` line is only used when the key can't tell.

### Patch Changes

- fbf8195: macOS: shortcut hints in the window read "Cmd+P" instead of a "⌘" symbol the window's font can't draw.

## 0.7.0

### Minor Changes

- 6d419ea: `timesheet` now opens a window with everything the terminal UI does, built with egui; `timesheet --tui` (or `-t`) runs in the terminal, which is also used by itself without a desktop (e.g. over SSH). It works on macOS and Linux, follows the system's light or dark mode, can be used fully from the keyboard, and labels every control for screen readers (VoiceOver, Orca). First-run setup and the Simplicate login happen in the window too. The Linux release binaries now include the window: they're built against glibc 2.31 (Ubuntu 20.04 and newer) instead of static musl, and still need nothing else installed.

## 0.6.0

### Minor Changes

- 55fe4e5: Book hours from your Simplicate planning (Ctrl+P) and your Outlook calendar (Ctrl+O). Both list the day's planned assignments or meetings; each is booked with a keypress or skipped. Meetings are matched to a project by a remembered choice or a tag in the subject, else you search for a project and are asked whether to remember it. Skipping a recurring meeting asks whether to skip the whole series. Outlook uses a browser login (`timesheet --outlook-login`) with read-only calendar access.
- e287755: A side panel (on terminals at least 104 columns wide, F2 to toggle) shows the week's booked hours per project against the hours planned on it in Simplicate. Projects under plan are yellow, on plan green, over plan red, with the difference shown. Below are leave, the week's total against 40:00, and the total planned.

## 0.5.0

### Minor Changes

- 050da3f: Ticket tags resolve through their prefix: `abc-123` uses the project, service and hour type remembered for `abc`, so every new ticket of a known tag is logged without lookups or pickers. A ticket doesn't reuse the prefix's remembered note.

## 0.4.0

### Minor Changes

- 449cdb4: Tags that look like Jira tickets (`ABC-123`) now get the ticket's title from Jira as the description of the booking. The project is still found through the tag. Jira login uses OAuth in the browser (`timesheet --jira-login` to log in from the shell), and the Jira site is configured as `[jira] url` in `~/.timesheet` (default `https://labdigital.atlassian.net`, added automatically).

## 0.3.0

### Minor Changes

- 4f45e27: Log in with your Simplicate account in the browser (OAuth) instead of an API key and secret: `auth=oauth` in `~/.timesheet`, and the default in first-run setup. Tokens are refreshed automatically and kept in `~/.config/timesheet-rs/oauth.json`.

## 0.2.0

### Minor Changes

- e9c0967: Projects picked for an ambiguous or unknown tag are saved to `~/.timesheet` without asking.
  `--dry`/`-n` are accepted as `--dry-run`, and unknown arguments are rejected. Static release
  binaries are published for Linux (x86_64, arm64) and macOS (Apple silicon, Intel).
