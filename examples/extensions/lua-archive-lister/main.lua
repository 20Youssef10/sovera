-- lua-archive-lister: list mounted archive contents through the gateway.
-- Requires the `fs.read` grant on `sovera://archive/**`; with no archive
-- mounted the host returns an empty listing.

local entries = sovera.fs.list("sovera://archive/")

for _, name in ipairs(entries) do
	sovera.log("archive entry: " .. name)
end

sovera.log(string.format("archive-lister: %d entries", #entries))
