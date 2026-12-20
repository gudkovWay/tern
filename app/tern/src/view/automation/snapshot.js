function(op) {
	"use strict";
	const store = globalThis.__tern ??= {refs: new Map(), ids: new WeakMap(), next: 1};
	const clean = value => String(value ?? "").replace(/\s+/g, " ").trim();
	const clip = value => clean(value).slice(0, 120);
	const failure = (kind, message) => ({error: {kind, message}});
	const ref = element => {
		let id = store.ids.get(element);
		if (!id) {
			id = "e" + store.next++;
			store.ids.set(element, id);
			store.refs.set(id, new WeakRef(element));
		}
		return id;
	};
	const lookup = id => {
		const element = store.refs.get(id)?.deref();
		return element?.isConnected ? element : null;
	};
	const hidden = element => {
		if (element.dataset?.ternOverlay === "1") return true;
		const style = getComputedStyle(element);
		return element.hidden || element.inert || element.getAttribute("aria-hidden") === "true"
			|| style.display === "none" || style.visibility === "hidden"
			|| style.visibility === "collapse";
	};
	const FIELDS = "input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]):not([type=reset]):not([type=image]):not([type=file]):not([type=range]),textarea";
	const ICONS = new Map(Object.entries({
		calendar: "calendar calender datepicker datetimepicker daterange date dates",
		clock: "clock time timepicker",
		search: "search magnifier magnify loupe",
		close: "close times xmark dismiss",
		clear: "clear eraser",
		menu: "menu hamburger burger navicon",
		"show password": "eye eyeslash visibility reveal",
		attach: "attach attachment paperclip",
		upload: "upload",
		download: "download",
		edit: "edit pencil",
		delete: "delete trash bin garbage",
		plus: "plus add",
		minus: "minus subtract",
		settings: "settings gear cog cogs",
		cart: "cart basket",
		user: "user account profile person avatar",
		like: "heart like favorite favourite",
		share: "share",
		filter: "filter funnel",
		sort: "sort",
		info: "info",
		help: "help question",
		phone: "phone",
		mail: "mail envelope email",
		print: "print printer",
		home: "home house",
		notifications: "bell notification notifications",
		star: "star",
		play: "play",
		pause: "pause",
		copy: "copy clipboard duplicate",
		refresh: "refresh reload sync",
		location: "location pin marker geo",
		lock: "lock",
		more: "dots ellipsis kebab meatballs",
		check: "check tick checkmark",
		send: "send",
		microphone: "mic microphone",
		camera: "camera",
		expand: "expand",
		collapse: "collapse",
		previous: "prev previous",
		next: "next",
		"sign out": "logout signout",
	}).flatMap(([meaning, words]) => words.split(" ").map(word => [word, meaning])));
	const ARROWS = new Set(["arrow", "chevron", "caret", "angle", "triangle"]);
	const TOWARD = {
		left: "left arrow", prev: "left arrow", previous: "left arrow", back: "left arrow",
		right: "right arrow", next: "right arrow", forward: "right arrow",
		down: "down arrow", up: "up arrow",
	};
	const iconOf = element => {
		const words = [];
		const add = text => words.push(...String(text ?? "").replace(/([a-z])([A-Z])/g, "$1 $2")
			.toLowerCase().split(/[^a-z]+/).filter(Boolean));
		const read = node => {
			for (const attr of ["class", "data-icon", "data-testid", "id", "name"]) {
				add(node.getAttribute?.(attr));
			}
			if (node.localName === "use") {
				add((node.getAttribute("href") || node.getAttribute("xlink:href") || "").split("#").pop());
			}
			if (node.localName === "img" || node.localName === "image") {
				add((node.getAttribute("src") || node.getAttribute("href") || "")
					.split(/[?#]/)[0].split("/").pop().replace(/\.\w+$/, ""));
			}
		};
		read(element);
		const bg = getComputedStyle(element).backgroundImage || "";
		const bgMatch = bg.match(/url\(["']?([^"')]+)["']?\)/);
		if (bgMatch) add(bgMatch[1].split(/[?#]/)[0].split("/").pop().replace(/\.\w+$/, ""));
		for (const node of Array.from(element.querySelectorAll?.("*") ?? []).slice(0, 12)) read(node);
		for (const word of words) {
			if (ARROWS.has(word)) return words.map(other => TOWARD[other]).find(Boolean) || "arrow";
			if (ICONS.has(word)) return ICONS.get(word);
		}
		return "";
	};
	const fieldOf = element => {
		for (let up = element.parentElement, k = 0; up && k < 3; up = up.parentElement, k++) {
			const found = Array.from(up.querySelectorAll(FIELDS)).filter(f => !element.contains(f));
			if (found.length > 1) return null;
			if (found.length !== 1) continue;
			const field = found[0];
			if (!visible(field)) return null;
			const a = element.getBoundingClientRect(), b = field.getBoundingClientRect();
			const across = Math.max(0, a.left - b.right, b.left - a.right);
			const down = Math.max(0, a.top - b.bottom, b.top - a.bottom);
			return across <= 16 && down <= 4 ? field : null;
		}
		return null;
	};
	const showCursor = (x, y, pulse) => {
		const host = document.body ?? document.documentElement;
		if (!host) return;
		let cur = store.cursor;
		if (!cur || !cur.isConnected) {
			cur = document.createElement("div");
			cur.dataset.ternOverlay = "1";
			cur.style.cssText = "position:fixed;left:0;top:0;z-index:2147483647;pointer-events:none;"
				+ "width:18px;height:18px;margin:-3px 0 0 -3px;border-radius:999px;"
				+ "border:2px solid #e07a5f;background:rgba(224,122,95,.28);"
				+ "box-shadow:0 2px 10px rgba(0,0,0,.35);opacity:0;"
				+ "transition:transform 220ms cubic-bezier(.22,1,.36,1),opacity 220ms ease;";
			host.appendChild(cur);
			store.cursor = cur;
		}
		cur.style.opacity = "1";
		cur.style.transform = `translate3d(${Math.round(x)}px,${Math.round(y)}px,0)`;
		if (pulse) {
			const ring = document.createElement("div");
			ring.dataset.ternOverlay = "1";
			ring.style.cssText = `position:fixed;left:${Math.round(x)}px;top:${Math.round(y)}px;`
				+ "z-index:2147483647;pointer-events:none;width:14px;height:14px;"
				+ "margin:-7px 0 0 -7px;border-radius:999px;border:2px solid #e07a5f;"
				+ "opacity:.9;transform:scale(.6);transition:transform 380ms ease-out,opacity 380ms ease-out;";
			host.appendChild(ring);
			requestAnimationFrame(() => {
				ring.style.transform = "scale(2.6)";
				ring.style.opacity = "0";
			});
			setTimeout(() => ring.remove(), 420);
		}
		clearTimeout(store.cursorTimer);
		store.cursorTimer = setTimeout(() => {
			if (store.cursor?.isConnected) store.cursor.style.opacity = "0";
		}, 2400);
	};
	const visible = element => {
		for (let current = element; current; current = current.parentElement
			?? current.getRootNode().host) {
			if (hidden(current)) return false;
		}
		return true;
	};
	if (op.op === "act") {
		const element = lookup(op.ref);
		if (!element || !visible(element)) {
			return failure("not_found", "stale or hidden ref: " + op.ref);
		}
		if (element.matches(":disabled") || element.getAttribute("aria-disabled") === "true") {
			return failure("invalid", "element is disabled");
		}
		if (op.action === "fill" && !(element.isContentEditable
			|| element instanceof HTMLTextAreaElement
			|| element instanceof HTMLInputElement && !["checkbox", "radio", "file", "button",
				"submit", "reset", "hidden", "image", "range", "color"].includes(element.type))) {
			return failure("invalid", "fill requires a text field or editable element");
		}
		if (op.action === "fill" && element.readOnly) {
			return failure("invalid", "element is read-only");
		}
		element.scrollIntoView({block: "center", inline: "center", behavior: "instant"});
		if (op.action === "press") element.focus({preventScroll: true});
		if (op.action === "select") {
			if (!(element instanceof HTMLSelectElement)) {
				return failure("invalid", "select requires a select element");
			}
			const option = Array.from(element.options).find(option => option.value === op.text);
			if (!option || option.disabled) {
				return failure("invalid", "no enabled option: " + op.text);
			}
			element.value = op.text;
			element.dispatchEvent(new Event("input", {bubbles: true, composed: true}));
			element.dispatchEvent(new Event("change", {bubbles: true}));
			return {skip: true};
		}
		if (op.action === "check" || op.action === "uncheck") {
			const native = element instanceof HTMLInputElement
				&& ["checkbox", "radio"].includes(element.type);
			const aria = element.getAttribute("aria-checked");
			if (!native && aria === null) return failure("invalid", "element is not checkable");
			const wanted = op.action === "check";
			if (native && element.type === "radio" && !wanted && element.checked) {
				return failure("invalid", "a radio button cannot be unchecked by clicking");
			}
			if ((native ? element.checked : aria === "true") === wanted) return {skip: true};
		}
		const rect = element.getBoundingClientRect();
		const left = Math.max(0, rect.left), right = Math.min(innerWidth, rect.right);
		const top = Math.max(0, rect.top), bottom = Math.min(innerHeight, rect.bottom);
		if (right <= left || bottom <= top) {
			return failure("not_found", "element has no visible bounds");
		}
		const cx = (left + right) / 2, cy = (top + bottom) / 2;
		// Verify the target is not occluded by an unrelated modal/overlay.
		const hit = document.elementFromPoint(cx, cy);
		if (hit && hit !== element && !element.contains(hit) && !hit.contains(element)
			&& hit.dataset?.ternOverlay !== "1"
			&& ["click", "check", "uncheck", "fill"].includes(op.action)) {
			const hitRect = hit.getBoundingClientRect();
			if (hitRect.width >= rect.width * 0.9 && hitRect.height >= rect.height * 0.9) {
				const hitStyle = getComputedStyle(hit);
				if (hitStyle.pointerEvents !== "none" && Number(hitStyle.opacity) > 0.1) {
					return failure("invalid", "element is covered by another overlay: " + clip(hit.localName));
				}
			}
		}
		showCursor(cx, cy, ["click", "check", "uncheck", "fill"].includes(op.action));
		return {x: cx, y: cy};
	}
	const implicit = element => {
		const tag = element.localName;
		if (/^h[1-6]$/.test(tag)) return "heading";
		if (tag === "input") {
			return ({checkbox: "checkbox", radio: "radio", range: "slider", number: "spinbutton",
				button: "button", submit: "button", reset: "button", image: "button",
				search: "searchbox", hidden: "none"})[element.type] ?? "textbox";
		}
		if (tag === "a") return element.hasAttribute("href") ? "link" : "generic";
		if (tag === "select") return element.multiple || element.size > 1 ? "listbox" : "combobox";
		return ({button: "button", textarea: "textbox", img: "img", nav: "navigation",
			main: "main", aside: "complementary", header: "banner", footer: "contentinfo",
			ul: "list", ol: "list", li: "listitem", table: "table", tr: "row", td: "cell",
			th: element.scope === "row" ? "rowheader" : "columnheader", option: "option",
			progress: "progressbar", meter: "meter", summary: "button", details: "group",
			iframe: "iframe", dialog: "dialog", fieldset: "group", form: "form",
			section: "region", article: "article"})[tag]
			?? (element.isContentEditable ? "textbox" : "generic");
	};
	const children = element => element.shadowRoot?.childNodes
		?? (element.localName === "slot" && element.assignedNodes().length
			? element.assignedNodes() : element.childNodes);
	const content = element => {
		let text = "";
		const collect = node => {
			if (node.nodeType === Node.TEXT_NODE) text += " " + node.textContent;
			else if (node instanceof Element && !hidden(node)
				&& !["script", "style", "template", "iframe"].includes(node.localName)) {
				for (const child of children(node)) collect(child);
			}
		};
		collect(element);
		return clean(text);
	};
	const name = (element, role) => {
		const root = element.getRootNode();
		const ids = element.getAttribute("aria-labelledby");
		if (ids) {
			const value = clean(ids.split(/\s+/).map(id => root.getElementById?.(id)?.textContent ?? "")
				.join(" "));
			if (value) return clip(value);
		}
		if (element.hasAttribute("aria-label")) return clip(element.getAttribute("aria-label"));
		if (element.labels?.length) return clip(Array.from(element.labels).map(content).join(" "));
		if (element.localName === "fieldset") {
			const legend = element.querySelector(":scope > legend");
			if (legend) return clip(content(legend));
		}
		if (element.localName === "img" || element.type === "image") return clip(element.alt);
		if (element.localName === "input" && ["button", "submit", "reset"].includes(element.type)) {
			return clip(element.value || (element.type === "submit" ? "Submit" : "Reset"));
		}
		if (["button", "link", "heading", "option", "cell", "columnheader", "rowheader",
			"listitem"].includes(role)) {
			const text = clip(content(element));
			if (text) return text;
		}
		const fallback = clip(element.getAttribute("title")
			|| element.getAttribute("placeholder")
			|| element.querySelector?.("img[alt]")?.alt
			|| element.querySelector?.("svg title")?.textContent);
		if (fallback) return fallback;
		if (["button", "link", "menuitem", "tab", "checkbox", "radio", "switch"].includes(role)) {
			const box = element.getBoundingClientRect();
			const icon = box.width <= 96 && box.height <= 96 ? iconOf(element) : "";
			const field = fieldOf(element);
			if (icon && field) return `icon=${icon} for [${ref(field)}]`;
			if (icon) return `icon=${icon}`;
			if (field) return `for [${ref(field)}]`;
		}
		return "";
	};
	const interactive = (element, role) => ["button", "link", "textbox", "searchbox", "checkbox",
		"radio", "combobox", "listbox", "slider", "spinbutton", "switch", "menuitem",
		"menuitemcheckbox", "menuitemradio", "tab", "treeitem", "option"].includes(role)
		|| element.tabIndex >= 0 || element.isContentEditable;
	if (op.op === "pick") {
		// A newer pick cancels the one still waiting.
		store.pick?.(null);
		const selector = element => {
			const parts = [];
			for (let current = element; current instanceof Element;
				current = current.parentElement) {
				const tag = CSS.escape(current.localName);
				if (current.id) {
					const id = "#" + CSS.escape(current.id);
					if (current.getRootNode().querySelectorAll?.(id).length === 1) {
						parts.unshift(id);
						break;
					}
				}
				const parent = current.parentElement;
				const same = parent ? Array.from(parent.children)
					.filter(sibling => sibling.localName === current.localName) : [];
				parts.unshift(same.length > 1
					? tag + ":nth-of-type(" + (same.indexOf(current) + 1) + ")" : tag);
				if (!parent) break;
			}
			return parts.join(" > ");
		};
		const describe = element => {
			const role = element.getAttribute("role")?.split(/\s+/)[0] || implicit(element);
			const rect = element.getBoundingClientRect();
			const picked = {ref: ref(element), selector: selector(element),
				tag: element.localName, role};
			const label = name(element, role);
			if (label) picked.name = label;
			const text = clip(content(element));
			if (text) picked.text = text;
			if ("value" in element && !["button", "link", "option"].includes(role)) {
				picked.value = element.type === "password" ? "••••" : String(element.value);
			}
			picked.box = {x: rect.x, y: rect.y, width: rect.width, height: rect.height};
			return picked;
		};
		return new Promise(resolve => {
			const box = document.createElement("div");
			box.style.cssText = "position:fixed;z-index:2147483647;pointer-events:none;"
				+ "box-sizing:border-box;border:2px solid #3b82f6;"
				+ "background:rgba(59,130,246,.15);border-radius:2px;display:none;left:0;top:0";
			(document.body ?? document.documentElement).appendChild(box);
			let current = null;
			const target = event => {
				const element = event.composedPath().find(node => node instanceof Element);
				return element && element !== box ? element : null;
			};
			const show = element => {
				current = element;
				if (!element) { box.style.display = "none"; return; }
				const rect = element.getBoundingClientRect();
				Object.assign(box.style, {display: "block", left: rect.left + "px",
					top: rect.top + "px", width: rect.width + "px", height: rect.height + "px"});
			};
			const swallow = event => {
				event.preventDefault();
				event.stopImmediatePropagation();
			};
			const hover = event => show(target(event));
			const press = event => swallow(event);
			const click = event => {
				swallow(event);
				const element = target(event) ?? current;
				if (element) finish(element);
			};
			const key = event => {
				if (event.key !== "Escape") return;
				swallow(event);
				finish(null);
			};
			const listeners = [["pointermove", hover], ["mouseover", hover],
				["pointerdown", press], ["mousedown", press], ["pointerup", press],
				["mouseup", press], ["auxclick", press], ["dblclick", press],
				["contextmenu", press], ["click", click], ["keydown", key]];
			const finish = element => {
				for (const [type, listener] of listeners) {
					removeEventListener(type, listener, true);
				}
				box.remove();
				if (store.pick === finish) store.pick = null;
				resolve(element && element.isConnected
					? {picked: describe(element), url: location.href, title: document.title}
					: {cancelled: true, url: location.href, title: document.title});
			};
			for (const [type, listener] of listeners) addEventListener(type, listener, true);
			store.pick = finish;
		});
	}
	let root = document.body ?? document.documentElement;
	if (op.root) {
		try { root = /^e\d+$/.test(op.root) ? lookup(op.root) : document.querySelector(op.root); }
		catch (_) { return failure("invalid", "invalid root selector"); }
		if (!root || !visible(root)) return failure("not_found", "no visible root: " + op.root);
	}
	const limit = Math.min(3000, Math.max(1, op.nodes ?? 400));
	const depth = op.depth ?? Infinity;
	const frames = [];
	let used = 1, more = 0, further;
	const walk = (element, parent, level, blocked = false) => {
		if (hidden(element) || ["script", "style", "template"].includes(element.localName)) return;
		const role = element.getAttribute("role")?.split(/\s+/)[0] || implicit(element);
		const label = name(element, role);
		const generic = ["none", "presentation", "generic"].includes(role)
			|| ["form", "region"].includes(role) && !label;
		const active = interactive(element, role);
		if (element.localName === "iframe") {
			frames.push({title: element.title || undefined, src: element.src});
		}
		let next = parent, nextLevel = level, cut = blocked;
		if (!generic || active) {
			if (blocked || level > depth || used >= limit) {
				more++;
				cut = true;
				if (!further && active) further = ref(element);
			} else {
				const node = {role: generic ? "group" : role};
				if (label) node.name = label;
				if (active) node.ref = ref(element);
				if (role === "heading") node.level = Number(element.getAttribute("aria-level")
					|| element.localName.slice(1)) || undefined;
				if ("value" in element && !["button", "link", "option"].includes(role)) {
					node.value = element.type === "password" ? "••••" : String(element.value);
				} else if (element.isContentEditable) node.value = content(element);
				const states = [];
				for (const state of ["checked", "disabled", "expanded", "selected", "required"]) {
					const aria = element.getAttribute("aria-" + state);
					if (aria === "mixed") states.push(state + "=mixed");
					else if (aria === "true" || aria === null && element[state] === true
						|| state === "disabled" && element.matches(":disabled")) states.push(state);
				}
				if (element.getRootNode().activeElement === element) states.push("focused");
				if (states.length) node.states = states;
				(parent.children ??= []).push(node);
				used++;
				next = node;
				nextLevel++;
			}
		}
		if (element.localName === "iframe") return;
		for (const child of children(element)) {
			if (child instanceof Element) walk(child, next, nextLevel, cut);
			else if (child.nodeType === Node.TEXT_NODE && (generic || !label || op.mode === "text")) {
				const text = clip(child.textContent);
				if (!text) continue;
				if (cut || nextLevel > depth || used >= limit) more++;
				else { (next.children ??= []).push({role: "text", name: text}); used++; }
			}
		}
	};
	const tree = {role: "document", name: clip(document.title)};
	if (root) walk(root, tree, 0);
	const answer = {url: location.href, title: document.title, more, frames};
	if (op.format === "text") {
		const lines = [];
		const render = (node, level) => {
			lines.push("  ".repeat(level) + "- " + node.role
				+ (node.name ? " " + JSON.stringify(node.name) : "")
				+ (node.ref ? " [" + node.ref + "]" : "")
				+ (node.value !== undefined ? " value=" + JSON.stringify(node.value) : "")
				+ (node.states ? " (" + node.states.join(", ") + ")" : ""));
			for (const child of node.children ?? []) render(child, level + 1);
		};
		render(tree, 0);
		if (more) lines.push("[… " + more + " more nodes; " + (further
			? 'root="' + further + '" reads further' : "increase depth/nodes to read further") + "]");
		answer.text = lines.join("\n");
	} else answer.tree = tree;
	return answer;
}
