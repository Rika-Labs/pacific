-- Pure formatter for machine-move divider labels in transcripts and tests.

local M = {}

local function say(key: string, english: string, args: { [string]: any }?): string
	if (ui :: any) == nil then
		return english
	end
	return ui.t(key, args):get()
end

function M.format(m: any): (string, string?)
	local dest = if m.to and m.to ~= "" then m.to else "device"
	local parts: { string } = {
		say("ds.transcript.moved_to", `Moved to {dest}`, { to = dest }),
	}
	local h = m.handoff
	local skipped_line: string? = nil
	if h then
		if h.branch and h.branch ~= "" then
			table.insert(parts, say("ds.transcript.moved_branch", `branch {h.branch}`, { branch = h.branch }))
		end
		if type(h.unpushed_commits) == "number" and h.unpushed_commits > 0 then
			local n = h.unpushed_commits
			table.insert(
				parts,
				say(
					"ds.transcript.moved_commits",
					if n == 1 then "1 unpushed commit" else `{n} unpushed commits`,
					{ n = n }
				)
			)
		end
		if type(h.changed_files) == "number" and h.changed_files > 0 then
			local n = h.changed_files
			table.insert(
				parts,
				say(
					"ds.transcript.moved_files",
					if n == 1 then "1 modified file" else `{n} modified files`,
					{ n = n }
				)
			)
		end
		if type(h.skipped_files) == "table" and #h.skipped_files > 0 then
			local n = #h.skipped_files
			local list = table.concat(h.skipped_files, ", ")
			local label = say(
				"ds.transcript.moved_skipped",
				if n == 1 then "1 file skipped (>5 MiB)" else `{n} files skipped (>5 MiB)`,
				{ n = n }
			)
			skipped_line = `{label}: {list}`
		end
	end
	return table.concat(parts, " · "), skipped_line
end

return M
