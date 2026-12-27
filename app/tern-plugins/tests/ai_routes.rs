//! Execute both halves of the installed plugin with an isolated host boundary.
#![cfg(native)]

use mlua::Lua;

#[test]
fn ai_routes_observe_only_the_focused_pane_and_ignore_stale_replies() {
	let lua = Lua::new();
	lua.load(r#"
		callbacks, hooks, replies = {}, {}, {}
		tern = {
			chrome = { widget = function(id, spec) widget = spec end, refresh = function() end },
			command = function() end, on = function(k, f) hooks[k] = f end,
			timer = function(_, f) table.insert(callbacks, f) end,
			getenv = function() return '/test' end, ui = {}, block = {define = function() end},
		}
		cx = {session = {focused = function() return focused end}, hosts = {send = function(_, _, req)
			last = req
			return {next = function(_, fn) table.insert(replies, fn) end}
		end}}
		function require() return log end
	"#).exec().unwrap();
	let log = lua.load(include_str!("../../../sdk/plugins/examples/ai-routes/log.luau"))
		.eval::<mlua::Table>().unwrap();
	lua.globals().set("log", log).unwrap();
	lua.load(include_str!("../../../sdk/plugins/examples/ai-routes/host.luau")).exec().unwrap();
	lua.load(include_str!("../../../sdk/plugins/examples/ai-routes/window.luau")).exec().unwrap();
	lua.load(r#"
		focused = 7
		callbacks[1](cx)
		focused = 8
		hooks.focus({}, cx)
		local status = {modes={}, health={direct={ok=true,at=os.time(),ip='127.0.0.1',ms=12}}, events={}, active={}}
		replies[2](status)
		replies[1]({offline=true})
		local pane = {pane=8, kind='agent',program='omp'}
		assert(widget.render(pane).text == 'OMP · —')
		status.active = {{key='omp-7',route='direct',count=1}, {key='omp-8',route='via',count=2}}
		local view = widget.render(pane)
		assert(view.tone == 'warn' and view.text == 'OMP · Throne → Incy ×2')
		assert(not hooks.widget_action({widget='us',row='omp-7',act='system'},cx))
		assert(hooks.widget_action({widget='us',row='agy-8',act='direct'},cx))
		assert(last.key == 'agy-8' and last.mode == 'direct')
	"#).exec().unwrap();
}
