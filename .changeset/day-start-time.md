---
"timesheet": minor
---

- **Start time:** entries are no longer all booked at 00:00 (which put them in the middle of the night in Simplicate's time-based views and made them overlap). A working day starts at **8:30** and each new entry starts where the last one of that day ends. Change the time with the "Day start…" button next to "Work week…" (or F7): type e.g. `9:00` or `9:15`. It applies to entries you book from then on; the ones already booked stay where they are. Leave doesn't count and an entry always fits within the day. Meetings booked from the calendar follow the same rule, so they don't overlap.
- **Editing:** an edited entry keeps its start time. If it gets longer and runs into the entries after it, those are moved later, in order (each is booked again at its new time and the old one is deleted, so it gets a new id). Locked entries are never moved; if one would be in the way, or a moved entry would end after midnight, the edited entry goes after the day's last entry instead.
- **Start times column:** a checkbox "Show start times in the day list" in the Day start popup adds a column with the start time of every entry to the day list (off by default). Entries that were booked without a time show 00:00.
