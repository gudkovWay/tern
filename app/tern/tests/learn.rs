//! End-to-end integration tests for `tern learn` CLI against an isolated
//! `TERN_LEARN_DIR` and `TERN_LEARN_EXPORT_DIR`.
#![cfg(unix)]

use std::{
	io::Write as _,
	path::Path,
	process::{Command, Output, Stdio},
};

use serde_json::Value;
use tern_learn::{
	canvas::validate_terncanvas_value,
	fsrs::Rating,
	store::ReviewEvent,
};

use crate::checkout;

fn learn_cmd(data_dir: &Path, export_dir: &Path, args: &[&str]) -> Command {
	let mut cmd = Command::new(checkout::tern());
	cmd.arg("learn")
		.args(args)
		.env("TERN_LEARN_DIR", data_dir)
		.env("TERN_LEARN_EXPORT_DIR", export_dir)
		.env_remove("TERN_PANE_SOCKET")
		.env_remove("TERN_WINDOW_SOCKET")
		.env_remove("TERN_WINDOW_KEY");
	cmd
}

fn run_ok(data_dir: &Path, export_dir: &Path, args: &[&str]) -> String {
	let output = learn_cmd(data_dir, export_dir, args)
		.output()
		.expect("tern learn runs");
	assert!(
		output.status.success(),
		"tern learn {args:?} failed ({}):\nstdout: {}\nstderr: {}",
		output.status,
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr),
	);
	String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

fn run_json(data_dir: &Path, export_dir: &Path, args: &[&str]) -> Value {
	let text = run_ok(data_dir, export_dir, args);
	serde_json::from_str(&text)
		.unwrap_or_else(|e| panic!("invalid JSON for tern learn {args:?}: {e}\n{text}"))
}

fn run_with_stdin(data_dir: &Path, export_dir: &Path, args: &[&str], stdin_data: &str) -> Output {
	let mut child = learn_cmd(data_dir, export_dir, args)
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.expect("tern learn spawns");
	child
		.stdin
		.as_mut()
		.expect("stdin")
		.write_all(stdin_data.as_bytes())
		.expect("write stdin");
	child.wait_with_output().expect("wait")
}

#[test]
fn omp_starts_lesson_and_agy_continues_with_exact_evidence_and_pending_draft_cue() {
	let tmp = tempfile::tempdir().expect("tempdir");
	let data_dir = tmp.path().join("learn-data");
	let export_dir = tmp.path().join("learn-export");

	// Help exits 0 cleanly.
	let help = run_ok(&data_dir, &export_dir, &["--help"]);
	assert!(help.contains("tern learn"));
	assert!(help.contains("side-question"));
	assert!(help.contains("export-canvas"));

	// Initial status: 27 curriculum nodes, 6 starter due.
	let status = run_json(&data_dir, &export_dir, &["status", "--json"]);
	assert_eq!(status["total_nodes"], 27);
	assert_eq!(status["active_nodes"], 6);
	assert_eq!(status["due_now"], 6);
	assert_eq!(status["daily_goal"], 6);
	assert_eq!(status["health"]["healthy"], true);

	// 1. OMP starts lesson in Разбор.
	let lesson = run_json(
		&data_dir,
		&export_dir,
		&["lesson", "l1-three-denoms", "--mode", "razbor", "--device", "omp", "--json"],
	);
	assert_eq!(lesson["node_id"], "l1-three-denoms");
	assert_eq!(lesson["mode"], "razbor");
	assert_eq!(lesson["device_id"], "omp");
	assert!(!lesson["worked_example"].as_str().unwrap().is_empty());
	assert!(!lesson["python_lab"].as_str().unwrap().is_empty());

	// 2. OMP generates variant after Разбор -> seed auto-bumps away from 0, ZERO spoilers!
	let variant_raw = run_ok(
		&data_dir,
		&export_dir,
		&["variant", "l1-three-denoms", "--mode", "discrimination", "--json"],
	);
	assert!(!variant_raw.contains("model_solution"), "variant leaked model_solution");
	assert!(!variant_raw.contains("correct_choice_id"), "variant leaked correct_choice_id");
	let variant: Value = serde_json::from_str(&variant_raw).expect("variant JSON");
	let seed = variant["seed"].as_u64().expect("effective seed");
	assert!(seed > 0, "seed must auto-bump away from 0 after Разбор");
	assert_eq!(variant["seed_bumped"], true);
	let seed_str = seed.to_string();

	// 3. OMP unlocks hint rung R3 (triggers draft cue) — still zero spoilers!
	let hint_raw = run_ok(
		&data_dir,
		&export_dir,
		&[
			"hint",
			"l1-three-denoms",
			"--seed",
			&seed_str,
			"--mode",
			"discrimination",
			"--rung",
			"3",
			"--device",
			"omp",
			"--json",
		],
	);
	assert!(!hint_raw.contains("model_solution"));
	assert!(!hint_raw.contains("correct_choice_id"));
	let hint: Value = serde_json::from_str(&hint_raw).expect("hint JSON");
	assert_eq!(hint["rung"], 3);
	assert_eq!(hint["triggers_draft_cue"], true);

	// 4. OMP grades with first-class `idk` + thinking trace + confidence -> emits pending draft cue.
	let graded = run_json(
		&data_dir,
		&export_dir,
		&[
			"grade",
			"l1-three-denoms",
			"--seed",
			&seed_str,
			"--mode",
			"discrimination",
			"--choice",
			"idk",
			"--hint-rung",
			"3",
			"--learn-mode",
			"practice",
			"--confidence",
			"25",
			"--thinking",
			"Смешиваю FP/N_neg и FP/N_pred+",
			"--device",
			"omp",
			"--json",
		],
	);
	assert_eq!(graded["is_idk"], true);
	assert_eq!(graded["confidence"], 25);
	assert!(graded["thinking_event_id"].as_str().is_some());
	let saved_drafts = graded["saved_drafts"].as_array().expect("saved drafts");
	assert!(!saved_drafts.is_empty(), "idk/R3+ must propose at least one draft cue");
	let draft_id = saved_drafts[0]["draft_id"].as_str().unwrap().to_owned();

	// 5. AGY continues exact same lesson via `tern learn resume --device agy --json`.
	let resumed = run_json(
		&data_dir,
		&export_dir,
		&["resume", "--device", "agy", "--json"],
	);
	assert_eq!(resumed["last_node_id"], "l1-three-denoms");
	assert_eq!(resumed["node_id"], "l1-three-denoms");
	assert_eq!(resumed["viewed_worked_example"], true);
	assert_eq!(resumed["last_device_id"], "omp");
	assert_eq!(resumed["requested_device"], "agy");
	assert_eq!(resumed["evidence"]["visits"], 1);
	assert_eq!(resumed["evidence"]["idk_count"], 1);
	assert_eq!(resumed["evidence"]["max_hint_rung"], 3);
	assert!(resumed["pending_drafts"].as_u64().unwrap() >= 1);
	let resume_drafts = resumed["pending_draft_cues"].as_array().unwrap();
	assert!(resume_drafts.iter().any(|d| d["draft_id"] == draft_id));

	// 6. Propose-cues -> approve-cue promotes draft to active FSRS-6 pool; dismiss-cue works too.
	let listed = run_json(
		&data_dir,
		&export_dir,
		&["propose-cues", "l1-three-denoms", "--status", "pending", "--json"],
	);
	assert!(listed["drafts"].as_array().unwrap().iter().any(|d| d["draft_id"] == draft_id));
	let approved = run_json(&data_dir, &export_dir, &["approve-cue", &draft_id, "--json"]);
	assert_eq!(approved["approved"], true);
	assert_eq!(approved["cue"]["node_id"], "l1-three-denoms");

	let manual = run_json(
		&data_dir,
		&export_dir,
		&[
			"propose-cues",
			"l1-three-denoms",
			"--prompt",
			"Что в знаменателе FDR?",
			"--answer",
			"Все предсказанные положительные|FDR = FP / (TP + FP)",
			"--json",
		],
	);
	let manual_draft_id = manual["created"]["draft_id"].as_str().unwrap().to_owned();
	let dismissed = run_json(
		&data_dir,
		&export_dir,
		&["dismiss-cue", &manual_draft_id, "--json"],
	);
	assert_eq!(dismissed["dismissed"], true);
	assert_eq!(dismissed["draft"]["status"], "dismissed");
}

#[test]
fn side_question_physically_redacts_model_solution_and_correct_choice_id() {
	let tmp = tempfile::tempdir().expect("tempdir");
	let data_dir = tmp.path().join("learn-data");
	let export_dir = tmp.path().join("learn-export");

	let sq_raw = run_ok(
		&data_dir,
		&export_dir,
		&[
			"side-question",
			"l1-three-denoms",
			"--seed",
			"42",
			"--mode",
			"discrimination",
			"--question",
			"Почему знаменатель зависит от Reject?",
			"--max-rung",
			"5",
			"--json",
		],
	);
	assert!(!sq_raw.contains("model_solution"), "side-question MUST NOT contain model_solution");
	assert!(
		!sq_raw.contains("correct_choice_id"),
		"side-question MUST NOT contain correct_choice_id"
	);
	assert!(!sq_raw.contains("exact_value"), "side-question MUST NOT contain exact_value");

	let sq: Value = serde_json::from_str(&sq_raw).expect("side-question JSON");
	assert_eq!(sq["node_id"], "l1-three-denoms");
	assert_eq!(sq["learner_question"], "Почему знаменатель зависит от Reject?");
	let hints = sq["revealed_hints"].as_array().expect("revealed_hints");
	assert!(
		hints.iter().all(|h| h["rung"].as_u64().unwrap() <= 4),
		"side-question MUST cap revealed hints at <= R4 (never R5): {hints:?}"
	);

	// Cross-check against actual grade output: model_solution text must not appear in side-question!
	let grade = run_json(
		&data_dir,
		&export_dir,
		&[
			"grade",
			"l1-three-denoms",
			"--seed",
			"42",
			"--mode",
			"discrimination",
			"--choice",
			"idk",
			"--json",
		],
	);
	let solution = grade["model_solution"].as_str().unwrap();
	assert!(!solution.is_empty());
	assert!(
		!sq_raw.contains(solution),
		"side-question output must never leak model_solution text"
	);
}

#[test]
fn side_question_without_seed_logs_razbor_questions_and_triggers_read_only_friction() {
	let tmp = tempfile::tempdir().expect("tempdir");
	let data_dir = tmp.path().join("learn-data");
	let export_dir = tmp.path().join("learn-export");

	// Read-only friction scan on a missing directory succeeds without creating fsrs.sqlite or writer.lock!
	let empty_friction = run_json(&data_dir, &export_dir, &["friction", "--json"]);
	assert_eq!(empty_friction["session_events_seen"], 0);
	assert_eq!(empty_friction["triggered_nodes"].as_array().unwrap().len(), 0);
	assert!(!data_dir.join("fsrs.sqlite").exists(), "friction must not create fsrs.sqlite");
	assert!(!data_dir.join("writer.lock").exists(), "friction must not create writer.lock");

	// Scenario 2: 6 conversational notation questions during Разбор on l0-log-odds WITHOUT --seed!
	let questions = [
		"Что означает Σ?",
		"Как читать P(A|B)?",
		"Что такое p_upper?",
		"Почему интервал (0, 1)?",
		"Что такое LR?",
		"Чем odds отличается от odd/even?",
	];
	for q in questions {
		let sq_raw = run_ok(
			&data_dir,
			&export_dir,
			&[
				"side-question",
				"--node",
				"l0-log-odds",
				"--question",
				q,
				"--device",
				"omp",
				"--json",
			],
		);
		assert!(!sq_raw.contains("model_solution"));
		assert!(!sq_raw.contains("correct_choice_id"));
		assert!(!sq_raw.contains("exact_value"));
		let sq: Value = serde_json::from_str(&sq_raw).expect("seedless side-question JSON");
		assert_eq!(sq["node_id"], "l0-log-odds");
		assert!(sq["variant_id"].is_null(), "seedless side-question must have variant_id: null");
		assert_eq!(sq["learner_question"], q);
	}

	// Verify sessions/events.jsonl persisted SideQuestionAsked { variant_id: None, question }.
	let events_raw = std::fs::read_to_string(data_dir.join("sessions/events.jsonl"))
		.expect("read sessions/events.jsonl");
	let lines: Vec<Value> = events_raw
		.lines()
		.filter(|l| !l.trim().is_empty())
		.map(|l| serde_json::from_str(l).expect("valid event json"))
		.collect();
	assert_eq!(lines.len(), 6);
	for (ev, expected_q) in lines.iter().zip(questions.iter()) {
		assert_eq!(ev["node_id"], "l0-log-odds");
		assert_eq!(ev["kind"]["type"], "side_question_asked");
		assert!(ev["kind"]["variant_id"].is_null());
		assert_eq!(ev["kind"]["question"], *expected_q);
	}

	// Also verify --node works together with --seed (backwards-compatible seeded path).
	let seeded = run_json(
		&data_dir,
		&export_dir,
		&[
			"side-question",
			"--node",
			"l1-three-denoms",
			"--seed",
			"42",
			"--question",
			"Почему знаменатель N_elig?",
			"--json",
		],
	);
	assert_eq!(seeded["node_id"], "l1-three-denoms");
	assert!(seeded["variant_id"].as_str().is_some_and(|s| !s.is_empty()));

	// Friction CLI detects l0-log-odds as triggered (>= 3 signals) while l1-three-denoms (1) is not.
	let friction = run_json(&data_dir, &export_dir, &["friction", "--json"]);
	assert_eq!(friction["session_events_seen"], 7);
	let triggered = friction["triggered_nodes"].as_array().expect("triggered_nodes");
	assert_eq!(triggered.len(), 1);
	assert_eq!(triggered[0]["node_id"], "l0-log-odds");
	assert_eq!(triggered[0]["side_questions"], 6);
	assert_eq!(triggered[0]["seedless_side_questions"], 6);
	assert_eq!(triggered[0]["total_friction_signals"], 6);
	assert_eq!(triggered[0]["triggered"], true);
	assert_eq!(triggered[0]["recent_questions"].as_array().unwrap().len(), 6);
}

#[test]
fn review_unclear_and_good_plus_idempotent_out_of_order_sync_events() {
	let tmp = tempfile::tempdir().expect("tempdir");
	let data_dir = tmp.path().join("learn-data");
	let export_dir = tmp.path().join("learn-export");

	let due = run_json(&data_dir, &export_dir, &["due", "--limit", "3", "--json"]);
	assert_eq!(due["due_total"], 6);
	assert_eq!(due["returned"], 3);
	let card = &due["cards"][0];
	let node_id = card["node_id"].as_str().unwrap().to_owned();
	let cue_id = card["cue_id"].as_str().unwrap().to_owned();
	let initial_due_at = card["schedule"]["due_at_ms"].clone();

	// 1. `--unclear` MUST NOT alter FSRS-6 schedule.
	let unclear = run_json(
		&data_dir,
		&export_dir,
		&["review", &node_id, &cue_id, "--unclear", "--elapsed-ms", "1500", "--device", "g2", "--json"],
	);
	assert_eq!(unclear["mutated"], false);
	assert_eq!(unclear["schedule"]["reps"], 0);
	assert_eq!(unclear["schedule"]["due_at_ms"], initial_due_at);

	// 2. `--rating good` updates FSRS-6 schedule cleanly.
	let good = run_json(
		&data_dir,
		&export_dir,
		&[
			"review",
			&node_id,
			&cue_id,
			"--rating",
			"good",
			"--elapsed-ms",
			"2900",
			"--device",
			"g2",
			"--json",
		],
	);
	assert_eq!(good["mutated"], true);
	assert_eq!(good["schedule"]["reps"], 1);
	assert!(good["schedule"]["stability"].as_f64().unwrap() > 0.0);

	// 3. `sync-events` merges duplicate + out-of-order offline JSONL idempotently!
	let ev_early = ReviewEvent::graded(
		"l1-base-rate",
		"cue-l1-base-rate-1",
		Rating::Good,
		1_760_000_000_000,
		"mobile",
		1900,
	);
	let ev_late = ReviewEvent::graded(
		"l1-base-rate",
		"cue-l1-base-rate-1",
		Rating::Hard,
		1_760_200_000_000,
		"g2",
		2400,
	);
	// First feed `ev_late` + duplicate `ev_late` via file.
	let batch1_path = tmp.path().join("batch1.jsonl");
	let batch1 = format!(
		"{}\n{}\n",
		serde_json::to_string(&ev_late).unwrap(),
		serde_json::to_string(&ev_late).unwrap()
	);
	std::fs::write(&batch1_path, &batch1).unwrap();
	let merge1 = run_json(
		&data_dir,
		&export_dir,
		&["sync-events", batch1_path.to_str().unwrap(), "--json"],
	);
	assert_eq!(merge1["received"], 2);
	assert_eq!(merge1["applied"], 1);
	assert_eq!(merge1["duplicates_ignored"], 1);

	// Next feed out-of-order `ev_early` + duplicate `ev_late` via stdin `-`!
	let batch2 = format!(
		"{}\n{}\n",
		serde_json::to_string(&ev_early).unwrap(),
		serde_json::to_string(&ev_late).unwrap()
	);
	let out2 = run_with_stdin(&data_dir, &export_dir, &["sync-events", "-", "--json"], &batch2);
	assert!(out2.status.success(), "stderr: {}", String::from_utf8_lossy(&out2.stderr));
	let merge2: Value = serde_json::from_slice(&out2.stdout).unwrap();
	assert_eq!(merge2["received"], 2);
	assert_eq!(merge2["applied"], 1);
	assert_eq!(merge2["duplicates_ignored"], 1);
	assert_eq!(merge2["triggered_rebuild"], true);

	// Replaying batch2 a second time is 100% idempotent (0 applied, 2 duplicates).
	let out3 = run_with_stdin(&data_dir, &export_dir, &["sync-events", "-", "--json"], &batch2);
	assert!(out3.status.success());
	let merge3: Value = serde_json::from_slice(&out3.stdout).unwrap();
	assert_eq!(merge3["applied"], 0);
	assert_eq!(merge3["duplicates_ignored"], 2);
}

#[test]
fn plan_activate_export_canvas_lab_print_only_backup_and_doctor() {
	let tmp = tempfile::tempdir().expect("tempdir");
	let data_dir = tmp.path().join("learn-data");
	let export_dir = tmp.path().join("learn-export");

	// Plan (full & level-filtered).
	let plan = run_json(&data_dir, &export_dir, &["plan", "--json"]);
	assert_eq!(plan["total_nodes"], 27);
	assert_eq!(plan["levels"].as_array().unwrap().len(), 9);
	let plan_l1 = run_json(&data_dir, &export_dir, &["plan", "--level", "1", "--json"]);
	assert_eq!(plan_l1["levels"].as_array().unwrap().len(), 1);
	assert_eq!(plan_l1["levels"][0]["level"], 1);

	// Activate single node and whole level.
	let act_node = run_json(
		&data_dir,
		&export_dir,
		&["activate", "--node", "l0-log-odds", "--device", "cli", "--json"],
	);
	assert_eq!(act_node["schedule"]["activation"], "due");
	let act_lvl = run_json(
		&data_dir,
		&export_dir,
		&["activate", "--level", "2", "--device", "cli", "--json"],
	);
	assert_eq!(act_lvl["activated"].as_array().unwrap().len(), 3);

	// Export `.terncanvas` and validate schema!
	let exported = run_json(&data_dir, &export_dir, &["export-canvas", "--json"]);
	let canvas_path = exported["path"].as_str().expect("export-canvas .path");
	assert_eq!(exported["output_path"], exported["path"]);
	assert_eq!(exported["format"], "tern-canvas");
	assert_eq!(exported["version"], 1);
	assert_eq!(exported["node_count"], 27);
	let canvas_raw = std::fs::read_to_string(canvas_path).expect("read .terncanvas");
	let canvas_doc: Value = serde_json::from_str(&canvas_raw).expect("valid .terncanvas JSON");
	validate_terncanvas_value(&canvas_doc).expect(".terncanvas passes strict validation");

	// Export `.stx` snapshot too.
	let stx_path = tmp.path().join("map.stx");
	let stx_out = run_json(
		&data_dir,
		&export_dir,
		&["export-canvas", "--format", "stx", "--out", stx_path.to_str().unwrap(), "--json"],
	);
	assert_eq!(stx_out["format"], "stx");
	let stx_doc: Value =
		serde_json::from_str(&std::fs::read_to_string(&stx_path).unwrap()).unwrap();
	assert_eq!(stx_doc["stencil"], 3);
	assert_eq!(stx_doc["snapshot"]["format"], 2);

	// `lab-run --print-only` prints script cleanly without touching host python.
	let lab = run_json(
		&data_dir,
		&export_dir,
		&["lab-run", "l1-three-denoms", "--print-only", "--json"],
	);
	assert_eq!(lab["print_only"], true);
	assert!(lab["python_lab"].as_str().unwrap().contains("def ") || lab["python_lab"].as_str().unwrap().contains("print"));

	// `backup` creates VACUUM INTO sqlite + manifest.json + JSONL checksums.
	let backup = run_json(&data_dir, &export_dir, &["backup", "--json"]);
	assert_eq!(backup["format"], "tern-learn-backup");
	let snap_dir = Path::new(backup["snapshot_dir"].as_str().unwrap());
	assert!(snap_dir.join("fsrs.sqlite").is_file());
	assert!(snap_dir.join("manifest.json").is_file());
	assert!(snap_dir.join("reviews/events.jsonl").is_file());

	// `doctor` and `doctor --rebuild` both succeed cleanly.
	let doc1 = run_json(&data_dir, &export_dir, &["doctor", "--json"]);
	assert_eq!(doc1["healthy"], true);
	assert_eq!(doc1["sqlite_integrity"], "ok");
	assert_eq!(doc1["all_cues_g2_valid"], true);

	let doc2 = run_json(&data_dir, &export_dir, &["doctor", "--rebuild", "--json"]);
	assert_eq!(doc2["rebuilt"], true);
	assert_eq!(doc2["healthy"], true);
	assert_eq!(doc2["sqlite_integrity"], "ok");
}
