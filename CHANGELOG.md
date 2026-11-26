# timesheet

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
