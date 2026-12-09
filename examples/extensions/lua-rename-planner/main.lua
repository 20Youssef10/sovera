-- lua-rename-planner: read-only dry run. Prints a rename plan (stripping
-- " (2)"-style duplicate suffixes) through the log and changes nothing.
-- Only the `fs.read` grant on `sovera://local/**` is required.

local entries = sovera.fs.list(".")

local planned = 0
for _, name in ipairs(entries) do
	local target = name:gsub("%s*%(%d+%)", "")
	if target ~= name then
		sovera.log(string.format("rename plan: %s -> %s", name, target))
		planned = planned + 1
	end
end

sovera.log(string.format("rename-planner: %d rename(s) planned, nothing renamed", planned))
