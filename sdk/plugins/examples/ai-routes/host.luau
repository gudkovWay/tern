local egress = require("./log")
local ui = tern.ui
local REFRESH_MS = 5000
local config = tern.getenv("TERN_CONFIG_DIR") or ((tern.getenv("XDG_CONFIG_HOME") or (tern.getenv("HOME") .. "/.config")) .. "/tern")
local root = config .. "/ai-routes/"
local function snapshot()
    local data = tern.json.decode(tern.fs.read(root .. "status.json", 131072))
    if math.abs(os.time() - data.at) > 25 then error("stale") end
    return data
end

local function valid(key)
    return type(key) == "string" and #key <= 24 and (key:match("^omp%-%d+$") or key:match("^agy%-%d+$"))
end

tern.on("message", function(ev)
    local req = ev.data
    if type(req) ~= "table" then return false end
    if req.op == "status" then
        local ok, data = pcall(snapshot)
        if not ok then return { offline = true } end
        data.modes = {}
        for _, agent in {"omp", "agy"} do
            local key = agent .. "-" .. tostring(req.pane)
            if valid(key) and tern.fs.exists(root .. key .. ".mode") then
                data.modes[key] = tern.fs.read(root .. key .. ".mode", 32)
            end
        end
        while #data.events > 12 do table.remove(data.events) end
        return data
    end
    local argv = {"python3", config .. "/plugins/incy-us/router.py"}
    if req.op == "check" then
        table.insert(argv, "check")
    elseif req.op == "set" and valid(req.key) and type(req.mode) == "string" then
        table.insert(argv, "set")
        table.insert(argv, req.key)
        table.insert(argv, req.mode)
    else
        return false
    end
    tern.process.run(argv, {timeout_ms = 2500}, function(result) ev:reply(result.status == 0) end)
end)

local function group(rows)
	local list, by_family = {}, {}
	for _, row in ipairs(rows) do
		local bucket = by_family[row.family]
		if not bucket then
			bucket = { name = row.family, count = 0, hosts = {} }
			by_family[row.family] = bucket
			list[#list + 1] = bucket
		end
		bucket.count = bucket.count + row.count
		bucket.hosts[#bucket.hosts + 1] = row
	end
	table.sort(list, function(a, b) return a.count > b.count end)
	return list
end

local function signature(rows)
	local parts = {}
	for _, row in ipairs(rows) do
		parts[#parts + 1] = row.host .. ":" .. row.count
	end
	return table.concat(parts, ",")
end

local function build_view(state)
	local groups = group(state.rows)
	local total = 0
	for _, bucket in ipairs(groups) do
		total = total + bucket.count
	end
	local nodes = {}
	for index, bucket in ipairs(groups) do
		local children = {}
		for _, row in ipairs(bucket.hosts) do
			children[#children + 1] = {
				label = { ui.span(row.host), ui.span("   ×" .. row.count .. "   " .. row.last, "muted") },
			}
		end
		nodes[#nodes + 1] = {
			label = { ui.span(bucket.name, "accent"), ui.span("   " .. bucket.count, "muted") },
			open = index == 1,
			children = children,
		}
	end
	local parts = {
		ui.row({
			ui.text(ui.span("Incy · общий журнал Xray", "muted")),
			ui.badge(tostring(total) .. " соединений", total > 0 and "success" or "muted"),
		}),
	}
	local ok, data = pcall(snapshot)
    if ok then
        local events = {}
        for _, event in data.events do
            table.insert(events, { label = {ui.span(os.date("%H:%M:%S", event.at) .. "   " .. event.key .. "   "),
                ui.span(event.mode .. " → " .. event.route .. "   " .. event.result .. "   " .. event.host, "muted")} })
        end
        if #events > 0 then
            table.insert(parts, 1, ui.tree({{label = {ui.span("AI Routes · последние соединения", "accent")}, open = true, children = events}}))
        end
    else
        table.insert(parts, 1, ui.text(ui.span("Маршрутизатор недоступен", "error")))
    end
    if #nodes > 0 then
		parts[#parts + 1] = ui.tree(nodes)
	else
		parts[#parts + 1] = ui.text(ui.span(state.err or "пока ни одного запроса через узел", "muted"))
	end
	return { main = ui.col(parts) }
end

tern.block.define("egress", {
	init = function(cx, args, saved)
		local state = { rows = {}, err = nil, signature = "", cx = cx }
		local function reload(force)
			egress.read(400, function(rows, err)
				local ok, data = pcall(snapshot)
				local next_signature = signature(rows) .. (ok and tern.json.encode(data.events[1] or {}) or "offline")
				local changed = force or next_signature ~= state.signature
				state.rows, state.err, state.signature = rows, err, next_signature
				-- Re-rendering resets the tree's open groups, so only a real change redraws.
				if changed and state.cx then state.cx:render() end
			end)
		end
		state.reload = reload
		reload(true)
		local function tick()
			reload(false)
			tern.timer(REFRESH_MS, tick)
		end
		tern.timer(REFRESH_MS, tick)
		return state
	end,

	title = function()
		return "AI Routes"
	end,

	font = "sans",

	key = function(state, key)
		if key.name == "r" and not key.ctrl then
			state.reload(true)
			return true
		end
		return false
	end,

	view = function(state, cx)
		state.cx = cx
		local ok, result = pcall(build_view, state)
		if ok then
			return result
		end
		tern.log.error("incy-us", "egress.view failed", tostring(result))
		return { main = ui.text(ui.span("view error: " .. tostring(result), "error")) }
	end,
})
