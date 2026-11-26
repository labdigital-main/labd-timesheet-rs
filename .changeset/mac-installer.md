---
"timesheet": minor
---

macOS installer: each release now has `Timesheet-X.Y.Z.pkg`, which puts Timesheet (one app for Apple silicon and Intel, with an icon) in Applications and the `timesheet` command in `/usr/local/bin`. It isn't signed by Apple yet, so macOS asks once to allow it. On Linux, `timesheet --install-desktop` adds Timesheet to the application menu. The window has an icon.
