---
"timesheet": minor
---

- **Work week:** the 40 hours a week are now a setting. Press F4 (or "Work week…" at the right of the toolbar) and type the hours for Monday to Friday, e.g. `8 8 8 8 0`, or one number for the whole week (`36`). It applies from the current week onwards, or from a start date typed after the hours (`8 8 8 8 0 15-1-2027`). Earlier weeks keep what they had (8 hours a weekday before your first setting), so changing your hours doesn't turn old weeks red; type an older start date to cover them too. It is remembered in `settings.json`.
- **Narrow windows:** the language menu and "Work week…" stay at the right edge when the window gets narrower; the other buttons wrap beside them.
- **Days off:** a day without hours in your work week (weekends too) is dimmed and has no bar. A day fully covered by leave counts as done.
- **Underbooked days:** a day under its target is orange today and red when it's in the past (a day with no hours booked yet counts), for up to 60 days back. Flagging is **off by default**: tick "Flag underbooked days" in the work week popup (Tab in the terminal) to turn it on. The choice is kept in `~/.timesheet`, as `[underbooked]` `flag=true` (or `false`); without it, nothing is flagged.
- **Next underbooked day:** the week header says how many days of the week on show are flagged (nothing when there are none); click it or press F6, which looks across the last 60 days, to go to the next flagged day.
- **Dismiss:** a "Dismiss" button (F5) stops flagging a past underbooked day; "Flag again" brings it back.
- **Overbooked:** a day (or a week) with more than its target gets a slightly different colour. Nothing else changes.
