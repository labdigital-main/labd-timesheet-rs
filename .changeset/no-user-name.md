---
"timesheet": minor
---

`user=` is no longer needed in `~/.timesheet`: timesheet asks Simplicate which employee is behind your login (through Simplicate's MCP server) and shows the name Simplicate has. Setup no longer asks for your name. An API key needs "MCP usage" enabled in Simplicate for this; an existing `user=` line is only used when the key can't tell.
