-- Shared reading of xray's access log: which hosts really left through the
-- US node (outbound tag us-ai), how often, and when last.

local M = {}

M.LOG = (tern.getenv("HOME") or "") .. "/.cache/incy-us/access.log"

local FAMILIES = {
	{ name = "OpenAI", patterns = { "chatgpt%.com", "openai%.com", "oaiusercontent%.com", "oaistatic%.com" } },
	{ name = "Anthropic", patterns = { "anthropic%.com", "claude%.ai" } },
	{ name = "Z.ai", patterns = { "z%.ai", "zhipu" } },
	{ name = "Google", patterns = { "googleapis%.com" } },
	{ name = "DeepSeek", patterns = { "deepseek%.com" } },
}

-- The widget's own health probe must not look like a request people made.
M.PROBE_HOST = "speed.cloudflare.com"
local PROBE_HOSTS = { ["ip-api.com"] = true, [M.PROBE_HOST] = true }

function M.family(host)
	for _, fam in ipairs(FAMILIES) do
		for _, pattern in ipairs(fam.patterns) do
			if host:find(pattern) then return fam.name end
		end
	end
	return "прочее"
end

local function host_of(dest)
	dest = dest:gsub("^//", ""):gsub("^https?://", "")
	dest = dest:gsub("^tcp:", ""):gsub("^udp:", "")
	local head = dest:match("^([^/]+)") or dest
	return head:match("^(.*):%d+$") or head
end

--- Calls `done(rows, err)` with rows = `{ host, count, last, family }`, busiest first.
function M.read(lines, done)
	tern.process.run({ "tail", "-n", tostring(lines), M.LOG }, { timeout_ms = 3000 }, function(result)
		local by_host, order = {}, {}
		for line in result.stdout:gmatch("[^\n]+") do
			local ts, dest, outbound = line:match("(%d%d:%d%d:%d%d)%S* from %S+ accepted (%S+) %[%w+ %-> ([%w%-]+)%]")
			local host = (dest and outbound == "us-ai") and host_of(dest) or nil
			if host and not PROBE_HOSTS[host] then
				local row = by_host[host]
				if not row then
					row = { host = host, count = 0, last = ts, family = M.family(host) }
					by_host[host] = row
					order[#order + 1] = row
				end
				row.count = row.count + 1
				row.last = ts
			end
		end
		table.sort(order, function(a, b) return a.count > b.count end)
		local err
		if result.status ~= 0 then
			err = result.stderr ~= "" and result.stderr:gsub("%s+$", "") or ("tail exited " .. result.status)
		end
		done(order, err)
	end)
end

return M
