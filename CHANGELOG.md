# timesheet

## 0.3.0

### Minor Changes

- 4f45e27: Log in with your Simplicate account in the browser (OAuth) instead of an API key and secret: `auth=oauth` in `~/.timesheet`, and the default in first-run setup. Tokens are refreshed automatically and kept in `~/.config/timesheet-rs/oauth.json`.

## 0.2.0

### Minor Changes

- e9c0967: Projects picked for an ambiguous or unknown tag are saved to `~/.timesheet` without asking.
  `--dry`/`-n` are accepted as `--dry-run`, and unknown arguments are rejected. Static release
  binaries are published for Linux (x86_64, arm64) and macOS (Apple silicon, Intel).
