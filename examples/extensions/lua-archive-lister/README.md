# lua-archive-lister (Lua, tier `script`)

Lists entries under `sovera://archive/` (archives mounted by the host) to the
log. Build: none — Lua sources run directly.
Install with
`sovera ext install examples/extensions/lua-archive-lister --yes-grant-all`
to approve its `fs.read` grant on `sovera://archive/**` (without the
flag it only previews that capability and installs nothing).
Run: enable it, mount an archive, then invoke it. With nothing mounted it
logs an empty listing rather than failing.
