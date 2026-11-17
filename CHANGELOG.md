# timesheet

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
