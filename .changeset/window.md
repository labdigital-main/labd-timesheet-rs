---
"timesheet": minor
---

`timesheet` now opens a window with everything the terminal UI does, built with egui; `timesheet --tui` (or `-t`) runs in the terminal, which is also used by itself without a desktop (e.g. over SSH). It works on macOS and Linux, follows the system's light or dark mode, can be used fully from the keyboard, and labels every control for screen readers (VoiceOver, Orca). First-run setup and the Simplicate login happen in the window too. The Linux release binaries now include the window: they're built against glibc 2.31 (Ubuntu 20.04 and newer) instead of static musl, and still need nothing else installed.
