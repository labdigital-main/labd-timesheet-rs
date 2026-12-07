---
"timesheet": minor
---

- **Updates:** Lazy updates itself. On every start (and every few hours while it runs) it looks for a newer version in the public releases, downloads the one for your machine, checks it and replaces itself. You keep working; a message and a "restart for X" badge in the header say when to restart to use the new version. It never runs with `--demo` or `--dry-run`, nor for a build from source or `cargo install`.
- **Where it looks:** `[update] url` in `~/.timesheet` (default: the public releases). `[update] auto=false` (or an empty `url=`) turns it off. If Lazy isn't allowed to replace itself where it's installed, it says so once and points to the releases page. The macOS installer now makes you the owner of `Lazy.app`, so that it can; versions installed before this need one manual install first.
- **Signed releases:** `latest.json` is signed with a key only the repository's secret `RELEASE_SIGNING_KEY` holds, and Lazy installs nothing that isn't signed with the matching public key built into it. Every release also holds `latest.json`, its signature and the plain binaries the updater reads, from this repository's latest release (it must stay public).
