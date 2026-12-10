# lua-rename-planner (Lua, tier `script`)

Read-only dry-run planner: logs `old -> new` renames that strip ` (2)`-style
duplicate suffixes and never writes. Build: none — Lua sources run directly.
Install with
`sovera ext install examples/extensions/lua-rename-planner --yes-grant-all`
(without the flag it only previews the capabilities and installs
nothing); only the `fs.read` grant on `sovera://local/**` is needed
(no write grant exists to approve, by design).
Run: enable it, then invoke it; review the plan in the log before renaming
anything by hand.
