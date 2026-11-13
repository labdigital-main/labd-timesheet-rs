---
"timesheet": minor
---

Log in with your Simplicate account in the browser (OAuth) instead of an API key and secret: `auth=oauth` in `~/.timesheet`, and the default in first-run setup. Tokens are refreshed automatically and kept in `~/.config/timesheet-rs/oauth.json`.
