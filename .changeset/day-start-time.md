---
"timesheet": minor
---

- **Start time:** entries are no longer all booked at 00:00 (which put them in the middle of the night in Simplicate's time-based views and made them overlap). A working day starts at **8:30** and each new entry starts where the last one of that day ends. Change the time in the work week popup (F4) with `@9:00` after the hours, e.g. `8 8 8 8 0 @9:00`. Leave doesn't count and an entry always fits within the day. Meetings booked from the calendar follow the same rule, so they don't overlap.
- **Editing:** an edited entry keeps its start time. If it gets longer and runs into the entries after it, those are moved later, in order (each is booked again at its new time and the old one is deleted, so it gets a new id). Locked entries are never moved; if one would be in the way, or a moved entry would end after midnight, the edited entry goes after the day's last entry instead.
