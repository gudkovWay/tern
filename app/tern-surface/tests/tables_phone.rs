//! Wide markdown tables in OMP/AGY chats on a phone (`html.tn-phone`):
//! stack each row's cells vertically as full-width labeled cards without
//! right-edge clipping, disable sticky first-column pinning on narrow
//! viewports, and switch cleanly between Cards and Table grid modes.

use serde_json::json;
use stencil_ui::{Document, NodeId, Tag, css};

use crate::support::Pane;

fn descendants(doc: &Document, root: NodeId, pred: impl Fn(&Document, NodeId) -> bool) -> Vec<NodeId> {
	let mut out = Vec::new();
	let mut stack = vec![root];
	while let Some(id) = stack.pop() {
		if pred(doc, id) {
			out.push(id);
		}
		for &child in doc.children(id).iter().rev() {
			stack.push(child);
		}
	}
	out
}

#[test]
fn wide_chat_table_stacks_into_unclipped_cards_on_phone_and_toggles_grid() {
	let md = "| step_order | step_name | input_fields |\n|---:|---|---|\n| 0 | `ingress_filter` | \
	          `appeal_id`, `version`, `order_id`, `client_id`, `terminal`, `order_status`, \
	          `file_meta` (`ext`, `size`), активный конфиг |\n| 1 | `layer0_preflight` | `order` \
	          (валюта, метод), список файлов (`file_id`, `sha256`, `client_id`) |\n";

	let mut pane = Pane::new();
	pane.phone = true;
	let root = pane.app.ui.root();
	pane.app.ui.add_class(root, "tn-phone");
	pane.app.ui.set_viewport(390.0, 844.0, 1.0);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "a1", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "m1", "k": "md", "p": {"text": md}},
		]},
	]}]]));
	pane.sync();
	pane.app.ui.update(0.0);

	let md_el = pane.el("m1").expect("markdown mounted");
	let tbl = descendants(&pane.app.ui, md_el, |d, n| d.has_class(n, "tbl"))[0];
	assert!(pane.app.ui.has_class(tbl, "md-tbl-wide"));
	assert!(!pane.app.ui.has_class(tbl, "md-tbl-grid"));

	let thead = descendants(&pane.app.ui, tbl, |d, n| d.node(n).tag() == Some(Tag::Thead))[0];
	assert!(!pane.app.ui.node(thead).layout().has_box, "card mode hides thead");

	let rows = descendants(&pane.app.ui, tbl, |d, n| {
		d.node(n).tag() == Some(Tag::Tr)
			&& d.parent(n).is_some_and(|p| d.node(p).tag() == Some(Tag::Tbody))
	});
	assert_eq!(rows.len(), 2);

	let cells = descendants(&pane.app.ui, rows[0], |d, n| d.node(n).tag() == Some(Tag::Td));
	assert_eq!(cells.len(), 3);
	let rects: Vec<_> = cells.iter().map(|&c| pane.app.ui.rect(c).raw()).collect();
	assert!(
		rects[0].y < rects[1].y && rects[1].y < rects[2].y,
		"cells stack vertically in card mode: {rects:?}"
	);
	for (i, r) in rects.iter().enumerate() {
		assert!(
			r.x + r.w <= 390.5,
			"card cell {i} must stay within 390px phone viewport, got right={}",
			r.x + r.w
		);
		assert!(r.w >= 280.0, "card cell {i} gets full readable card width, got w={}", r.w);
	}
	assert_eq!(
		pane.app.ui.node(cells[0]).style().computed.keyword(css::Property::Position),
		Some(css::Keyword::Static),
		"first cell is not sticky on phone"
	);

	// Toggle to grid mode and verify thead returns and first cell stays non-sticky.
	let grid_btn = descendants(&pane.app.ui, md_el, |d, n| d.has_class(n, "md-tbl-lay-g"))[0];
	pane.click(grid_btn);
	pane.app.ui.update(0.0);
	assert!(pane.app.ui.has_class(tbl, "md-tbl-grid"));
	assert!(pane.app.ui.node(thead).layout().has_box, "grid mode restores thead");
	assert_eq!(
		pane.app.ui.node(cells[0]).style().computed.keyword(css::Property::Position),
		Some(css::Keyword::Static),
		"first cell stays non-sticky in phone grid mode"
	);
}
