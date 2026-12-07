---
"timesheet": minor
---

- **Updates:** Lazy updates itself. On every start (and every few hours while it runs) it looks for a newer version in the public releases, downloads the one for your machine, checks it and replaces itself. You keep working; a message and a "↻ updated to X – restart" badge in the header say when to restart to use the new version. It never runs with `--demo` or `--dry-run`, nor for a build from source or `cargo install`.
- **Where it looks:** `[update] url` in `~/.timesheet` (default: the public releases). `[update] auto=false` (or an empty `url=`) turns it off. If Lazy isn't allowed to replace itself where it's installed, it says so once and points to the releases page. The macOS installer now makes you the owner of `Lazy.app`, so that it can; versions installed before this need one manual install first.
- **Releasing:** the Release workflow also publishes `latest.json` and the plain binaries to a public repository (the variable `PUBLIC_RELEASES_REPO` and the secret `PUBLIC_RELEASES_TOKEN`), where the updater reads them. Without those it skips that step.
