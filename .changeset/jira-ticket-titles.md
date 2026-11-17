---
"timesheet": minor
---

Tags that look like Jira tickets (`ABC-123`) now get the ticket's title from Jira as the description of the booking. The project is still found through the tag. Jira login uses OAuth in the browser (`timesheet --jira-login` to log in from the shell), and the Jira site is configured as `[jira] url` in `~/.timesheet` (default `https://labdigital.atlassian.net`, added automatically).
