---
"timesheet": minor
---

- **Start time:** entries are no longer all booked at 00:00 (which put them in the middle of the night in Simplicate's time-based views and made them overlap). A working day starts at **8:30** and each new entry starts where the last one of that day ends. Change the time in the work week popup (F4) with `@9:00` after the hours, e.g. `8 8 8 8 0 @9:00`. Leave doesn't count, an entry you edit doesn't push itself later, and an entry always fits within the day.
