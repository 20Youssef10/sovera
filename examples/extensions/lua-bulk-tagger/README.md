# lua-bulk-tagger (Lua, tier `script`)

Writes a `<name>.tag` sidecar next to every `.txt` file in the current directory.
Build: none — Lua sources run directly. Install with
`sovera ext install examples/extensions/lua-bulk-tagger --yes-grant-all`
to approve the `fs.read` + `fs.write` grants on `sovera://local/**` it
requests (without the flag it only previews those capabilities and
installs nothing).
Run: enable it (`sovera ext enable dev.sovera.examples.bulk-tagger`), then
invoke it from the host; a denial (missing grant) is the expected failure
mode when grants were not approved.
