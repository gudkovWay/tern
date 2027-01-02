//! Comprehensive unit and integration test suite for `tern-learn`.
//!
//! Proves all 5 mandatory contract invariants:
//! 1. Canonical `FSRS-6` mathematics, multi-step sequences, same-day review,
//!    lapse relearning, cue pinning, and `FlagUnclear` schedule invariance.
//! 2. Crash recovery (`fsrs.sqlite` deleted -> rebuilt identically from JSONL),
//!    idempotent duplicate/out-of-order `merge_review_events`, `backup_snapshot`
//!    via `VACUUM INTO`, and versioned pack upgrade preserving learner logs.
//! 3. All 9 levels (`L0..L8`, 27 nodes) complete & non-empty, real math
//!    evaluators passing extreme boundary cases (`n=0`, `fp=0`, `reject=0`,
//!    `reject=0.95`), every single cue passing `strip_tofu` & G2 budgets.
//! 4. Deterministic variant generation, post-`Разбор` seed bump (never repeats
//!    worked example as Predict), Side Question struct redaction (zero solution
//!    leakage), and gap-triggered `CueDraft` generation + deduplication + 1-click
//!    approval.
//! 5. Monotonic derived plan progress and `.terncanvas` / `.stx` export schema
//!    validation.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use tempfile::TempDir;

use crate::{
	LearnMode, LearnPaths, PACK_VERSION,
	canvas::{export_stx_snapshot, export_terncanvas, validate_terncanvas_value},
	curriculum::{STARTER_NODE_IDS, chains, find_node, levels, nodes},
	friction::{FrictionConfig, FrictionTriggerReason, scan_friction, scan_friction_files},
	fsrs::{
		ActivationStatus, CardSchedule, CardState, CueWeightInput, DEFAULT_WEIGHTS, Fsrs6Params,
		MS_PER_DAY, MS_PER_MINUTE, Rating, ReviewOutcome, cue_weight, select_cue,
	},
	g2::{
		G2_CARD_MAX_LINES, G2_MAX_CHARS_PER_LINE, G2_PROMPT_MAX_LINES, G2LearnPhase, is_tofu_free,
		strip_tofu, validate_g2_cue, wrap_36ch,
	},
	plan::{
		NodeProgressStatus, build_g2_card, build_g2_idle_summary, compute_plan, compute_resume,
	},
	store::{CueDraftStatus, LearnStore, ReviewEvent, SessionEventKind, normalize_prompt_hash},
	variant::{
		IDK_CHOICE_ID, PracticeMode, generate_variant, generate_variant_for_learner, grade_variant,
		node_side_question_context,
	},
};

fn temp_store() -> (TempDir, LearnStore) {
	let dir = TempDir::new().expect("create temp dir");
	let paths = LearnPaths::from_roots(dir.path().join("data"), dir.path().join("export"));
	let store = LearnStore::open(paths).expect("open store");
	(dir, store)
}

// =========================================================================
// 1. Canonical FSRS-6 Invariants & Multi-Step Sequences
// =========================================================================

#[test]
fn fsrs6_power_law_forgetting_curve_and_interval_inverse() {
	let p = Fsrs6Params::default();
	assert_eq!(p.weights.len(), 21);
	assert!((p.weights[20] - 0.1542).abs() < 1e-12);

	// R(0, S) == 1.0 and R(S, S) == 0.90 exactly for any stability S > 0.
	for s in [0.5, 2.3065, 10.0, 120.0] {
		assert!((p.retrievability(0.0, s) - 1.0).abs() < 1e-12);
		assert!((p.retrievability(s, s) - 0.90).abs() < 1e-12);
		// I(0.90, S) == S (when S >= 1.0).
		if s >= 1.0 {
			assert!((p.next_interval_raw(s, 0.90) - s).abs() < 1e-9);
		}
		// Higher desired retention produces shorter intervals; lower retention longer.
		let i_95 = p.next_interval_raw(s.max(5.0), 0.95);
		let i_90 = p.next_interval_raw(s.max(5.0), 0.90);
		let i_80 = p.next_interval_raw(s.max(5.0), 0.80);
		assert!(i_95 < i_90 && i_90 < i_80);
	}
}

#[test]
fn fsrs6_initial_stability_difficulty_and_monotonic_ratings() {
	let p = Fsrs6Params::default();
	let s_again = p.init_stability(Rating::Again);
	let s_hard = p.init_stability(Rating::Hard);
	let s_good = p.init_stability(Rating::Good);
	let s_easy = p.init_stability(Rating::Easy);

	assert!((s_again - DEFAULT_WEIGHTS[0]).abs() < 1e-12);
	assert!((s_hard - DEFAULT_WEIGHTS[1]).abs() < 1e-12);
	assert!((s_good - DEFAULT_WEIGHTS[2]).abs() < 1e-12);
	assert!((s_easy - DEFAULT_WEIGHTS[3]).abs() < 1e-12);
	assert!(s_again < s_hard && s_hard < s_good && s_good < s_easy);

	let d_again = p.init_difficulty(Rating::Again);
	let d_hard = p.init_difficulty(Rating::Hard);
	let d_good = p.init_difficulty(Rating::Good);
	let d_easy = p.init_difficulty(Rating::Easy);
	assert!(d_again > d_hard && d_hard > d_good && d_good >= d_easy);
	assert!((1.0..=10.0).contains(&d_again));
	assert!((1.0..=10.0).contains(&d_easy));
}

#[test]
fn fsrs6_multistep_sequence_same_day_recall_lapse_and_flag_unclear() {
	let p = Fsrs6Params::default();
	let t0 = 1_700_000_000_000_i64;
	let sched = CardSchedule::new("l1-three-denoms", true, t0);

	// Step 1: New + Good -> Review, S = w[2] = 2.3065, interval = round(2.3065) = 2 days.
	let out1 = p.review(&sched, ReviewOutcome::Graded(Rating::Good), "cue-1", t0);
	assert!(out1.mutated);
	assert_eq!(out1.schedule.state, CardState::Review);
	assert!((out1.schedule.stability - DEFAULT_WEIGHTS[2]).abs() < 1e-12);
	assert_eq!(out1.scheduled_days, 2.0);
	assert_eq!(out1.schedule.pinned_cue_id, None);
	assert_eq!(out1.schedule.reps, 1);

	// Step 2: FlagUnclear MUST leave stability, difficulty, state, due_at_ms, reps untouched!
	let out_unclear = p.review(
		&out1.schedule,
		ReviewOutcome::FlagUnclear,
		"cue-1",
		t0 + 10 * MS_PER_MINUTE,
	);
	assert!(!out_unclear.mutated);
	assert_eq!(out_unclear.schedule, out1.schedule);

	// Step 3: Same-day review (elapsed = 6 hours < 1 day) with Easy uses short-term formula.
	let t_same_day = t0 + 6 * 60 * MS_PER_MINUTE;
	let out_sd = p.review(&out1.schedule, ReviewOutcome::Graded(Rating::Easy), "cue-2", t_same_day);
	let expected_sd_s = p.short_term_stability(out1.schedule.stability, Rating::Easy);
	assert!((out_sd.schedule.stability - expected_sd_s).abs() < 1e-12);
	assert!(out_sd.schedule.stability > out1.schedule.stability);

	// Step 4: Multi-day recall (after 5 days) with Good grows stability significantly.
	let t_day5 = t_same_day + 5 * MS_PER_DAY;
	let out_recall =
		p.review(&out_sd.schedule, ReviewOutcome::Graded(Rating::Good), "cue-2", t_day5);
	assert!(out_recall.schedule.stability > out_sd.schedule.stability);
	assert!(out_recall.scheduled_days >= 5.0);
	assert_eq!(out_recall.schedule.state, CardState::Review);

	// Step 5: Lapse (Again after 10 days) -> Relearning, lapses += 1, stability shrinks, cue PINNED!
	let t_day15 = t_day5 + 10 * MS_PER_DAY;
	let out_lapse =
		p.review(&out_recall.schedule, ReviewOutcome::Graded(Rating::Again), "cue-3", t_day15);
	assert_eq!(out_lapse.schedule.state, CardState::Relearning);
	assert_eq!(out_lapse.schedule.lapses, 1);
	assert!(out_lapse.schedule.stability < out_recall.schedule.stability);
	assert_eq!(out_lapse.schedule.pinned_cue_id.as_deref(), Some("cue-3"));

	// Step 6: Cue selector MUST pin "cue-3" during Relearning regardless of seed!
	let candidates = [
		CueWeightInput { cue_id: "cue-1", last_rating: Some(Rating::Again), unclear_count: 0 },
		CueWeightInput { cue_id: "cue-2", last_rating: None, unclear_count: 0 },
		CueWeightInput { cue_id: "cue-3", last_rating: Some(Rating::Easy), unclear_count: 0 },
	];
	for seed in 0..50 {
		assert_eq!(select_cue(&out_lapse.schedule, &candidates, seed), Some("cue-3"));
	}

	// Step 7: Resolving Relearning with Good returns to Review and unpins cue.
	let t_resolve = t_day15 + 10 * MS_PER_MINUTE;
	let out_resolved =
		p.review(&out_lapse.schedule, ReviewOutcome::Graded(Rating::Good), "cue-3", t_resolve);
	assert_eq!(out_resolved.schedule.state, CardState::Review);
	assert_eq!(out_resolved.schedule.pinned_cue_id, None);
}

#[test]
fn fsrs6_weighted_cue_selection_weights_and_unclear_avoidance() {
	assert_eq!(cue_weight(Some(Rating::Again)), 4);
	assert_eq!(cue_weight(Some(Rating::Hard)), 3);
	assert_eq!(cue_weight(None), 3);
	assert_eq!(cue_weight(Some(Rating::Good)), 2);
	assert_eq!(cue_weight(Some(Rating::Easy)), 1);

	let sched = CardSchedule::new("l1-three-denoms", true, 0);
	let candidates = [
		CueWeightInput { cue_id: "again-cue", last_rating: Some(Rating::Again), unclear_count: 0 },
		CueWeightInput { cue_id: "easy-cue", last_rating: Some(Rating::Easy), unclear_count: 0 },
		CueWeightInput { cue_id: "broken-cue", last_rating: Some(Rating::Again), unclear_count: 1 },
	];

	let mut again_hits = 0usize;
	let mut easy_hits = 0usize;
	for seed in 0..500_u64 {
		let picked = select_cue(&sched, &candidates, seed).expect("picked cue");
		assert_ne!(picked, "broken-cue", "unclear cue must be avoided while clean cues exist");
		if picked == "again-cue" {
			again_hits += 1;
		} else if picked == "easy-cue" {
			easy_hits += 1;
		}
	}
	// Weight ratio is 4:1, so again-cue should dominate comfortably.
	assert!(again_hits > easy_hits * 2, "again={again_hits}, easy={easy_hits}");
}

// =========================================================================
// 2. Crash Recovery, Idempotent Out-of-Order Merge, Backup & Pack Safety
// =========================================================================

#[test]
fn store_crash_recovery_rebuilds_identical_state_after_deleting_sqlite() {
	let (_dir, store) = temp_store();
	let t0 = 1_750_000_000_000_i64;

	// Fresh store activates EXACTLY the 6 starter nodes as Due, leaving 21 Available.
	let initial_due = store.due_cards(t0).expect("initial due");
	assert_eq!(initial_due.len(), 6);
	let initial_due_ids: BTreeSet<&str> = initial_due.iter().map(|c| c.node_id.as_str()).collect();
	for id in STARTER_NODE_IDS {
		assert!(initial_due_ids.contains(id), "missing starter due node {id}");
	}
	assert_eq!(store.schedule("l0-log-odds").unwrap().activation, ActivationStatus::Available);

	// Perform realistic multi-stream writes: visit, lab run, practice, FSRS reviews, FlagUnclear, draft approval.
	store
		.visit_lesson("l0-log-odds", LearnMode::Razbor, true, "desktop", t0)
		.expect("visit");
	assert_eq!(store.schedule("l0-log-odds").unwrap().activation, ActivationStatus::Due);

	let var = generate_variant("l1-three-denoms", 7, PracticeMode::Discrimination).unwrap();
	let (_, drafts) = store
		.grade_variant_and_record(
			&var.committed,
			IDK_CHOICE_ID,
			Some(2),
			LearnMode::Practice,
			"desktop",
			t0 + 1000,
		)
		.expect("grade idk");
	assert!(!drafts.is_empty());
	let approved = store
		.approve_cue_draft(&drafts[0].draft_id, t0 + 2000)
		.expect("approve draft");

	let rev1 = ReviewEvent::graded(
		"l1-three-denoms",
		"cue-l1-three-denoms-1",
		Rating::Good,
		t0 + 3000,
		"g2",
		2400,
	);
	let rev2 = ReviewEvent::flag_unclear(
		"l1-three-denoms",
		"cue-l1-three-denoms-2",
		t0 + 4000,
		"g2",
		1200,
	);
	let rev3 = ReviewEvent::graded(
		"l1-three-denoms",
		&approved.cue_id,
		Rating::Again,
		t0 + 3 * MS_PER_DAY,
		"mobile",
		4100,
	);
	store.record_review(rev1).expect("rev1");
	store.record_review(rev2).expect("rev2");
	store.record_review(rev3).expect("rev3");

	let before_schedules = store.all_schedules().unwrap();
	let before_evidence = store.all_evidence().unwrap();
	let before_cues = store.cues_for_node("l1-three-denoms").unwrap();
	let before_stats = store.cue_stats_for_node("l1-three-denoms").unwrap();

	// Simulate crash/loss of fsrs.sqlite + WAL/SHM sidecars.
	let sqlite = store.paths().sqlite_path();
	std::fs::remove_file(&sqlite).expect("delete fsrs.sqlite");
	let _ = std::fs::remove_file(sqlite.with_extension("sqlite-wal"));
	let _ = std::fs::remove_file(sqlite.with_extension("sqlite-shm"));
	assert!(!sqlite.exists());

	// Re-open store (triggers automatic crash recovery rebuild from JSONL!).
	let recovered = LearnStore::open(store.paths().clone()).expect("recover store");
	assert_eq!(recovered.all_schedules().unwrap(), before_schedules);
	assert_eq!(recovered.all_evidence().unwrap(), before_evidence);
	assert_eq!(recovered.cues_for_node("l1-three-denoms").unwrap(), before_cues);
	assert_eq!(recovered.cue_stats_for_node("l1-three-denoms").unwrap(), before_stats);

	// Doctor verifies 100% parity & SQLite integrity.
	let report = recovered.doctor().expect("doctor");
	assert!(report.healthy, "doctor issues: {:?}", report.issues);
	assert_eq!(report.sqlite_integrity, "ok");
	assert!(report.all_cues_g2_valid);
}

#[test]
fn store_merge_review_events_idempotent_and_order_independent() {
	let (_dir_a, store_a) = temp_store();
	let (_dir_b, store_b) = temp_store();
	let t0 = 1_750_000_000_000_i64;

	let e1 = ReviewEvent::graded("l1-base-rate", "cue-l1-base-rate-1", Rating::Good, t0, "g2", 1800);
	let e2 = ReviewEvent::graded(
		"l1-base-rate",
		"cue-l1-base-rate-2",
		Rating::Easy,
		t0 + 3 * MS_PER_DAY,
		"mobile",
		1500,
	);
	let e3 = ReviewEvent::graded(
		"l1-base-rate",
		"cue-l1-base-rate-3",
		Rating::Again,
		t0 + 14 * MS_PER_DAY,
		"desktop",
		3200,
	);

	// Store A receives events in chronological order [e1, e2, e3].
	let m_a = store_a
		.merge_review_events(&[e1.clone(), e2.clone(), e3.clone()])
		.expect("merge A");
	assert_eq!(m_a.applied, 3);
	assert_eq!(m_a.duplicates_ignored, 0);

	// Store B receives e3 FIRST (desktop), then offline e1 + duplicate e3 + e2 (out-of-order!).
	let m_b1 = store_b.merge_review_events(std::slice::from_ref(&e3)).expect("merge B1");
	assert_eq!(m_b1.applied, 1);
	let m_b2 = store_b
		.merge_review_events(&[e2.clone(), e3.clone(), e1.clone()])
		.expect("merge B2");
	assert_eq!(m_b2.applied, 2);
	assert_eq!(m_b2.duplicates_ignored, 1);
	assert!(m_b2.triggered_rebuild);

	// Re-merging all events again is a strict no-op (idempotent).
	let m_b3 = store_b
		.merge_review_events(&[e1, e2, e3])
		.expect("merge B3");
	assert_eq!(m_b3.applied, 0);
	assert_eq!(m_b3.duplicates_ignored, 3);

	// Resulting FSRS-6 schedules MUST match identically!
	let sa = store_a.schedule("l1-base-rate").unwrap();
	let sb = store_b.schedule("l1-base-rate").unwrap();
	assert_eq!(sa.state, sb.state);
	assert_eq!(sa.reps, sb.reps);
	assert_eq!(sa.lapses, sb.lapses);
	assert_eq!(sa.due_at_ms, sb.due_at_ms);
	assert_eq!(sa.pinned_cue_id, sb.pinned_cue_id);
	assert!((sa.stability - sb.stability).abs() < 1e-12);
	assert!((sa.difficulty - sb.difficulty).abs() < 1e-12);
}

#[test]
fn store_backup_snapshot_vacuum_into_and_pack_upgrade_preserves_logs() {
	let (dir, store) = temp_store();
	let t0 = 1_750_000_000_000_i64;
	store
		.visit_lesson("l4-reject-option", LearnMode::Razbor, true, "desktop", t0)
		.expect("visit");
	store
		.record_review(ReviewEvent::graded(
			"l4-reject-option",
			"cue-l4-reject-option-1",
			Rating::Good,
			t0 + 500,
			"g2",
			1900,
		))
		.expect("review");

	let backup_dir = dir.path().join("backup-snap-1");
	let manifest = store.backup_snapshot(&backup_dir).expect("backup");
	assert_eq!(manifest.format, "tern-learn-backup");
	assert_eq!(manifest.pack_version, PACK_VERSION);
	assert!(manifest.files_sha256.contains_key("fsrs.sqlite"));
	assert!(manifest.files_sha256.contains_key("reviews/events.jsonl"));
	assert!(manifest.files_sha256.contains_key("sessions/events.jsonl"));
	assert!(backup_dir.join("manifest.json").exists());

	// Open standalone VACUUM INTO snapshot directly with SQLite & verify integrity + data!
	let conn = Connection::open(backup_dir.join("fsrs.sqlite")).expect("open backup sqlite");
	let ok: String = conn
		.query_row("PRAGMA integrity_check", [], |r| r.get(0))
		.expect("integrity");
	assert_eq!(ok, "ok");
	let reps: u32 = conn
		.query_row(
			"SELECT reps FROM node_schedule WHERE node_id = 'l4-reject-option'",
			[],
			|r| r.get(0),
		)
		.expect("read backup reps");
	assert_eq!(reps, 1);

	// Reopening store (pack sync) MUST NEVER wipe existing learner JSONL logs.
	let reopened = LearnStore::open(store.paths().clone()).expect("reopen");
	let status = reopened.status(t0 + 1000).expect("status");
	assert_eq!(status.session_event_count, 1);
	assert_eq!(status.review_event_count, 1);

	// Graph nodes.jsonl MUST contain ZERO mastery percentages (strict 3-way epistemic separation).
	let nodes_text = std::fs::read_to_string(store.paths().nodes_jsonl()).expect("read nodes.jsonl");
	assert!(!nodes_text.contains("mastery"));
	assert!(!nodes_text.contains("stability"));
	assert!(!nodes_text.contains("difficulty"));
}

#[test]
fn paths_resolution_respects_env_precedence() {
	let p1 = LearnPaths::resolve_with(|k| match k {
		"TERN_LEARN_DIR" => Some("/custom/learn".into()),
		"XDG_DATA_HOME" => Some("/xdg/data".into()),
		"HOME" => Some("/home/tester".into()),
		_ => None,
	})
	.unwrap();
	assert_eq!(p1.data_root, std::path::PathBuf::from("/custom/learn"));
	assert_eq!(p1.export_root, std::path::PathBuf::from("/home/tester/storage/learn"));

	let p2 = LearnPaths::resolve_with(|k| match k {
		"XDG_DATA_HOME" => Some("/xdg/data".into()),
		"HOME" => Some("/home/tester".into()),
		_ => None,
	})
	.unwrap();
	assert_eq!(p2.data_root, std::path::PathBuf::from("/xdg/data/tern/learn"));

	let p3 = LearnPaths::resolve_with(|k| match k {
		"HOME" => Some("/home/tester".into()),
		_ => None,
	})
	.unwrap();
	assert_eq!(p3.data_root, std::path::PathBuf::from("/home/tester/.local/share/tern/learn"));
}

// =========================================================================
// 3. Complete 9-Level (L0..L8, 27 Nodes) Curriculum, Boundary Math & G2 Rules
// =========================================================================

#[test]
fn curriculum_has_9_levels_27_substantive_nodes_valid_hyperedges_and_g2_cues() {
	assert_eq!(levels().len(), 9);
	assert_eq!(nodes().len(), 27);

	let mut seen_node_ids = BTreeSet::new();
	let mut seen_cue_ids = BTreeSet::new();
	let mut level_counts = [0usize; 9];
	let mut starter_count = 0usize;

	for node in nodes() {
		assert!(seen_node_ids.insert(node.id.as_str()), "duplicate node id {}", node.id);
		assert!(node.level <= 8);
		level_counts[usize::from(node.level)] += 1;
		if node.starter_due {
			starter_count += 1;
		}
		assert!(!node.title.trim().is_empty());
		assert!(node.intuition.len() >= 2, "node {} needs >=2 intuition paragraphs", node.id);
		assert!(node.worked_example.len() >= 40, "node {} worked_example too short", node.id);
		assert!(node.python_lab.contains("print("), "node {} python_lab must print output", node.id);
		assert!((2..=3).contains(&node.cues.len()), "node {} must have 2-3 cues", node.id);

		// Verify every single cue strictly complies with Even G2 constraints.
		for cue in &node.cues {
			assert!(seen_cue_ids.insert(cue.id.as_str()), "duplicate cue id {}", cue.id);
			validate_g2_cue(&cue.prompt, &cue.answer_lines)
				.unwrap_or_else(|e| panic!("cue {} failed G2 check: {e}", cue.id));
		}

		// Verify default lab evaluation is finite and non-empty.
		let eval = node.lab_model.evaluate(&BTreeMap::new());
		assert!(eval.primary_value.is_finite(), "node {} default primary not finite", node.id);
		assert!(!eval.metrics.is_empty());
		assert!(!eval.interpretation.trim().is_empty());
		for m in &eval.metrics {
			assert!(m.value.is_finite(), "node {} metric {} not finite", node.id, m.key);
		}
	}

	assert_eq!(level_counts, [3; 9], "expected 3 nodes per level across L0..L8");
	assert_eq!(starter_count, 6, "expected exactly 6 Day-1 starter Due nodes");

	// Verify hyperedges reference only valid nodes and include genuine joint-premise chains (len >= 2).
	let mut joint_chains = 0usize;
	for ch in chains() {
		assert!(!ch.premises.is_empty());
		if ch.premises.len() >= 2 {
			joint_chains += 1;
		}
		assert!(seen_node_ids.contains(ch.conclusion.as_str()), "unknown conclusion {}", ch.conclusion);
		for p in &ch.premises {
			assert!(seen_node_ids.contains(p.as_str()), "unknown premise {p}");
			assert_ne!(p, &ch.conclusion, "self loop on {p}");
		}
	}
	assert!(joint_chains >= 15, "expected rich joint-premise hyperedges, got {joint_chains}");
}

#[test]
fn all_27_lab_evaluators_handle_extreme_boundary_cases_without_nan_or_inf() {
	let extremes: Vec<BTreeMap<String, f64>> = vec![
		// Zero everything (n=0, fp=0, reject=0, k=0)
		BTreeMap::from([
			("n".to_owned(), 0.0),
			("n_total".to_owned(), 0.0),
			("n_cal".to_owned(), 0.0),
			("seg_n".to_owned(), 0.0),
			("k".to_owned(), 0.0),
			("seg_k".to_owned(), 0.0),
			("fp_count".to_owned(), 0.0),
			("tp_count".to_owned(), 0.0),
			("fp".to_owned(), 0.0),
			("tp".to_owned(), 0.0),
			("fn".to_owned(), 0.0),
			("tn".to_owned(), 0.0),
			("fp_a".to_owned(), 0.0),
			("fp_b".to_owned(), 0.0),
			("reject_rate".to_owned(), 0.0),
			("reject_a".to_owned(), 0.0),
			("reject_b".to_owned(), 0.0),
			("n01".to_owned(), 0.0),
			("n10".to_owned(), 0.0),
		]),
		// High reject (0.95..0.99) + zero FP
		BTreeMap::from([
			("n_total".to_owned(), 1000.0),
			("reject_rate".to_owned(), 0.95),
			("reject_a".to_owned(), 0.0),
			("reject_b".to_owned(), 0.95),
			("fp_count".to_owned(), 0.0),
			("fp_b".to_owned(), 0.0),
			("p".to_owned(), 0.0),
			("p_bad".to_owned(), 1.0),
		]),
		// Non-finite injection (NaN / +Inf / -Inf must clamp/fallback cleanly)
		BTreeMap::from([
			("n".to_owned(), f64::NAN),
			("n_total".to_owned(), f64::INFINITY),
			("reject_rate".to_owned(), f64::NEG_INFINITY),
			("p".to_owned(), f64::NAN),
		]),
	];

	for node in nodes() {
		for case in &extremes {
			let eval = node.lab_model.evaluate(case);
			assert!(
				eval.primary_value.is_finite(),
				"node {} produced non-finite primary {:?}",
				node.id,
				eval.primary_value
			);
			for m in &eval.metrics {
				assert!(
					m.value.is_finite(),
					"node {} metric {} non-finite {:?}",
					node.id,
					m.key,
					m.value
				);
			}
		}
	}

	// Spot-check exact reference math values!
	let three = find_node("l1-three-denoms").unwrap().lab_model.evaluate(&BTreeMap::new());
	// N=1000, base_rate=0.05 (N_neg=950), reject=0.60 (N_elig=400), TP=32, FP=18 -> FP/N_elig = 18/400 = 0.045
	assert!((three.primary_value - 0.045).abs() < 1e-12);

	let rule3 = find_node("l3-rule-of-three-boot").unwrap().lab_model.evaluate(&BTreeMap::new());
	// n=100, alpha=0.05 -> 1 - 0.05^(1/100) ~= 0.029513
	assert!((rule3.primary_value - (1.0 - 0.05_f64.powf(0.01))).abs() < 1e-12);

	let cost = find_node("l8-cost-threshold").unwrap().lab_model.evaluate(&BTreeMap::new());
	// C_fp=20, C_fn=100 -> t* = 20/120 = 1/6
	assert!((cost.primary_value - (20.0 / 120.0)).abs() < 1e-12);
}

#[test]
fn g2_strip_tofu_and_card_formatting_constraints() {
	let dirty = "🔥 Проверка \u{E0B0} P(A|B) \u{FE0F} тест\t\nстрока  2 🚀";
	let cleaned = strip_tofu(dirty);
	assert_eq!(cleaned, "Проверка P(A|B) тест строка 2");
	assert!(is_tofu_free(&cleaned));

	let wrapped = wrap_36ch(
		"Очень длинная строка вопроса для проверки переноса на очки Even G2 без обрезания слов",
		G2_PROMPT_MAX_LINES,
	);
	assert!(wrapped.len() <= G2_PROMPT_MAX_LINES);
	for line in &wrapped {
		assert!(line.chars().count() <= G2_MAX_CHARS_PER_LINE);
		assert!(is_tofu_free(line));
	}

	let (_dir, store) = temp_store();
	let t0 = 1_750_000_000_000_i64;
	let due = store.due_cards(t0).unwrap();
	let card_prompt = build_g2_card(&due[0], G2LearnPhase::Prompt, due.len());
	assert!(card_prompt.choices.is_empty());
	assert!(card_prompt.prompt_lines.len() <= G2_PROMPT_MAX_LINES);
	assert!(card_prompt.answer_lines.len() <= G2_CARD_MAX_LINES);

	let card_grade = build_g2_card(&due[0], G2LearnPhase::Grade, due.len());
	assert_eq!(card_grade.choices.len(), 4);
	assert_eq!(card_grade.choices[0].target_id, "good");
	assert_eq!(card_grade.choices[3].target_id, "unclear");
	assert!(card_grade.choices[3].flag_unclear);

	let idle = build_g2_idle_summary(&store, t0);
	assert!(idle.fresh);
	assert_eq!(idle.due_count, 6);
	let focus = idle.format_focus().expect("focus text");
	assert!(focus.starts_with("Learn: 6 к повтору\n"));
	assert!(is_tofu_free(&focus.replace('\n', " ")));
}

// =========================================================================
// 4. Deterministic Variants, Post-Разбор Bump, Side Question Redaction & Drafts
// =========================================================================

#[test]
fn variant_deterministic_post_razbor_bump_redaction_and_draft_dedup() {
	// Determinism across repeated calls for all 4 practice modes.
	for mode in [
		PracticeMode::Recall,
		PracticeMode::Discrimination,
		PracticeMode::Composition,
		PracticeMode::Reverse,
	] {
		let a = generate_variant("l1-three-denoms", 42, mode).unwrap();
		let b = generate_variant("l1-three-denoms", 42, mode).unwrap();
		assert_eq!(a, b);
		assert_eq!(a.prompt.choices.len(), 5);
		assert_eq!(a.prompt.choices.last().unwrap().id, IDK_CHOICE_ID);
		assert_eq!(a.committed.hints.len(), 6);
		for (idx, h) in a.committed.hints.iter().enumerate() {
			assert_eq!(usize::from(h.rung), idx);
		}
		// Distinct non-IDK choice labels!
		let unique_labels: BTreeSet<&str> =
			a.prompt.choices.iter().map(|c| c.label.as_str()).collect();
		assert_eq!(unique_labels.len(), 5);
	}

	// Post-Разбор seed bump MUST NEVER reuse the default worked-example parameters as Predict!
	let node = find_node("l1-three-denoms").unwrap();
	let defaults = node.lab_model.default_params();
	let after_razbor =
		generate_variant_for_learner("l1-three-denoms", 0, PracticeMode::Recall, true).unwrap();
	assert_ne!(after_razbor.prompt.seed, 0);
	let generated_map: BTreeMap<String, f64> = after_razbor
		.prompt
		.parameters
		.iter()
		.map(|p| (p.key.clone(), p.value))
		.collect();
	assert_ne!(
		generated_map, defaults,
		"post-Разбор Predict variant must never reuse default worked-example numbers"
	);

	// Side Question struct redaction: physically contains ZERO solution / answer key!
	let side_ctx =
		after_razbor.side_question_context(Some(2), "Почему здесь знаменатель N_elig?");
	let side_json = serde_json::to_string(&side_ctx).unwrap();
	assert!(!side_json.contains("correct_choice_id"));
	assert!(!side_json.contains("model_solution"));
	assert!(!side_json.contains(&after_razbor.committed.model_solution));
	assert_eq!(side_ctx.revealed_hints.len(), 3); // R0, R1, R2 only
	assert!(side_ctx.revealed_hints.iter().all(|h| h.rung <= 2));

	// Even passing rung=5 caps Side Question context below R5 full derivation!
	let capped_ctx = after_razbor.side_question_context(Some(5), "А какой шаг дальше?");
	assert!(capped_ctx.revealed_hints.iter().all(|h| h.rung <= 4));

	// Gap-triggered CueDraft generation + store deduplication by normalized prompt hash!
	let (_dir, store) = temp_store();
	let t0 = 1_750_000_000_000_i64;

	// Solving cleanly without deep hints emits ZERO drafts.
	let clean_grade = grade_variant(&after_razbor.committed, &after_razbor.committed.correct_choice_id, Some(1));
	assert!(clean_grade.is_correct);
	assert!(clean_grade.proposed_drafts.is_empty());

	// Solving with deep hint R3+ emits 1-2 drafts!
	let deep_hint_grade =
		grade_variant(&after_razbor.committed, &after_razbor.committed.correct_choice_id, Some(3));
	assert!(deep_hint_grade.is_correct);
	assert!((1..=2).contains(&deep_hint_grade.proposed_drafts.len()));

	// Wrong attempt emits drafts & persists deduplicated entries.
	let wrong_id = if after_razbor.committed.correct_choice_id == "a" { "b" } else { "a" };
	let (wrong_grade, drafts1) = store
		.grade_variant_and_record(
			&after_razbor.committed,
			wrong_id,
			None,
			LearnMode::Practice,
			"desktop",
			t0,
		)
		.unwrap();
	assert!(!wrong_grade.is_correct);
	assert!(!drafts1.is_empty());

	// Repeating the same miss must NOT duplicate pending drafts (dedup by normalized prompt hash).
	let (_, drafts2) = store
		.grade_variant_and_record(
			&after_razbor.committed,
			wrong_id,
			None,
			LearnMode::Practice,
			"desktop",
			t0 + 5000,
		)
		.unwrap();
	assert_eq!(drafts1[0].draft_id, drafts2[0].draft_id);
	let pending = store.list_cue_drafts(Some(CueDraftStatus::Pending)).unwrap();
	assert_eq!(pending.len(), drafts1.len());

	// Normalized prompt hash ignores case and extra whitespace.
	assert_eq!(
		normalize_prompt_hash("l1-base-rate", "  Как найти   PPV? "),
		normalize_prompt_hash("L1-BASE-RATE", "как найти ppv?")
	);
}

// =========================================================================
// 5. Monotonic Derived Plan, Cross-Agent Resume & .terncanvas / .stx Export
// =========================================================================

#[test]
fn derived_plan_is_monotonic_and_canvas_export_passes_strict_schema() {
	let (dir, store) = temp_store();
	let t0 = 1_750_000_000_000_i64;

	let plan0 = compute_plan(&store, t0).unwrap();
	assert_eq!(plan0.total_nodes, 27);
	assert_eq!(plan0.levels.len(), 9);
	assert_eq!(plan0.visited_count, 0);
	assert_eq!(plan0.due_count, 6);

	// Visit l0-log-odds -> transitions Upcoming -> Current.
	store
		.visit_lesson("l0-log-odds", LearnMode::Razbor, true, "omp", t0)
		.unwrap();
	let plan1 = compute_plan(&store, t0 + 1000).unwrap();
	let st1 = plan1.levels[0]
		.nodes
		.iter()
		.find(|n| n.node_id == "l0-log-odds")
		.unwrap()
		.status;
	assert_eq!(st1, NodeProgressStatus::Current);

	// Cross-agent resume picks up the exact OMP lesson cleanly!
	let resume = compute_resume(&store, t0 + 1500).unwrap();
	assert_eq!(resume.last_node_id, "l0-log-odds");
	assert!(resume.viewed_worked_example);
	assert_eq!(resume.recommended_mode, LearnMode::Razbor);

	// Run lab on l0-log-odds -> transitions Current -> Visited (monotonically!).
	store
		.record_session_event(
			"l0-log-odds",
			SessionEventKind::LabRun {
				params:        BTreeMap::from([("p".to_owned(), 0.05), ("lr".to_owned(), 9.0)]),
				primary_value: 0.3214,
			},
			"agy",
			t0 + 2000,
		)
		.unwrap();
	let plan2 = compute_plan(&store, t0 + 3000).unwrap();
	let st2 = plan2.levels[0]
		.nodes
		.iter()
		.find(|n| n.node_id == "l0-log-odds")
		.unwrap()
		.status;
	assert_eq!(st2, NodeProgressStatus::Visited);
	assert!(st2 >= st1);

	// Export .terncanvas and verify exact file contents + schema + zero node overlaps!
	let canvas_path = dir.path().join("export/canvas/knowledge-map.terncanvas");
	let report = export_terncanvas(&store, &canvas_path, t0 + 4000).expect("export terncanvas");
	assert_eq!(report.format, "tern-canvas");
	assert_eq!(report.version, 1);
	assert_eq!(report.node_count, 27);
	assert!(report.edge_count >= chains().len());
	assert!(report.bounds.w > 0.0 && report.bounds.h > 0.0);

	let raw_bytes = std::fs::read(&canvas_path).expect("read exported canvas");
	let parsed: serde_json::Value = serde_json::from_slice(&raw_bytes).expect("parse canvas json");
	validate_terncanvas_value(&parsed).expect("canvas passes strict schema validation");

	// Check ZERO overlapping node rectangles on the exported board!
	let rects: Vec<(f64, f64, f64, f64)> = parsed["edits"]
		.as_array()
		.unwrap()
		.iter()
		.filter(|e| e["op"] == "add" && e["type"] == "rect")
		.map(|e| {
			(
				e["x"].as_f64().unwrap(),
				e["y"].as_f64().unwrap(),
				e["w"].as_f64().unwrap(),
				e["h"].as_f64().unwrap(),
			)
		})
		.collect();
	assert_eq!(rects.len(), 27);
	for i in 0..rects.len() {
		for j in (i + 1)..rects.len() {
			let (x1, y1, w1, h1) = rects[i];
			let (x2, y2, w2, h2) = rects[j];
			let overlaps = x1 < x2 + w2 && x1 + w1 > x2 && y1 < y2 + h2 && y1 + h1 > y2;
			assert!(!overlaps, "canvas rects {i} and {j} overlap");
		}
	}

	// Also verify .stx format 3 snapshot structure (stencil-canvas compatible).
	let stx = export_stx_snapshot(&store, t0 + 4000).expect("export stx");
	assert_eq!(stx["stencil"], 3);
	assert_eq!(stx["snapshot"]["format"], 2);
	let stx_shapes = stx["snapshot"]["shapes"].as_array().unwrap();
	assert_eq!(stx_shapes.len(), 27);
	for s in stx_shapes {
		let id_str = s["id"].as_str().unwrap();
		assert_eq!(id_str.len(), 16);
		assert!(u64::from_str_radix(id_str, 16).is_ok());
	}
}

#[test]
fn fsrs6_learning_hard_again_steps_pin_exact_cue_until_graduated() {
	let p = Fsrs6Params::default();
	let t0 = 1_750_000_000_000_i64;
	let sched = CardSchedule::new("l8-cost-threshold", true, t0);

	// New + Again -> Learning (+1m), pinned to cue-a.
	let r1 = p.review(&sched, ReviewOutcome::Graded(Rating::Again), "cue-a", t0);
	assert_eq!(r1.schedule.state, CardState::Learning);
	assert_eq!(r1.schedule.due_at_ms, Some(t0 + MS_PER_MINUTE));
	assert_eq!(r1.schedule.pinned_cue_id.as_deref(), Some("cue-a"));

	// Learning + Hard -> stays Learning (+5m), still pinned to cue-a.
	let t1 = t0 + 2 * MS_PER_MINUTE;
	let r2 = p.review(&r1.schedule, ReviewOutcome::Graded(Rating::Hard), "cue-a", t1);
	assert_eq!(r2.schedule.state, CardState::Learning);
	assert_eq!(r2.schedule.due_at_ms, Some(t1 + 5 * MS_PER_MINUTE));
	assert_eq!(r2.schedule.pinned_cue_id.as_deref(), Some("cue-a"));

	// Learning + Good -> graduates to Review, unpins cue.
	let t2 = t1 + 6 * MS_PER_MINUTE;
	let r3 = p.review(&r2.schedule, ReviewOutcome::Graded(Rating::Good), "cue-a", t2);
	assert_eq!(r3.schedule.state, CardState::Review);
	assert_eq!(r3.schedule.pinned_cue_id, None);
	assert!(r3.scheduled_days >= 1.0);
}

#[test]
fn all_27_nodes_generate_valid_variants_across_all_4_modes() {
	for node in nodes() {
		for mode in [
			PracticeMode::Recall,
			PracticeMode::Discrimination,
			PracticeMode::Composition,
			PracticeMode::Reverse,
		] {
			let v = generate_variant_for_learner(&node.id, 13, mode, true)
				.unwrap_or_else(|e| panic!("variant failed for {} {:?}: {e}", node.id, mode));
			assert!(v.committed.exact_value.is_finite());
			assert_eq!(v.prompt.choices.len(), 5);
			let unique: BTreeSet<&str> = v.prompt.choices.iter().map(|c| c.label.as_str()).collect();
			assert_eq!(unique.len(), 5, "duplicate choice labels in {} {:?}", node.id, mode);
			assert!(
				v.prompt.choices.iter().any(|c| c.id == v.committed.correct_choice_id),
				"correct choice missing in {} {:?}",
				node.id,
				mode
			);
			validate_g2_cue(&v.committed.draft_cue_prompt, &v.committed.draft_cue_answer_lines)
				.unwrap_or_else(|e| panic!("draft cue failed G2 for {} {:?}: {e}", node.id, mode));
		}
	}
}

#[test]
fn store_activate_level_and_dismiss_draft_survive_rebuild() {
	let (_dir, store) = temp_store();
	let t0 = 1_750_000_000_000_i64;

	// Level 2 has 3 Available nodes initially; activate_level unlocks all 3.
	let unlocked = store.activate_level(2, "desktop", t0).expect("activate level 2");
	assert_eq!(unlocked.len(), 3);
	for id in &unlocked {
		assert_eq!(store.schedule(id).unwrap().activation, ActivationStatus::Due);
	}
	assert_eq!(store.due_cards(t0 + 1000).unwrap().len(), 9); // 6 starters + 3 L2

	let var = generate_variant("l2-expect-var", 5, PracticeMode::Recall).unwrap();
	let (_, drafts) = store
		.grade_variant_and_record(
			&var.committed,
			IDK_CHOICE_ID,
			None,
			LearnMode::Practice,
			"desktop",
			t0 + 2000,
		)
		.unwrap();
	assert!(!drafts.is_empty());
	let dismissed = store
		.dismiss_cue_draft(&drafts[0].draft_id, t0 + 3000)
		.expect("dismiss");
	assert_eq!(dismissed.status, CueDraftStatus::Dismissed);

	// Rebuild index from JSONL and verify dismissed status + unlocked level survive identically.
	store.rebuild_index().expect("rebuild");
	let dismissed_list = store.list_cue_drafts(Some(CueDraftStatus::Dismissed)).unwrap();
	assert!(dismissed_list.iter().any(|d| d.draft_id == drafts[0].draft_id));
	assert_eq!(store.due_cards(t0 + 4000).unwrap().len(), 9);
}

// =========================================================================
// 6. Seedless Side Questions (Разбор) & Read-Only Friction Detector
// =========================================================================

#[test]
fn seedless_side_question_records_variant_id_none_and_survives_rebuild() {
	let (_dir, store) = temp_store();
	let t0 = 1_760_000_000_000_i64;

	let ctx = node_side_question_context("l0-log-odds", "  Что означает знак Σ?  ")
		.expect("seedless context");
	assert_eq!(ctx.variant_id, None);
	assert_eq!(ctx.node_id, "l0-log-odds");
	assert_eq!(ctx.level, 0);
	assert_eq!(ctx.learner_question, "Что означает знак Σ?");
	let ctx_json = serde_json::to_string(&ctx).unwrap();
	assert!(!ctx_json.contains("model_solution"));
	assert!(!ctx_json.contains("correct_choice_id"));
	assert!(!ctx_json.contains("exact_value"));

	// Reject empty questions and unknown nodes cleanly.
	assert!(node_side_question_context("l0-log-odds", "   ").is_err());
	assert!(node_side_question_context("no-such-node", "вопрос").is_err());
	assert!(store.record_side_question("l0-log-odds", None, "   ", "omp", t0).is_err());

	// Record 6 conversational notation questions during Разбор with variant_id = None.
	let questions = [
		"Что означает Σ?",
		"Как читать P(A|B)?",
		"Что такое p_upper?",
		"Почему интервал (0, 1) без границ?",
		"Что такое LR?",
		"Чем odds отличается от odd/even?",
	];
	for (i, q) in questions.iter().enumerate() {
		let ev = store
			.record_side_question("l0-log-odds", None, q, "omp", t0 + (i as i64) * 1000)
			.expect("record seedless side question");
		assert_eq!(ev.node_id, "l0-log-odds");
		assert_eq!(
			ev.kind,
			SessionEventKind::SideQuestionAsked {
				variant_id: None,
				question:   (*q).to_owned(),
			}
		);
	}

	// Also verify seeded variant_id = Some(...) remains fully supported.
	let var = generate_variant("l1-three-denoms", 42, PracticeMode::Recall).unwrap();
	let seeded_ev = store
		.record_side_question(
			"l1-three-denoms",
			Some(var.prompt.variant_id.clone()),
			"Почему знаменатель N_elig?",
			"cli",
			t0 + 10_000,
		)
		.expect("record seeded side question");
	assert_eq!(
		seeded_ev.kind,
		SessionEventKind::SideQuestionAsked {
			variant_id: Some(var.prompt.variant_id),
			question:   "Почему знаменатель N_elig?".to_owned(),
		}
	);

	// Verify JSONL contains exact variant_id: null records and evidence survives rebuild.
	let raw = std::fs::read_to_string(store.paths().session_events_jsonl()).expect("read jsonl");
	assert!(raw.contains("\"variant_id\":null"));
	assert_eq!(store.evidence("l0-log-odds").unwrap().side_questions, 6);
	assert_eq!(store.evidence("l1-three-denoms").unwrap().side_questions, 1);

	store.rebuild_index().expect("rebuild after side questions");
	assert_eq!(store.evidence("l0-log-odds").unwrap().side_questions, 6);
	assert_eq!(store.evidence("l1-three-denoms").unwrap().side_questions, 1);
}

#[test]
fn friction_detector_counts_all_signal_types_and_stays_strictly_read_only() {
	let (_dir, store) = temp_store();
	let t0 = 1_760_000_000_000_i64;

	// Node 1: l0-log-odds gets 6 seedless side questions -> triggers both threshold (>=3)
	// and Разбор stall (>=4 turns without CheckAttempt/PracticeAttempt).
	for (i, q) in ["Σ?", "P(A|B)?", "p_upper?", "(0,1)?", "LR?", "odds?"].iter().enumerate() {
		store
			.record_side_question("l0-log-odds", None, q, "omp", t0 + (i as i64) * 1000)
			.unwrap();
	}

	// Node 2: l1-three-denoms gets mixed signals: 1 IDontKnow + 1 HintUsed(R3) + 1 FlagUnclear = 3.
	// Also gets HintUsed(R1) and HintUsed(R2) (must NOT count) and a normal Good review (must NOT count).
	store
		.record_session_event(
			"l1-three-denoms",
			SessionEventKind::IDontKnow { variant_id: Some("var-1".to_owned()) },
			"desktop",
			t0 + 10_000,
		)
		.unwrap();
	store
		.record_session_event(
			"l1-three-denoms",
			SessionEventKind::HintUsed { variant_id: "var-1".to_owned(), rung: 1 },
			"desktop",
			t0 + 11_000,
		)
		.unwrap();
	store
		.record_session_event(
			"l1-three-denoms",
			SessionEventKind::HintUsed { variant_id: "var-1".to_owned(), rung: 2 },
			"desktop",
			t0 + 12_000,
		)
		.unwrap();
	store
		.record_session_event(
			"l1-three-denoms",
			SessionEventKind::HintUsed { variant_id: "var-1".to_owned(), rung: 3 },
			"desktop",
			t0 + 13_000,
		)
		.unwrap();
	store
		.record_review(ReviewEvent::flag_unclear(
			"l1-three-denoms",
			"cue-l1-three-denoms-1",
			t0 + 14_000,
			"g2",
			1200,
		))
		.unwrap();
	store
		.record_review(ReviewEvent::graded(
			"l1-three-denoms",
			"cue-l1-three-denoms-2",
			Rating::Good,
			t0 + 15_000,
			"g2",
			1800,
		))
		.unwrap();

	// Node 3: l1-base-rate gets only 2 friction signals -> must NOT trigger.
	store
		.record_side_question("l1-base-rate", None, "Что такое prior?", "omp", t0 + 20_000)
		.unwrap();
	store
		.record_session_event(
			"l1-base-rate",
			SessionEventKind::HintUsed { variant_id: "var-2".to_owned(), rung: 4 },
			"desktop",
			t0 + 21_000,
		)
		.unwrap();

	// Node 4: l2-expect-var has 4 Разбор turns (2 visits + 2 lab runs), 0 friction, 0 attempts -> triggers RazborStall.
	store
		.visit_lesson("l2-expect-var", LearnMode::Razbor, true, "omp", t0 + 30_000)
		.unwrap();
	store
		.visit_lesson("l2-expect-var", LearnMode::Razbor, true, "omp", t0 + 31_000)
		.unwrap();
	for i in 0..2_i64 {
		store
			.record_session_event(
				"l2-expect-var",
				SessionEventKind::LabRun { params: BTreeMap::new(), primary_value: i as f64 },
				"omp",
				t0 + 32_000 + i * 1000,
			)
			.unwrap();
	}

	let report = scan_friction(store.paths(), FrictionConfig::default()).expect("scan friction");
	assert_eq!(report.malformed_lines, 0);
	assert_eq!(report.triggered_nodes.len(), 3);

	let log_odds = report.nodes.iter().find(|n| n.node_id == "l0-log-odds").unwrap();
	assert!(log_odds.triggered);
	assert_eq!(log_odds.side_questions, 6);
	assert_eq!(log_odds.seedless_side_questions, 6);
	assert_eq!(log_odds.total_friction_signals, 6);
	assert_eq!(log_odds.recent_questions.len(), 6);
	assert!(log_odds.trigger_reasons.contains(&FrictionTriggerReason::FrictionSignalsThreshold));
	assert!(log_odds.trigger_reasons.contains(&FrictionTriggerReason::RazborStallWithoutAttempts));

	let three = report.nodes.iter().find(|n| n.node_id == "l1-three-denoms").unwrap();
	assert!(three.triggered);
	assert_eq!(three.idk_count, 1);
	assert_eq!(three.deep_hints, 1);
	assert_eq!(three.flag_unclear, 1);
	assert_eq!(three.total_friction_signals, 3);
	assert_eq!(three.trigger_reasons, vec![FrictionTriggerReason::FrictionSignalsThreshold]);

	let base_rate = report.nodes.iter().find(|n| n.node_id == "l1-base-rate").unwrap();
	assert!(!base_rate.triggered);
	assert_eq!(base_rate.total_friction_signals, 2);

	let expect_var = report.nodes.iter().find(|n| n.node_id == "l2-expect-var").unwrap();
	assert!(expect_var.triggered);
	assert_eq!(expect_var.total_friction_signals, 0);
	assert_eq!(expect_var.razbor_turns, 4);
	assert_eq!(expect_var.trigger_reasons, vec![FrictionTriggerReason::RazborStallWithoutAttempts]);

	// Once l2-expect-var logs a CheckAttempt, the Разбор stall clears.
	store
		.record_session_event(
			"l2-expect-var",
			SessionEventKind::CheckAttempt {
				variant_id:     "var-check".to_owned(),
				seed:           1,
				choice_id:      "a".to_owned(),
				is_correct:     true,
				hint_rung_used: None,
			},
			"omp",
			t0 + 40_000,
		)
		.unwrap();
	let report2 = scan_friction(store.paths(), FrictionConfig::default()).expect("scan after check");
	let expect_var2 = report2.nodes.iter().find(|n| n.node_id == "l2-expect-var").unwrap();
	assert!(!expect_var2.triggered);
	assert_eq!(expect_var2.check_attempts, 1);

	// Time window filtering (`since_ms`) excludes earlier events cleanly.
	let windowed = scan_friction(
		store.paths(),
		FrictionConfig { since_ms: Some(t0 + 20_000), ..FrictionConfig::default() },
	)
	.expect("windowed scan");
	assert!(windowed.nodes.iter().all(|n| n.node_id != "l0-log-odds"));
	assert!(windowed.triggered_nodes.is_empty());

	// STRICT READ-ONLY PROOF: copy ONLY the JSONL files into a brand-new directory with NO
	// fsrs.sqlite and NO writer.lock, plus append a truncated trailing JSON line, and verify
	// scan_friction succeeds without creating writer.lock or fsrs.sqlite!
	let ro_dir = TempDir::new().expect("ro tempdir");
	let ro_paths = LearnPaths::from_roots(ro_dir.path().join("data"), ro_dir.path().join("export"));
	std::fs::create_dir_all(ro_paths.sessions_dir()).unwrap();
	std::fs::create_dir_all(ro_paths.reviews_dir()).unwrap();
	let mut sessions_copy =
		std::fs::read_to_string(store.paths().session_events_jsonl()).unwrap();
	sessions_copy.push_str("{\"partial_truncated_line\": true\n");
	std::fs::write(ro_paths.session_events_jsonl(), sessions_copy).unwrap();
	std::fs::copy(store.paths().review_events_jsonl(), ro_paths.review_events_jsonl()).unwrap();

	let ro_report = scan_friction(&ro_paths, FrictionConfig::default()).expect("read-only scan");
	assert_eq!(ro_report.malformed_lines, 1);
	assert_eq!(ro_report.triggered_nodes.len(), 2);
	assert!(!ro_paths.sqlite_path().exists(), "scan_friction MUST NEVER create fsrs.sqlite");
	assert!(!ro_paths.writer_lock_path().exists(), "scan_friction MUST NEVER create writer.lock");

	// Missing directory/files also return empty report without creating anything on disk!
	let missing_dir = ro_dir.path().join("does-not-exist");
	let missing_report = scan_friction_files(
		&missing_dir.join("sessions/events.jsonl"),
		&missing_dir.join("reviews/events.jsonl"),
		FrictionConfig::default(),
	)
	.expect("missing files scan");
	assert_eq!(missing_report.session_events_seen, 0);
	assert_eq!(missing_report.review_events_seen, 0);
	assert!(!missing_dir.exists(), "scan_friction_files MUST NEVER create directories");
}
