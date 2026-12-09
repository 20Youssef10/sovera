-- lua-archive-lister: list mounted archive contents through the gateway.
-- Requires the `fs.read` grant on `sovera://archive/**`. Archive paths
-- are per-mount (`sovera://archive/<oid>/...`, oid = the mounted
-- archive's 32-hex id): replace `<oid>` below with the id of the
-- archive being listed (faces and tests substitute the mounted id).
-- Returns the entry names joined with commas.

local entries = sovera.fs.list("sovera://archive/<oid>/")

for _, name in ipairs(entries) do
	sovera.log("archive entry: " .. name)
end

sovera.log(string.format("archive-lister: %d entries", #entries))

return table.concat(entries, ",")
