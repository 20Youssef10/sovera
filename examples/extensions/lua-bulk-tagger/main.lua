-- lua-bulk-tagger: write a `<name>.tag` sidecar next to every `.txt` file
-- in the current directory. Runs through the capability gateway, so the
-- `fs.read`/`fs.write` grants on `sovera://local/**` must be approved at
-- install time; without them the host calls below are denied.

local entries = sovera.fs.list(".")

local count = 0
for _, name in ipairs(entries) do
	if name:sub(-4) == ".txt" then
		sovera.fs.write(name .. ".tag", "tagged\n")
		count = count + 1
	end
end

sovera.log(string.format("bulk-tagger: wrote %d .tag sidecar(s)", count))
