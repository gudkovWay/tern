//! `.terncanvas` and `.stx` knowledge-map exporters with schema validation.
//!
//! Emits `.terncanvas` (`format = "tern-canvas"`, `version = 1`) matching
//! `tools/tern-canvas/scripts/build_canvas.py`,
//! `app/tern/src/view/canvas/script.rs`, and `canvas_picker.luau`, plus
//! portable `.stx` (`stencil = 3`, `snapshot.format = 2`) snapshots.

use std::{
	collections::{BTreeMap, BTreeSet},
	fs::File,
	io::Write as _,
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
	DOMAIN_TWIN_TITLE, LearnError, LearnResult, PACK_VERSION,
	curriculum::{chains, levels, nodes},
	plan::{NodeProgressStatus, compute_plan},
	store::LearnStore,
};

/// Maximum edits permitted by Tern's canvas picker.
pub const MAX_CANVAS_EDITS: usize = 2000;

/// Maximum title length permitted by Tern's canvas picker.
pub const MAX_CANVAS_TITLE_CHARS: usize = 80;

const ALLOWED_SHAPES: &[&str] = &[
	"rect",
	"ellipse",
	"diamond",
	"triangle",
	"text",
	"arrow",
	"line",
	"polygon",
	"curve",
	"ink",
	"highlight",
	"image",
];

const ALLOWED_LOOKS: &[&str] = &["clean", "mono", "sketch"];
const ALLOWED_PAPERS: &[&str] = &["none", "dots", "grid", "lines"];

/// Bounding box of an exported canvas board.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasBounds {
	/// Left coordinate.
	pub x: f64,
	/// Top coordinate.
	pub y: f64,
	/// Total width (`> 0`).
	pub w: f64,
	/// Total height (`> 0`).
	pub h: f64,
}

/// Summary returned after exporting a `.terncanvas` file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasExportReport {
	/// Path where the `.terncanvas` JSON file was written.
	pub output_path: PathBuf,
	/// Format string (`"tern-canvas"`).
	pub format:      String,
	/// Schema version (`1`).
	pub version:     u32,
	/// Board title.
	pub title:       String,
	/// Number of curriculum nodes placed (`27`).
	pub node_count:  usize,
	/// Number of inference hyperedge arrows placed.
	pub edge_count:  usize,
	/// Total native edits emitted.
	pub edit_count:  usize,
	/// Computed viewport bounds.
	pub bounds:      CanvasBounds,
}

#[derive(Clone, Copy, Debug)]
struct NodeRect {
	x: f64,
	y: f64,
	w: f64,
	h: f64,
}

impl NodeRect {
	const fn center_top(self) -> [f64; 2] {
		[self.x + self.w * 0.5, self.y]
	}

	const fn center_bottom(self) -> [f64; 2] {
		[self.x + self.w * 0.5, self.y + self.h]
	}

	const fn center_right(self) -> [f64; 2] {
		[self.x + self.w, self.y + self.h * 0.5]
	}

	const fn center_left(self) -> [f64; 2] {
		[self.x, self.y + self.h * 0.5]
	}
}

/// Builds the in-memory `.terncanvas` (`format = "tern-canvas"`, `version = 1`)
/// JSON document reflecting live monotonic derived progress and all hyperedges.
pub fn build_terncanvas_document(
	store: &LearnStore,
	now_ms: i64,
) -> LearnResult<(Value, CanvasBounds, usize, usize)> {
	let plan = compute_plan(store, now_ms)?;
	let status_by_node: BTreeMap<&str, (NodeProgressStatus, bool)> = plan
		.levels
		.iter()
		.flat_map(|l| &l.nodes)
		.map(|n| (n.node_id.as_str(), (n.status, n.is_due)))
		.collect();

	let padding = 80.0_f64;
	let header_h = 150.0_f64;
	let node_w = 380.0_f64;
	let node_h = 150.0_f64;
	let col_gap = 120.0_f64;
	let row_gap = 130.0_f64;
	let label_offset = 42.0_f64;

	let title = format!("Карта знаний · {DOMAIN_TWIN_TITLE}");
	let subtitle = format!(
		"Пакет {} | Пройдено: {}/{} | В работе: {} | К повтору: {} | Гиперрёбер: {}",
		PACK_VERSION,
		plan.visited_count,
		plan.total_nodes,
		plan.current_count,
		plan.due_count,
		chains().len()
	);

	let cols = 3usize;
	let content_w = (cols as f64) * node_w + ((cols - 1) as f64) * col_gap;
	let total_w = content_w + padding * 2.0;

	let mut edits: Vec<Value> = Vec::new();
	let mut generated_refs: Vec<String> = Vec::new();

	edits.push(json!({
		"op": "add",
		"type": "text",
		"ref": "title",
		"x": padding,
		"y": padding,
		"w": content_w,
		"text": title,
		"color": "ink",
		"font_size": 32,
		"bold": true,
		"italic": false,
	}));
	generated_refs.push("title".to_owned());

	edits.push(json!({
		"op": "add",
		"type": "text",
		"ref": "subtitle",
		"x": padding,
		"y": padding + 54.0,
		"w": content_w,
		"text": subtitle,
		"color": "light slate",
		"font_size": 17,
		"bold": false,
		"italic": false,
	}));
	generated_refs.push("subtitle".to_owned());

	let mut positions: BTreeMap<String, NodeRect> = BTreeMap::new();
	let mut max_y = padding + header_h;

	for (lvl_idx, lvl) in levels().iter().enumerate() {
		let row_y = padding + header_h + (lvl_idx as f64) * (node_h + row_gap);
		let section_ref = format!("group:L{}", lvl.level);
		edits.push(json!({
			"op": "add",
			"type": "text",
			"ref": section_ref,
			"x": padding,
			"y": row_y - label_offset,
			"w": content_w,
			"text": format!("{} · {}", lvl.code, lvl.title),
			"color": "blue",
			"font_size": 20,
			"bold": true,
			"italic": false,
		}));
		generated_refs.push(section_ref);

		let lvl_nodes: Vec<_> = nodes().iter().filter(|n| n.level == lvl.level).collect();
		for (col_idx, node) in lvl_nodes.iter().enumerate() {
			let x = padding + (col_idx as f64) * (node_w + col_gap);
			let y = row_y;
			let rect = NodeRect { x, y, w: node_w, h: node_h };
			positions.insert(node.id.clone(), rect);
			max_y = max_y.max(y + node_h);

			let (status, is_due) = status_by_node
				.get(node.id.as_str())
				.copied()
				.unwrap_or((NodeProgressStatus::Upcoming, false));
			let (color, tag) = match (status, is_due) {
				(NodeProgressStatus::Visited, false) => ("green", "Пройдено"),
				(NodeProgressStatus::Visited, true) => ("emerald", "Пройдено · Повтор"),
				(NodeProgressStatus::Current, true) => ("orange", "В работе · Повтор"),
				(NodeProgressStatus::Current, false) => ("orange", "В работе"),
				(NodeProgressStatus::Upcoming, true) => ("blue", "Старт · К повтору"),
				(NodeProgressStatus::Upcoming, false) => ("light slate", "Впереди"),
			};

			let node_ref = format!("node:{}", node.id);
			let card_text = format!("[{}] {}\n({})", lvl.code, node.title, tag);
			edits.push(json!({
				"op": "add",
				"type": "rect",
				"ref": node_ref,
				"x": x,
				"y": y,
				"w": node_w,
				"h": node_h,
				"text": card_text,
				"color": color,
				"fill": "none",
				"width": 2,
				"align": "center",
				"valign": "middle",
				"font_size": 16,
				"bold": false,
				"italic": false,
			}));
			generated_refs.push(node_ref);
		}
	}

	// Emit arrows for all joint-premise hyperedges (`premises -> conclusion`).
	let mut edge_count = 0usize;
	for chain in chains() {
		let Some(&dst) = positions.get(&chain.conclusion) else {
			continue;
		};
		let is_joint = chain.premises.len() > 1;
		for (p_idx, premise) in chain.premises.iter().enumerate() {
			let Some(&src) = positions.get(premise) else {
				continue;
			};
			let (from_pt, to_pt) = if (src.y - dst.y).abs() < 1.0 {
				if src.x < dst.x {
					(src.center_right(), dst.center_left())
				} else {
					(src.center_left(), dst.center_right())
				}
			} else if src.y < dst.y {
				(src.center_bottom(), dst.center_top())
			} else {
				(src.center_top(), dst.center_bottom())
			};
			let edge_ref = format!("edge:{}:p{}", chain.id, p_idx + 1);
			let edge_label = if is_joint && p_idx == 0 {
				format!("+ ({} посылки)", chain.premises.len())
			} else {
				String::new()
			};
			let edge_color = if is_joint { "blue" } else { "light slate" };
			edits.push(json!({
				"op": "add",
				"type": "arrow",
				"ref": edge_ref,
				"from_point": from_pt,
				"to_point": to_pt,
				"color": edge_color,
				"width": 2,
				"text": edge_label,
				"end_head": "filled",
				"route": "straight",
			}));
			generated_refs.push(edge_ref);
			edge_count += 1;
		}
	}

	let bounds = CanvasBounds {
		x: 0.0,
		y: 0.0,
		w: total_w,
		h: max_y + padding,
	};

	edits.push(json!({
		"op": "show",
		"x": bounds.x,
		"y": bounds.y,
		"w": bounds.w,
		"h": bounds.h,
	}));

	let doc = json!({
		"format": "tern-canvas",
		"version": 1,
		"title": title,
		"look": "clean",
		"paper": "dots",
		"locale": "ru",
		"project": "tern-learn",
		"view": "architecture",
		"mapId": "prob-stats-knowledge-map",
		"irSchema": "tern.canvas.ir@1",
		"generatedRefs": generated_refs,
		"edits": edits,
	});

	validate_terncanvas_value(&doc)?;
	Ok((doc, bounds, nodes().len(), edge_count))
}

/// Exports the live curriculum knowledge map as a validated `.terncanvas` JSON
/// file written atomically to `output_path`.
pub fn export_terncanvas(
	store: &LearnStore,
	output_path: &Path,
	now_ms: i64,
) -> LearnResult<CanvasExportReport> {
	let (doc, bounds, node_count, edge_count) = build_terncanvas_document(store, now_ms)?;
	let title = doc["title"].as_str().unwrap_or_default().to_owned();
	let edit_count = doc["edits"].as_array().map_or(0, Vec::len);

	if let Some(parent) = output_path.parent()
		&& !parent.as_os_str().is_empty()
	{
		std::fs::create_dir_all(parent).map_err(|err| LearnError::io(parent, err))?;
	}
	let mut bytes = serde_json::to_vec_pretty(&doc)?;
	bytes.push(b'\n');

	let tmp = output_path.with_extension(format!("terncanvas.tmp.{}", std::process::id()));
	{
		let mut file = File::create(&tmp).map_err(|err| LearnError::io(&tmp, err))?;
		file.write_all(&bytes).map_err(|err| LearnError::io(&tmp, err))?;
		file.sync_all().map_err(|err| LearnError::io(&tmp, err))?;
	}
	std::fs::rename(&tmp, output_path).map_err(|err| LearnError::io(output_path, err))?;

	Ok(CanvasExportReport {
		output_path: output_path.to_path_buf(),
		format: "tern-canvas".to_owned(),
		version: 1,
		title,
		node_count,
		edge_count,
		edit_count,
		bounds,
	})
}

/// Validates a `.terncanvas` JSON object against EVERY invariant checked by
/// `canvas_picker.luau` and `app/tern/src/view/canvas/script.rs`.
pub fn validate_terncanvas_value(doc: &Value) -> LearnResult<()> {
	let Some(obj) = doc.as_object() else {
		return Err(LearnError::Validation(".terncanvas root must be a JSON object".to_owned()));
	};
	if obj.get("format").and_then(Value::as_str) != Some("tern-canvas") {
		return Err(LearnError::Validation("format must be \"tern-canvas\"".to_owned()));
	}
	if obj.get("version").and_then(Value::as_u64) != Some(1) {
		return Err(LearnError::Validation("version must be 1".to_owned()));
	}
	let title = obj
		.get("title")
		.and_then(Value::as_str)
		.ok_or_else(|| LearnError::Validation("missing string title".to_owned()))?;
	if title.trim().is_empty()
		|| title.chars().count() > MAX_CANVAS_TITLE_CHARS
		|| title.chars().any(char::is_control)
	{
		return Err(LearnError::Validation(format!("invalid title: {title:?}")));
	}
	if let Some(look) = obj.get("look").and_then(Value::as_str)
		&& !ALLOWED_LOOKS.contains(&look)
	{
		return Err(LearnError::Validation(format!("unsupported look: {look}")));
	}
	if let Some(paper) = obj.get("paper").and_then(Value::as_str)
		&& !ALLOWED_PAPERS.contains(&paper)
	{
		return Err(LearnError::Validation(format!("unsupported paper: {paper}")));
	}

	let edits = obj
		.get("edits")
		.and_then(Value::as_array)
		.ok_or_else(|| LearnError::Validation("edits must be an array".to_owned()))?;
	if edits.is_empty() || edits.len() > MAX_CANVAS_EDITS {
		return Err(LearnError::Validation(format!(
			"edits length {} outside 1..={MAX_CANVAS_EDITS}",
			edits.len()
		)));
	}

	let mut refs = BTreeSet::new();
	let mut has_show = false;
	for (idx, edit) in edits.iter().enumerate() {
		let Some(e) = edit.as_object() else {
			return Err(LearnError::Validation(format!("edit[{idx}] must be an object")));
		};
		let op = e
			.get("op")
			.and_then(Value::as_str)
			.ok_or_else(|| LearnError::Validation(format!("edit[{idx}] missing op")))?;
		match op {
			"add" => {
				let kind = e
					.get("type")
					.and_then(Value::as_str)
					.ok_or_else(|| LearnError::Validation(format!("edit[{idx}] missing type")))?;
				if !ALLOWED_SHAPES.contains(&kind) {
					return Err(LearnError::Validation(format!(
						"edit[{idx}] unsupported shape type {kind:?}"
					)));
				}
				for key in ["from_shape", "to_shape"] {
					if let Some(target_ref) = e.get(key).and_then(Value::as_str)
						&& !refs.contains(target_ref)
					{
						return Err(LearnError::Validation(format!(
							"edit[{idx}] references unknown {key}={target_ref:?}"
						)));
					}
				}
				if let Some(r) = e.get("ref") {
					let rs = r.as_str().ok_or_else(|| {
						LearnError::Validation(format!("edit[{idx}] ref must be string"))
					})?;
					if rs.is_empty() || !refs.insert(rs.to_owned()) {
						return Err(LearnError::Validation(format!(
							"edit[{idx}] empty or duplicate ref {rs:?}"
						)));
					}
				}
			},
			"show" => {
				let x = e.get("x").and_then(Value::as_f64);
				let y = e.get("y").and_then(Value::as_f64);
				let w = e.get("w").and_then(Value::as_f64);
				let h = e.get("h").and_then(Value::as_f64);
				if x.is_none_or(|v| !v.is_finite())
					|| y.is_none_or(|v| !v.is_finite())
					|| w.is_none_or(|v| !v.is_finite() || v <= 0.0)
					|| h.is_none_or(|v| !v.is_finite() || v <= 0.0)
				{
					return Err(LearnError::Validation(format!(
						"edit[{idx}] show requires finite x/y and positive w/h"
					)));
				}
				has_show = true;
			},
			"look" | "paper" => {},
			other => {
				return Err(LearnError::Validation(format!(
					"edit[{idx}] unexpected op {other:?}"
				)));
			},
		}
	}

	if !has_show {
		return Err(LearnError::Validation("missing final show edit".to_owned()));
	}
	Ok(())
}

/// Exports a portable `stencil-canvas` `.stx` format 3 snapshot JSON value.
///
/// Format: `{"stencil": 3, "snapshot": {"format": 2, "meta": ..., "shapes": [...], "assets": []}}`,
/// compatible with `lib/canvas/src/export/file.rs`.
pub fn export_stx_snapshot(store: &LearnStore, now_ms: i64) -> LearnResult<Value> {
	let plan = compute_plan(store, now_ms)?;
	let status_by_node: BTreeMap<&str, NodeProgressStatus> = plan
		.levels
		.iter()
		.flat_map(|l| &l.nodes)
		.map(|n| (n.node_id.as_str(), n.status))
		.collect();

	const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
	let mut shapes: Vec<Value> = Vec::new();
	let mut next_id: u64 = 1;
	let mut z_counter: usize = 0;

	let mut next_z = || {
		let idx = z_counter;
		z_counter += 1;
		if idx < 62 {
			format!("a{}", BASE62[idx] as char)
		} else {
			let hi = BASE62[(idx / 62).min(61)] as char;
			let lo = BASE62[idx % 62] as char;
			format!("b{hi}{lo}")
		}
	};

	for (lvl_idx, lvl) in levels().iter().enumerate() {
		let row_y = 120.0 + (lvl_idx as f64) * 260.0;
		for (col_idx, node) in nodes().iter().filter(|n| n.level == lvl.level).enumerate() {
			let id = next_id;
			next_id += 1;
			let x = 80.0 + (col_idx as f64) * 460.0;
			let swatch = match status_by_node
				.get(node.id.as_str())
				.copied()
				.unwrap_or(NodeProgressStatus::Upcoming)
			{
				NodeProgressStatus::Visited => "@4",  // Green
				NodeProgressStatus::Current => "@2",  // Orange
				NodeProgressStatus::Upcoming => "@d", // Light slate
			};
			shapes.push(json!({
				"id": format!("{id:016x}"),
				"index": next_z(),
				"x": x,
				"y": row_y,
				"type": "geo",
				"props": {
					"form": "rect",
					"w": 380.0,
					"h": 140.0,
					"stroke": { "color": swatch, "width": 2.0 },
					"label": {
						"text": format!("[{}] {}", lvl.code, node.title),
						"style": { "color": "@0", "size": 16.0 }
					}
				}
			}));
		}
	}

	Ok(json!({
		"stencil": 3,
		"snapshot": {
			"format": 2,
			"meta": {
				"look": "clean",
				"paper": "dots"
			},
			"shapes": shapes,
			"assets": []
		}
	}))
}
