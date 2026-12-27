local names = { auto = "Auto", direct = "Incy", via = "Throne → Incy", alternate = "Netcup", system = "System" }
local modes = { "auto", "direct", "via", "alternate", "system" }
local snapshot, focused, generation = nil, nil, 0

local function refresh(cx)
	if not cx then return end
	generation += 1
	local version = generation
	local pane = string.format("%.0f", cx.session:focused() or 0)
	if pane ~= focused then
		snapshot, focused = nil, pane
		tern.chrome.refresh()
	end
	cx.hosts:send(nil, {op = "status", pane = pane}, {timeout_ms = 1800}):next(function(data, err)
		if version ~= generation then return end
		snapshot = data or {offline = true}
		tern.chrome.refresh()
	end)
end

local function tick(cx)
	refresh(cx)
	tern.timer(3000, tick)
end
tern.timer(50, tick)
tern.on("focus", function(_, cx) refresh(cx) end)

local function render(pane)
	local rows = {{id = "tools", heading = true, text = "AI Routes", actions = {
		{id = "check", label = "Проверить"}, {id = "open", label = "Журнал"},
	}}}
	if not snapshot or snapshot.offline then
		return {text = snapshot and "Routes offline" or "Routes …", tone = snapshot and "error" or "muted", card = rows}
	end
	local text, tone = "AI Routes", "muted"
	local data = snapshot
	if pane and focused == string.format("%.0f", pane.pane) then
		local program = (pane.running and pane.running.line or pane.program or ""):lower()
		for _, agent in {"omp", "agy"} do
			local key = agent .. "-" .. focused
			local mode = data.modes[key] or "auto"
			local live, last = {}, nil
			for _, item in data.active do
				if item.key == key then table.insert(live, names[item.route] .. " ×" .. item.count) end
			end
			for _, item in data.events do
				if item.key == key then last = item break end
			end
			local current = program:match("%f[%w]" .. agent .. "%f[%W]") ~= nil
			if pane.kind == "agent" or current or last or #live > 0 then
				local observed = #live > 0 and table.concat(live, ", ") or "нет активных соединений"
				local failed = last and last.result ~= "connected"
				if failed then observed ..= " · " .. last.result end
				table.insert(rows, {label = agent:upper() .. " · " .. (names[mode] or "?"), text = observed,
					tone = failed and "error" or (#live > 0 and "accent" or "muted")})
				local tabs = {}
				for _, id in modes do
					table.insert(tabs, {id = id, label = id == "via" and "Via" or names[id], selected = mode == id})
				end
				table.insert(rows, {id = key, tabs = true, actions = tabs})
				if current or (#live > 0 and text == "AI Routes") then
					text = agent:upper() .. " · " .. (failed and "ошибка" or (#live > 0 and table.concat(live, ", ") or "—"))
					tone = failed and "error" or (#live == 0 and "muted" or (observed:find("Throne") and "warn" or "accent"))
				end
			end
		end
	end
	table.insert(rows, {heading = true, text = "HTTPS-пробы · не трафик агента"})
	for _, id in {"direct", "via", "alternate"} do
		local h = data.health[id]
		local ok = h and h.ok and os.time() - h.at < 90
		table.insert(rows, {label = names[id], text = ok and ((h.country or "?") .. " · " .. h.ip .. " · " .. h.ms .. " ms") or "нет данных",
			tone = ok and "muted" or "warn"})
	end
	table.insert(rows, {text = "Новые соединения · Via = Throne → Incy · System без Incy", tone = "muted"})
	return {text = text, tone = tone, card = rows}
end

tern.chrome.widget("us", {name = "AI Routes", icon = "wifi", styles = {"text"}, render = render})
local function open(cx) cx:new_block("incy-us.egress", {}) end
tern.command({id = "egress", title = "AI Routes: журнал соединений", run = open})
tern.on("widget_action", function(ev, cx)
	if ev.widget ~= "us" then return false end
	if ev.act == "open" then open(cx) return true end
	local req = {op = "check"}
	if ev.act ~= "check" then
		if not table.find(modes, ev.act) or not focused or (ev.row ~= "omp-" .. focused and ev.row ~= "agy-" .. focused) then return false end
		req = {op = "set", key = ev.row, mode = ev.act}
	end
	cx.hosts:send(nil, req):next(function(ok, err, nextCx)
		if not nextCx then return end
		if not ok then nextCx:toast("error", "AI Routes", err or "Не удалось применить") end
		refresh(nextCx)
	end)
	return true
end)
