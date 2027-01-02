//! Built-in `tern learn` CLI for cross-harness OMP (Astra) <-> AGY (Neon)
//! study sessions, deterministic parametric variants, zero-spoiler Side
//! Questions, FSRS-6 reviews, offline event merge, `.terncanvas`/`.stx` export,
//! sandboxed Python labs (`~/.local/bin/lab`), backups, and diagnostics.

use std::{
	fs,
	io::{self, Read as _},
	path::{Path, PathBuf},
	process::{Command, ExitCode},
};

use serde::Serialize;
use serde_json::{Value, json};
use tern_learn::{
	DEFAULT_DAILY_GOAL, LearnError, LearnMode,
	canvas::{export_stx_snapshot, export_terncanvas},
	curriculum::{find_node, levels},
	friction::{FrictionConfig, scan_friction_default},
	fsrs::Rating,
	now_ms,
	plan::{compute_plan, compute_resume},
	store::{
		CueDraftStatus, LearnStore, ReviewEvent, SessionEvent, SessionEventKind,
	},
	variant::{
		CueDraftInput, PracticeMode, generate_variant, generate_variant_for_learner,
		node_side_question_context,
	},
};

const DEFAULT_LAB_BIN: &str = "/home/q/.local/bin/lab";

const MAIN_HELP: &str = "\
tern learn — native Tern Learn CLI (OMP <-> AGY shared epistemic store)

Usage:
  tern learn <subcommand> [options] [--json]

Subcommands:
  status        Show due/available counts, daily goal, active session, health
  plan          Show derived DAG progress (L0..L8) [--level N]
  resume        Load active session focus, evidence, drafts, and due queue [--device ID]
  lesson        Open a lesson in Разбор/Предикт/Тренировка/Повтор <node_id>
  variant       Generate deterministic learner-safe variant <node_id>
  hint          Reveal progressive hint rung <0..5> (no solution spoilers)
  side-question Fetch solution-redacted Side Question context & log question
  grade         Grade choice/idk, record evidence & thinking trace, emit cue drafts
  activate      Activate a node (--node ID) or level (--level 0..8) into Due
  due           List FSRS-6 due review queue [--limit N]
  review        Record FSRS-6 grade (--rating again|hard|good|easy) or --unclear
  propose-cues  List or propose G2-validated draft cues [node_id]
  approve-cue   Promote a pending draft cue to the active FSRS-6 pool <draft_id>
  dismiss-cue   Dismiss a pending draft cue <draft_id>
  sync-events   Idempotently merge offline review JSONL (<file.jsonl | ->)
  export-canvas Export knowledge DAG to .terncanvas or .stx [--out PATH] [--format tern|stx]
  backup        Create consistent VACUUM INTO + JSONL snapshot [--out DIR]
  lab-run       Print or run node Python lab strictly inside ~/.local/bin/lab <node_id>
  friction      Read-only JSONL friction summary (no lock, no SQLite)
  doctor        Check SQLite/JSONL integrity and G2 cue compliance [--rebuild]

Run `tern learn <subcommand> --help` for detailed flags.";

/// Entry point for `tern learn …` dispatched from `app/tern/src/main.rs`.
pub fn main() -> ExitCode {
	let args: Vec<String> = std::env::args().skip(2).collect();
	run(&args)
}

/// Runs `tern learn` against parsed argument slice `args` (testable without spawning).
pub fn run(args: &[String]) -> ExitCode {
	let Some((subcmd, rest)) = args.split_first() else {
		stencil_trace::outln!("{MAIN_HELP}");
		return ExitCode::SUCCESS;
	};
	match subcmd.as_str() {
		"-h" | "--help" | "help" => {
			if let Some(topic) = rest.first() {
				stencil_trace::outln!("{}", subcommand_help(topic));
			} else {
				stencil_trace::outln!("{MAIN_HELP}");
			}
			ExitCode::SUCCESS
		},
		cmd => {
			if has_help_flag(rest) {
				stencil_trace::outln!("{}", subcommand_help(cmd));
				return ExitCode::SUCCESS;
			}
			let res = match cmd {
				"status" => cmd_status(rest),
				"plan" => cmd_plan(rest),
				"resume" => cmd_resume(rest),
				"lesson" => cmd_lesson(rest),
				"variant" => cmd_variant(rest),
				"hint" => cmd_hint(rest),
				"side-question" => cmd_side_question(rest),
				"grade" => cmd_grade(rest),
				"activate" => cmd_activate(rest),
				"due" => cmd_due(rest),
				"review" => cmd_review(rest),
				"propose-cues" => cmd_propose_cues(rest),
				"approve-cue" => cmd_approve_cue(rest),
				"dismiss-cue" => cmd_dismiss_cue(rest),
				"sync-events" => cmd_sync_events(rest),
				"export-canvas" => cmd_export_canvas(rest),
				"backup" => cmd_backup(rest),
				"lab-run" => cmd_lab_run(rest),
				"friction" => cmd_friction(rest),
				"doctor" => cmd_doctor(rest),
				other => Err(CliError::usage(format!(
					"unknown subcommand '{other}'. Run `tern learn --help`."
				))),
			};
			match res {
				Ok(code) => code,
				Err(err) => {
					stencil_trace::errln!("tern learn: {}", err.message);
					err.exit_code
				},
			}
		},
	}
}

#[derive(Debug)]
struct CliError {
	message:   String,
	exit_code: ExitCode,
}

impl CliError {
	fn usage(msg: impl Into<String>) -> Self {
		Self { message: msg.into(), exit_code: ExitCode::from(2) }
	}

	fn runtime(msg: impl Into<String>) -> Self {
		Self { message: msg.into(), exit_code: ExitCode::from(1) }
	}
}

impl From<LearnError> for CliError {
	fn from(err: LearnError) -> Self {
		let exit_code = match err {
			LearnError::UnknownNode(_)
			| LearnError::UnknownCue(_)
			| LearnError::UnknownDraft(_)
			| LearnError::InvalidInput(_) => ExitCode::from(2),
			_ => ExitCode::from(1),
		};
		Self { message: err.to_string(), exit_code }
	}
}

type CliResult<T> = Result<T, CliError>;

fn has_help_flag(args: &[String]) -> bool {
	args.iter().any(|a| a == "-h" || a == "--help")
}

fn subcommand_help(cmd: &str) -> &'static str {
	match cmd {
		"status" => "Usage: tern learn status [--json]",
		"plan" => "Usage: tern learn plan [--level <0..8>] [--json]",
		"resume" => "Usage: tern learn resume [--device <ID>] [--json]",
		"lesson" => {
			"Usage: tern learn lesson <node_id> [--mode razbor|predict|practice|review] [--device <ID>] [--json]"
		},
		"variant" => {
			"Usage: tern learn variant <node_id> [--seed <N>] [--mode recall|discrimination|composition|reverse] [--after-razbor] [--device <ID>] [--json]"
		},
		"hint" => {
			"Usage: tern learn hint <node_id> --seed <N> --mode <recall|discrimination|composition|reverse> --rung <0..5> [--device <ID>] [--json]\n   or: tern learn hint <0..5> [--json]"
		},
		"side-question" => {
			"Usage: tern learn side-question (<node_id> | --node <node_id>) --question \"<text>\" [--seed <N> --mode <M> --max-rung <0..4>] [--device <ID>] [--json]"
		},
		"grade" => {
			"Usage: tern learn grade <node_id> --seed <N> --mode <M> --choice <id|idk> [--hint-rung <0..5>] [--learn-mode razbor|predict|practice|review] [--confidence <0..100>] [--thinking \"<text>\"] [--device <ID>] [--json]"
		},
		"activate" => {
			"Usage: tern learn activate (--node <id> | --level <0..8>) [--reason <text>] [--device <ID>] [--json]"
		},
		"due" => "Usage: tern learn due [--limit <N>] [--json]",
		"review" => {
			"Usage: tern learn review <node_id> <cue_id> (--rating again|hard|good|easy | --unclear) [--elapsed-ms <N>] [--device <ID>] [--json]"
		},
		"propose-cues" => {
			"Usage: tern learn propose-cues [node_id] [--status pending|approved|dismissed|all] [--prompt \"<text>\" --answer \"<line1|line2>\"] [--trigger <reason>] [--json]"
		},
		"approve-cue" => "Usage: tern learn approve-cue <draft_id> [--json]",
		"dismiss-cue" => "Usage: tern learn dismiss-cue <draft_id> [--json]",
		"sync-events" => "Usage: tern learn sync-events <file.jsonl | -> [--json]",
		"export-canvas" => {
			"Usage: tern learn export-canvas [--out <PATH>] [--format tern|stx] [--json]"
		},
		"backup" => "Usage: tern learn backup [--out <DIR>] [--json]",
		"lab-run" => {
			"Usage: tern learn lab-run <node_id> [--print-only] [--timeout <SECS>] [--device <ID>] [--json]"
		},
		"friction" => {
			"Usage: tern learn friction [--since-ms <UNIX_MS>] [--threshold <N>] [--razbor-turns <N>] [--json]"
		},
		"doctor" => "Usage: tern learn doctor [--rebuild] [--json]",
		_ => MAIN_HELP,
	}
}

fn parse_learn_mode(raw: &str) -> CliResult<LearnMode> {
	match raw.trim().to_lowercase().as_str() {
		"razbor" | "разбор" => Ok(LearnMode::Razbor),
		"predict" | "предикт" => Ok(LearnMode::Predict),
		"practice" | "тренировка" => Ok(LearnMode::Practice),
		"review" | "повтор" => Ok(LearnMode::Review),
		other => Err(CliError::usage(format!(
			"invalid mode '{other}': expected razbor|predict|practice|review"
		))),
	}
}

fn parse_practice_mode(raw: &str) -> CliResult<PracticeMode> {
	PracticeMode::parse_str(raw).ok_or_else(|| {
		CliError::usage(format!(
			"invalid practice mode '{raw}': expected recall|discrimination|composition|reverse"
		))
	})
}

fn parse_draft_status(raw: &str) -> CliResult<Option<CueDraftStatus>> {
	match raw.trim().to_ascii_lowercase().as_str() {
		"pending" => Ok(Some(CueDraftStatus::Pending)),
		"approved" => Ok(Some(CueDraftStatus::Approved)),
		"dismissed" => Ok(Some(CueDraftStatus::Dismissed)),
		"all" => Ok(None),
		other => Err(CliError::usage(format!(
			"invalid --status '{other}': expected pending|approved|dismissed|all"
		))),
	}
}

/// Splits `--flag=val` or consumes next arg for `--flag val`.
fn take_opt_value<'a>(
	flag: &str,
	arg: &'a str,
	iter: &mut std::slice::Iter<'a, String>,
) -> CliResult<&'a str> {
	if let Some(rest) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('=')) {
		return Ok(rest);
	}
	iter.next()
		.map(String::as_str)
		.ok_or_else(|| CliError::usage(format!("{flag} requires a value")))
}

fn matches_flag(arg: &str, flag: &str) -> bool {
	arg == flag || arg.starts_with(&format!("{flag}="))
}

fn print_json(value: &impl Serialize) -> CliResult<()> {
	let text = serde_json::to_string_pretty(value)
		.map_err(|e| CliError::runtime(format!("JSON serialization failed: {e}")))?;
	stencil_trace::outln!("{text}");
	Ok(())
}

fn read_session_events_readonly(store: &LearnStore) -> Vec<SessionEvent> {
	let path = store.paths().session_events_jsonl();
	let Ok(raw) = fs::read_to_string(path) else {
		return Vec::new();
	};
	raw.lines()
		.filter(|line| !line.trim().is_empty())
		.filter_map(|line| serde_json::from_str::<SessionEvent>(line).ok())
		.collect()
}

struct ActiveVariantTrail {
	variant_id:     Option<String>,
	seed:           Option<u64>,
	practice_mode:  Option<PracticeMode>,
	last_hint_rung: Option<u8>,
	last_device_id: Option<String>,
}

fn latest_variant_trail(store: &LearnStore, node_id: &str) -> ActiveVariantTrail {
	let mut trail = ActiveVariantTrail {
		variant_id:     None,
		seed:           None,
		practice_mode:  None,
		last_hint_rung: None,
		last_device_id: None,
	};
	let events = read_session_events_readonly(store);
	for ev in events.iter().rev() {
		if ev.node_id != node_id {
			continue;
		}
		if trail.last_device_id.is_none() {
			trail.last_device_id = Some(ev.device_id.clone());
		}
		match &ev.kind {
			SessionEventKind::PracticeAttempt {
				variant_id,
				mode,
				seed,
				hint_rung_used,
				..
			} => {
				trail.variant_id.get_or_insert_with(|| variant_id.clone());
				trail.seed.get_or_insert(*seed);
				trail.practice_mode.get_or_insert(*mode);
				if trail.last_hint_rung.is_none() {
					trail.last_hint_rung = *hint_rung_used;
				}
			},
			SessionEventKind::PredictAttempt {
				variant_id,
				seed,
				hint_rung_used,
				..
			}
			| SessionEventKind::CheckAttempt {
				variant_id,
				seed,
				hint_rung_used,
				..
			} => {
				trail.variant_id.get_or_insert_with(|| variant_id.clone());
				trail.seed.get_or_insert(*seed);
				if trail.last_hint_rung.is_none() {
					trail.last_hint_rung = *hint_rung_used;
				}
			},
			SessionEventKind::HintUsed { variant_id, rung } => {
				trail.variant_id.get_or_insert_with(|| variant_id.clone());
				trail.last_hint_rung.get_or_insert(*rung);
			},
			SessionEventKind::IDontKnow { variant_id }
			| SessionEventKind::ThinkingTrace { variant_id, .. }
			| SessionEventKind::SideQuestionAsked { variant_id, .. } => {
				if let Some(vid) = variant_id {
					trail.variant_id.get_or_insert_with(|| vid.clone());
				}
			},
			SessionEventKind::VisitLesson { .. }
			| SessionEventKind::LabRun { .. }
			| SessionEventKind::NodeActivated { .. } => {},
		}
	}
	trail
}

fn cmd_status(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--device") {
			let _ = take_opt_value("--device", arg, &mut iter)?;
		} else {
			return Err(CliError::usage(format!("unknown argument for status: {arg}")));
		}
	}
	let store = LearnStore::open_default()?;
	let now = now_ms();
	let st = store.status(now)?;
	let resume = compute_resume(&store, now)?;
	let doctor = store.doctor()?;
	let available_nodes = st.total_nodes.saturating_sub(st.active_nodes);

	if json_out {
		print_json(&json!({
			"data_root": st.data_root,
			"export_root": st.export_root,
			"pack_version": st.pack_version,
			"domain_twin": st.domain_twin,
			"total_nodes": st.total_nodes,
			"active_nodes": st.active_nodes,
			"available_nodes": available_nodes,
			"due_now": st.due_now,
			"daily_goal": st.daily_goal,
			"reviewed_today": st.reviewed_today,
			"session_event_count": st.session_event_count,
			"review_event_count": st.review_event_count,
			"pending_drafts": st.pending_drafts,
			"active_session": {
				"last_node_id": resume.last_node_id,
				"last_node_title": resume.last_node_title,
				"last_level": resume.last_level,
				"recommended_mode": resume.recommended_mode,
				"viewed_worked_example": resume.viewed_worked_example,
				"next_due_node_id": resume.next_due_node_id,
			},
			"health": {
				"healthy": doctor.healthy,
				"sqlite_integrity": doctor.sqlite_integrity,
				"all_cues_g2_valid": doctor.all_cues_g2_valid,
				"issues": doctor.issues,
			}
		}))?;
	} else {
		stencil_trace::outln!("Tern Learn ({}) · {}", st.pack_version, st.domain_twin);
		stencil_trace::outln!(
			"Due now: {} | Reviewed today: {}/{} | Active: {}/{} (Available: {})",
			st.due_now,
			st.reviewed_today,
			st.daily_goal,
			st.active_nodes,
			st.total_nodes,
			available_nodes
		);
		stencil_trace::outln!(
			"Active focus: {} [L{}] ({}) | Pending draft cues: {}",
			resume.last_node_id,
			resume.last_level,
			resume.recommended_mode.label_ru(),
			st.pending_drafts
		);
		stencil_trace::outln!(
			"Health: {} (SQLite: {}, events: {} session / {} review)",
			if doctor.healthy { "OK" } else { "ISSUES" },
			doctor.sqlite_integrity,
			st.session_event_count,
			st.review_event_count
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_plan(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut level_filter: Option<u8> = None;
	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--level") {
			let val = take_opt_value("--level", arg, &mut iter)?;
			let lvl: u8 = val
				.parse()
				.map_err(|_| CliError::usage(format!("invalid --level '{val}': expected 0..=8")))?;
			if lvl > 8 {
				return Err(CliError::usage(format!("--level out of range: {lvl} (expected 0..=8)")));
			}
			level_filter = Some(lvl);
		} else if matches_flag(arg, "--device") {
			let _ = take_opt_value("--device", arg, &mut iter)?;
		} else {
			return Err(CliError::usage(format!("unknown argument for plan: {arg}")));
		}
	}

	let store = LearnStore::open_default()?;
	let now = now_ms();
	let mut plan = compute_plan(&store, now)?;
	if let Some(lvl) = level_filter {
		plan.levels.retain(|l| l.level == lvl);
	}

	if json_out {
		print_json(&plan)?;
	} else {
		stencil_trace::outln!(
			"Tern Learn Plan ({}) · Visited {}/{} · Current {} · Due {} · Today {}/{}",
			plan.pack_version,
			plan.visited_count,
			plan.total_nodes,
			plan.current_count,
			plan.due_count,
			plan.reviewed_today,
			plan.daily_goal
		);
		if let Some(next) = &plan.recommended_next {
			stencil_trace::outln!("Recommended next: {next}");
		}
		for lvl in &plan.levels {
			stencil_trace::outln!(
				"\n{} · {} (visited {}/{}, due {})",
				lvl.code,
				lvl.title,
				lvl.visited,
				lvl.total,
				lvl.due
			);
			for node in &lvl.nodes {
				let due_tag = if node.is_due { " [DUE]" } else { "" };
				stencil_trace::outln!(
					"  - {:24} {:10} reps={} visits={} attempts={}{}",
					node.node_id,
					node.status.label_ru(),
					node.reps,
					node.visits,
					node.practice_attempts,
					due_tag
				);
			}
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_resume(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut device = String::from("cli");
	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else {
			return Err(CliError::usage(format!("unknown argument for resume: {arg}")));
		}
	}

	let store = LearnStore::open_default()?;
	let now = now_ms();
	let snap = compute_resume(&store, now)?;
	let evidence = store.evidence(&snap.last_node_id)?;
	let schedule = store.schedule(&snap.last_node_id)?;
	let pending_draft_cues = store.list_cue_drafts(Some(CueDraftStatus::Pending))?;
	let due_cards = store.due_cards(now)?;
	let trail = latest_variant_trail(&store, &snap.last_node_id);

	if json_out {
		let due_queue: Vec<Value> = due_cards
			.iter()
			.map(|c| {
				json!({
					"node_id": c.node_id,
					"level": c.level,
					"node_title": c.node_title,
					"cue_id": c.cue_id,
					"prompt": c.prompt,
					"state": c.schedule.state,
					"reps": c.schedule.reps,
				})
			})
			.collect();
		print_json(&json!({
			"node_id": snap.last_node_id,
			"last_node_id": snap.last_node_id,
			"last_node_title": snap.last_node_title,
			"last_level": snap.last_level,
			"recommended_mode": snap.recommended_mode,
			"recommended_mode_label_ru": snap.recommended_mode.label_ru(),
			"viewed_worked_example": snap.viewed_worked_example,
			"due_count": snap.due_count,
			"daily_goal": snap.daily_goal,
			"reviewed_today": snap.reviewed_today,
			"pending_drafts": snap.pending_drafts,
			"next_due_node_id": snap.next_due_node_id,
			"requested_device": device,
			"last_device_id": trail.last_device_id,
			"active_variant_id": trail.variant_id,
			"active_seed": trail.seed,
			"active_practice_mode": trail.practice_mode,
			"active_hint_rung": trail.last_hint_rung.or(evidence.max_hint_rung),
			"evidence": evidence,
			"schedule": schedule,
			"pending_draft_cues": pending_draft_cues,
			"due_queue": due_queue,
		}))?;
	} else {
		stencil_trace::outln!(
			"Resume [L{}] {} — {}",
			snap.last_level,
			snap.last_node_id,
			snap.last_node_title
		);
		stencil_trace::outln!(
			"Mode: {} | Worked example viewed: {} | Due: {} | Today: {}/{}",
			snap.recommended_mode.label_ru(),
			snap.viewed_worked_example,
			snap.due_count,
			snap.reviewed_today,
			snap.daily_goal
		);
		stencil_trace::outln!(
			"Evidence: visits={} attempts={} idk={} max_hint={:?} | Pending drafts: {}",
			evidence.visits,
			evidence.predict_attempts + evidence.check_attempts + evidence.practice_attempts,
			evidence.idk_count,
			evidence.max_hint_rung,
			pending_draft_cues.len()
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_lesson(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut mode = LearnMode::Razbor;
	let mut device = String::from("cli");
	let mut node_id: Option<String> = None;

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--mode") {
			mode = parse_learn_mode(take_opt_value("--mode", arg, &mut iter)?)?;
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for lesson: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for lesson: {arg}")));
		}
	}
	let node_id = node_id.ok_or_else(|| CliError::usage("lesson requires <node_id>"))?;
	let node = find_node(&node_id).ok_or_else(|| LearnError::UnknownNode(node_id.clone()))?;

	let store = LearnStore::open_default()?;
	let now = now_ms();
	let viewed_worked_example = matches!(mode, LearnMode::Razbor);
	let session_event = store.visit_lesson(&node.id, mode, viewed_worked_example, &device, now)?;
	let default_params = node.lab_model.default_params();
	let default_eval = node.lab_model.evaluate(&default_params);
	let evidence = store.evidence(&node.id)?;
	let schedule = store.schedule(&node.id)?;
	let cues = store.cues_for_node(&node.id)?;

	if json_out {
		print_json(&json!({
			"node_id": node.id,
			"level": node.level,
			"title": node.title,
			"summary": node.summary,
			"mode": mode,
			"mode_label_ru": mode.label_ru(),
			"device_id": device,
			"prerequisites": node.prerequisites,
			"intuition": node.intuition,
			"worked_example": node.worked_example,
			"lab_model": node.lab_model,
			"default_lab_evaluation": default_eval,
			"python_lab": node.python_lab,
			"cues": cues,
			"evidence": evidence,
			"schedule": schedule,
			"session_event": session_event,
		}))?;
	} else {
		stencil_trace::outln!("[L{}] {} — {} ({})", node.level, node.id, node.title, mode.label_ru());
		stencil_trace::outln!("{}\n", node.summary);
		for para in &node.intuition {
			stencil_trace::outln!("{para}\n");
		}
		stencil_trace::outln!("Worked example:\n{}\n", node.worked_example);
		stencil_trace::outln!(
			"Lab ({}): {} = {}",
			node.lab_model.title,
			default_eval.primary_label,
			default_eval.primary_format
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_variant(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut seed: u64 = 0;
	let mut mode = PracticeMode::Recall;
	let mut after_razbor = false;
	let mut node_id: Option<String> = None;

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if arg == "--after-razbor" {
			after_razbor = true;
		} else if matches_flag(arg, "--seed") {
			let val = take_opt_value("--seed", arg, &mut iter)?;
			seed = val
				.parse()
				.map_err(|_| CliError::usage(format!("invalid --seed '{val}': expected u64")))?;
		} else if matches_flag(arg, "--mode") {
			mode = parse_practice_mode(take_opt_value("--mode", arg, &mut iter)?)?;
		} else if matches_flag(arg, "--device") {
			let _ = take_opt_value("--device", arg, &mut iter)?;
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for variant: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for variant: {arg}")));
		}
	}
	let node_id = node_id.ok_or_else(|| CliError::usage("variant requires <node_id>"))?;
	let store = LearnStore::open_default()?;
	let viewed = after_razbor
		|| store
			.evidence(&node_id)
			.map(|ev| ev.viewed_worked_example)
			.unwrap_or(false);
	let generated = generate_variant_for_learner(&node_id, seed, mode, viewed)?;
	// STRICT REDACTION: NEVER serialize `generated.committed` (`correct_choice_id`,
	// `model_solution`, `exact_value`) before grading!
	let prompt = generated.prompt;
	let seed_bumped = prompt.seed != seed;

	if json_out {
		print_json(&json!({
			"variant_id": prompt.variant_id,
			"node_id": prompt.node_id,
			"node_title": prompt.node_title,
			"seed": prompt.seed,
			"requested_seed": seed,
			"seed_bumped": seed_bumped,
			"viewed_worked_example": viewed,
			"mode": prompt.mode,
			"mode_label_ru": prompt.mode.label_ru(),
			"stem": prompt.stem,
			"parameters": prompt.parameters,
			"choices": prompt.choices,
			"hints_available": prompt.hints_available,
		}))?;
	} else {
		stencil_trace::outln!(
			"Variant {} (node={}, seed={}, mode={})",
			prompt.variant_id,
			prompt.node_id,
			prompt.seed,
			prompt.mode.label_ru()
		);
		stencil_trace::outln!("\n{}\n", prompt.stem);
		for ch in &prompt.choices {
			stencil_trace::outln!("  [{}] {}", ch.id, ch.label);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_hint(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut node_id: Option<String> = None;
	let mut seed: Option<u64> = None;
	let mut mode: Option<PracticeMode> = None;
	let mut rung: Option<u8> = None;
	let mut device = String::from("cli");
	let mut positionals: Vec<String> = Vec::new();

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--node") {
			node_id = Some(take_opt_value("--node", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--seed") {
			let val = take_opt_value("--seed", arg, &mut iter)?;
			seed = Some(
				val.parse()
					.map_err(|_| CliError::usage(format!("invalid --seed '{val}': expected u64")))?,
			);
		} else if matches_flag(arg, "--mode") {
			mode = Some(parse_practice_mode(take_opt_value("--mode", arg, &mut iter)?)?);
		} else if matches_flag(arg, "--rung") {
			let val = take_opt_value("--rung", arg, &mut iter)?;
			rung = Some(parse_rung(val)?);
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for hint: {arg}")));
		} else {
			positionals.push(arg.clone());
		}
	}

	let store = LearnStore::open_default()?;
	// Support both `hint <node_id> --seed N --mode M --rung R` and shorthand `hint <R>`.
	if node_id.is_none() && rung.is_none() && positionals.len() == 1 && positionals[0].chars().all(|c| c.is_ascii_digit()) {
		rung = Some(parse_rung(&positionals[0])?);
		let resume = compute_resume(&store, now_ms())?;
		node_id = Some(resume.last_node_id);
	} else {
		for p in positionals {
			if node_id.is_none() {
				node_id = Some(p);
			} else if rung.is_none() {
				rung = Some(parse_rung(&p)?);
			} else {
				return Err(CliError::usage(format!("unexpected argument for hint: {p}")));
			}
		}
	}

	let node_id = node_id.ok_or_else(|| CliError::usage("hint requires <node_id>"))?;
	let rung = rung.ok_or_else(|| CliError::usage("hint requires --rung <0..5>"))?;
	let trail = latest_variant_trail(&store, &node_id);
	let effective_seed = seed.or(trail.seed).unwrap_or(0);
	let effective_mode = mode.or(trail.practice_mode).unwrap_or(PracticeMode::Recall);

	let variant = generate_variant(&node_id, effective_seed, effective_mode)?;
	let hint = variant
		.hint(rung)
		.ok_or_else(|| CliError::usage(format!("hint rung out of range: {rung} (expected 0..=5)")))?
		.clone();
	let event = store.record_session_event(
		&node_id,
		SessionEventKind::HintUsed { variant_id: variant.prompt.variant_id.clone(), rung },
		&device,
		now_ms(),
	)?;

	if json_out {
		print_json(&json!({
			"variant_id": variant.prompt.variant_id,
			"node_id": node_id,
			"seed": effective_seed,
			"mode": effective_mode,
			"rung": hint.rung,
			"title": hint.title,
			"text": hint.text,
			"triggers_draft_cue": rung >= 3,
			"event_id": event.event_id,
		}))?;
	} else {
		stencil_trace::outln!("{} (R{}): {}", hint.title, hint.rung, hint.text);
	}
	Ok(ExitCode::SUCCESS)
}

fn parse_rung(raw: &str) -> CliResult<u8> {
	let cleaned = raw.trim().trim_start_matches(['r', 'R']);
	let r: u8 = cleaned
		.parse()
		.map_err(|_| CliError::usage(format!("invalid rung '{raw}': expected 0..=5")))?;
	if r > 5 {
		return Err(CliError::usage(format!("rung out of range: {r} (expected 0..=5)")));
	}
	Ok(r)
}

fn cmd_side_question(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut node_id: Option<String> = None;
	let mut seed: Option<u64> = None;
	let mut mode = PracticeMode::Recall;
	let mut question: Option<String> = None;
	let mut max_rung: Option<u8> = None;
	let mut device = String::from("cli");

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--node") {
			let val = take_opt_value("--node", arg, &mut iter)?.to_owned();
			if node_id.is_some() {
				return Err(CliError::usage("side-question accepts only one node id"));
			}
			node_id = Some(val);
		} else if matches_flag(arg, "--seed") {
			let val = take_opt_value("--seed", arg, &mut iter)?;
			seed = Some(
				val.parse()
					.map_err(|_| CliError::usage(format!("invalid --seed '{val}': expected u64")))?,
			);
		} else if matches_flag(arg, "--mode") {
			mode = parse_practice_mode(take_opt_value("--mode", arg, &mut iter)?)?;
		} else if matches_flag(arg, "--question") {
			question = Some(take_opt_value("--question", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--max-rung") {
			max_rung = Some(parse_rung(take_opt_value("--max-rung", arg, &mut iter)?)?);
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for side-question: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!(
				"unexpected argument for side-question: {arg}"
			)));
		}
	}

	let node_id = node_id
		.ok_or_else(|| CliError::usage("side-question requires <node_id> or --node <id>"))?;
	let question = question
		.filter(|q| !q.trim().is_empty())
		.ok_or_else(|| CliError::usage("side-question requires non-empty --question \"<text>\""))?;

	if let Some(seed) = seed {
		let variant = generate_variant(&node_id, seed, mode)?;
		// STRICT ZERO-SPOILER BOUNDARY: build `SideQuestionContext` ONLY!
		// Physically excludes `correct_choice_id`, `model_solution`, `exact_value`, and R5.
		let ctx = variant.side_question_context(max_rung, &question);

		let store = LearnStore::open_default()?;
		let _event = store.record_side_question(
			&node_id,
			Some(ctx.variant_id.clone()),
			&ctx.learner_question,
			&device,
			now_ms(),
		)?;

		if json_out {
			print_json(&ctx)?;
		} else {
			stencil_trace::outln!("Side Question Context (solution redacted) — {}", ctx.variant_id);
			stencil_trace::outln!("Topic: {} ({})", ctx.node_title, ctx.node_id);
			stencil_trace::outln!("Problem: {}", ctx.stem);
			stencil_trace::outln!("Question: {}", ctx.learner_question);
			if !ctx.revealed_hints.is_empty() {
				stencil_trace::outln!("Unlocked hints ({}):", ctx.revealed_hints.len());
				for h in &ctx.revealed_hints {
					stencil_trace::outln!("  R{}: {}", h.rung, h.text);
				}
			}
		}
	} else {
		// Seedless conversational / `Разбор` Side Question (variant_id: None).
		let ctx = node_side_question_context(&node_id, &question)?;

		let store = LearnStore::open_default()?;
		let _event = store.record_side_question(
			&node_id,
			None,
			&ctx.learner_question,
			&device,
			now_ms(),
		)?;

		if json_out {
			print_json(&ctx)?;
		} else {
			stencil_trace::outln!("Side Question Context (Разбор / concept) — {}", ctx.node_id);
			stencil_trace::outln!("Topic: {} [L{}] ({})", ctx.node_title, ctx.level, ctx.node_id);
			stencil_trace::outln!("Summary: {}", ctx.summary);
			stencil_trace::outln!("Formula: {}", ctx.formula);
			stencil_trace::outln!("Question: {}", ctx.learner_question);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_grade(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut node_id: Option<String> = None;
	let mut seed: Option<u64> = None;
	let mut mode = PracticeMode::Recall;
	let mut choice: Option<String> = None;
	let mut hint_rung: Option<u8> = None;
	let mut learn_mode = LearnMode::Practice;
	let mut confidence: Option<u8> = None;
	let mut thinking: Option<String> = None;
	let mut device = String::from("cli");

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--seed") {
			let val = take_opt_value("--seed", arg, &mut iter)?;
			seed = Some(
				val.parse()
					.map_err(|_| CliError::usage(format!("invalid --seed '{val}': expected u64")))?,
			);
		} else if matches_flag(arg, "--mode") {
			mode = parse_practice_mode(take_opt_value("--mode", arg, &mut iter)?)?;
		} else if matches_flag(arg, "--choice") {
			choice = Some(take_opt_value("--choice", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--hint-rung") {
			hint_rung = Some(parse_rung(take_opt_value("--hint-rung", arg, &mut iter)?)?);
		} else if matches_flag(arg, "--learn-mode") {
			learn_mode = parse_learn_mode(take_opt_value("--learn-mode", arg, &mut iter)?)?;
		} else if matches_flag(arg, "--confidence") {
			let val = take_opt_value("--confidence", arg, &mut iter)?;
			let c: u8 = val.parse().map_err(|_| {
				CliError::usage(format!("invalid --confidence '{val}': expected 0..=100"))
			})?;
			if c > 100 {
				return Err(CliError::usage(format!(
					"--confidence out of range: {c} (expected 0..=100)"
				)));
			}
			confidence = Some(c);
		} else if matches_flag(arg, "--thinking") {
			thinking = Some(take_opt_value("--thinking", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for grade: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for grade: {arg}")));
		}
	}

	let node_id = node_id.ok_or_else(|| CliError::usage("grade requires <node_id>"))?;
	let seed = seed.ok_or_else(|| CliError::usage("grade requires --seed <N>"))?;
	let choice = choice.ok_or_else(|| CliError::usage("grade requires --choice <id|idk>"))?;

	let variant = generate_variant(&node_id, seed, mode)?;
	let store = LearnStore::open_default()?;
	let now = now_ms();
	let (outcome, saved_drafts) = store.grade_variant_and_record(
		&variant.committed,
		&choice,
		hint_rung,
		learn_mode,
		&device,
		now,
	)?;

	let mut thinking_event_id = None;
	if let Some(raw_thinking) = thinking.as_deref() {
		let trimmed = raw_thinking.trim();
		if !trimmed.is_empty() {
			let annotated = if let Some(conf) = confidence {
				format!("[confidence={conf}%] {trimmed}")
			} else {
				trimmed.to_owned()
			};
			let ev = store.record_session_event(
				&node_id,
				SessionEventKind::ThinkingTrace {
					variant_id: Some(variant.committed.variant_id.clone()),
					text:       annotated,
				},
				&device,
				now.saturating_add(1),
			)?;
			thinking_event_id = Some(ev.event_id);
		}
	}

	if json_out {
		print_json(&json!({
			"variant_id": outcome.variant_id,
			"node_id": outcome.node_id,
			"seed": seed,
			"mode": mode,
			"learn_mode": learn_mode,
			"device_id": device,
			"selected_choice_id": outcome.selected_choice_id,
			"correct_choice_id": outcome.correct_choice_id,
			"correct_choice_label": outcome.correct_choice_label,
			"is_correct": outcome.is_correct,
			"is_idk": outcome.is_idk,
			"hint_rung_used": outcome.hint_rung_used,
			"confidence": confidence,
			"thinking_event_id": thinking_event_id,
			"exact_value": outcome.exact_value,
			"model_solution": outcome.model_solution,
			"feedback": outcome.feedback,
			"proposed_drafts": outcome.proposed_drafts,
			"saved_drafts": saved_drafts,
		}))?;
	} else {
		let verdict = if outcome.is_idk {
			"НЕ ЗНАЮ (зафиксировано без штрафа)"
		} else if outcome.is_correct {
			"ВЕРНО"
		} else {
			"НЕВЕРНО"
		};
		stencil_trace::outln!("{verdict} · {}", outcome.feedback);
		stencil_trace::outln!(
			"Correct choice: [{}] {}",
			outcome.correct_choice_id,
			outcome.correct_choice_label
		);
		stencil_trace::outln!("Solution: {}", outcome.model_solution);
		if !saved_drafts.is_empty() {
			stencil_trace::outln!("Draft cues proposed ({}):", saved_drafts.len());
			for d in &saved_drafts {
				stencil_trace::outln!("  {} — {}", d.draft_id, d.prompt);
			}
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_activate(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut node_id: Option<String> = None;
	let mut level: Option<u8> = None;
	let mut reason = String::from("manual");
	let mut device = String::from("cli");

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--node") {
			node_id = Some(take_opt_value("--node", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--level") {
			let val = take_opt_value("--level", arg, &mut iter)?;
			let lvl: u8 = val
				.parse()
				.map_err(|_| CliError::usage(format!("invalid --level '{val}': expected 0..=8")))?;
			if lvl > 8 {
				return Err(CliError::usage(format!("--level out of range: {lvl} (expected 0..=8)")));
			}
			level = Some(lvl);
		} else if matches_flag(arg, "--reason") {
			reason = take_opt_value("--reason", arg, &mut iter)?.to_owned();
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else {
			return Err(CliError::usage(format!("unknown argument for activate: {arg}")));
		}
	}

	if node_id.is_some() == level.is_some() {
		return Err(CliError::usage(
			"activate requires exactly one of --node <id> or --level <0..8>",
		));
	}

	let store = LearnStore::open_default()?;
	let now = now_ms();

	if let Some(id) = node_id {
		let schedule = store.activate_node(&id, &reason, &device, now)?;
		if json_out {
			print_json(&json!({
				"activated": [id],
				"reason": reason,
				"device_id": device,
				"schedule": schedule,
			}))?;
		} else {
			stencil_trace::outln!("Activated node {} (state={:?})", schedule.node_id, schedule.state);
		}
	} else if let Some(lvl) = level {
		let activated = store.activate_level(lvl, &device, now)?;
		let lvl_title = levels()
			.iter()
			.find(|l| l.level == lvl)
			.map_or("", |l| l.title.as_str());
		if json_out {
			print_json(&json!({
				"level": lvl,
				"level_title": lvl_title,
				"activated": activated,
				"device_id": device,
			}))?;
		} else {
			stencil_trace::outln!(
				"Activated level L{} ({}): {}",
				lvl,
				lvl_title,
				activated.join(", ")
			);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_due(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut limit: Option<usize> = None;
	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--limit") {
			let val = take_opt_value("--limit", arg, &mut iter)?;
			let n: usize = val
				.parse()
				.map_err(|_| CliError::usage(format!("invalid --limit '{val}': expected usize")))?;
			limit = Some(n);
		} else if matches_flag(arg, "--device") {
			let _ = take_opt_value("--device", arg, &mut iter)?;
		} else {
			return Err(CliError::usage(format!("unknown argument for due: {arg}")));
		}
	}

	let store = LearnStore::open_default()?;
	let now = now_ms();
	let all_due = store.due_cards(now)?;
	let due_total = all_due.len();
	let reviewed_today = store.reviewed_today_count(now)?;
	let cards: Vec<_> = match limit {
		Some(n) => all_due.into_iter().take(n).collect(),
		None => all_due,
	};

	if json_out {
		print_json(&json!({
			"due_total": due_total,
			"returned": cards.len(),
			"daily_goal": DEFAULT_DAILY_GOAL,
			"reviewed_today": reviewed_today,
			"cards": cards,
		}))?;
	} else {
		stencil_trace::outln!(
			"Due queue: {} card(s) (showing {}) · Today: {}/{}",
			due_total,
			cards.len(),
			reviewed_today,
			DEFAULT_DAILY_GOAL
		);
		for card in &cards {
			stencil_trace::outln!(
				"  [L{}] {} / {} ({:?}) — {}",
				card.level,
				card.node_id,
				card.cue_id,
				card.schedule.state,
				card.prompt
			);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_review(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut node_id: Option<String> = None;
	let mut cue_id: Option<String> = None;
	let mut rating: Option<Rating> = None;
	let mut unclear = false;
	let mut elapsed_ms: u64 = 0;
	let mut device = String::from("cli");

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if arg == "--unclear" {
			unclear = true;
		} else if matches_flag(arg, "--rating") {
			let val = take_opt_value("--rating", arg, &mut iter)?;
			rating = Some(Rating::parse_str(val).ok_or_else(|| {
				CliError::usage(format!(
					"invalid --rating '{val}': expected again|hard|good|easy"
				))
			})?);
		} else if matches_flag(arg, "--elapsed-ms") {
			let val = take_opt_value("--elapsed-ms", arg, &mut iter)?;
			elapsed_ms = val.parse().map_err(|_| {
				CliError::usage(format!("invalid --elapsed-ms '{val}': expected u64"))
			})?;
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else if matches_flag(arg, "--node") {
			node_id = Some(take_opt_value("--node", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--cue") {
			cue_id = Some(take_opt_value("--cue", arg, &mut iter)?.to_owned());
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for review: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else if cue_id.is_none() {
			cue_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for review: {arg}")));
		}
	}

	let node_id = node_id.ok_or_else(|| CliError::usage("review requires <node_id> <cue_id>"))?;
	let cue_id = cue_id.ok_or_else(|| CliError::usage("review requires <cue_id>"))?;
	if unclear == rating.is_some() {
		return Err(CliError::usage(
			"review requires exactly one of --rating <again|hard|good|easy> or --unclear",
		));
	}

	let store = LearnStore::open_default()?;
	let now = now_ms();
	let event = if unclear {
		ReviewEvent::flag_unclear(&node_id, &cue_id, now, &device, elapsed_ms)
	} else {
		ReviewEvent::graded(&node_id, &cue_id, rating.expect("checked"), now, &device, elapsed_ms)
	};
	let output = store.record_review(event.clone())?;
	crate::learn::g2_session::invalidate_idle_summary_cache();
	let reviewed_today = store.reviewed_today_count(now)?;
	let due_remaining = store.due_cards(now)?.len();

	if json_out {
		print_json(&json!({
			"event": event,
			"mutated": output.mutated,
			"retrievability": output.retrievability,
			"schedule": output.schedule,
			"reviewed_today": reviewed_today,
			"due_remaining": due_remaining,
		}))?;
	} else if unclear {
		stencil_trace::outln!(
			"Flagged cue {}/{} as UNCLEAR (FSRS-6 schedule unchanged; reps={})",
			node_id,
			cue_id,
			output.schedule.reps
		);
	} else {
		stencil_trace::outln!(
			"Recorded {:?} for {}/{} -> state={:?}, S={:.2}d, D={:.2}, reps={}, due_remaining={}",
			rating.expect("checked"),
			node_id,
			cue_id,
			output.schedule.state,
			output.schedule.stability,
			output.schedule.difficulty,
			output.schedule.reps,
			due_remaining
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_propose_cues(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut node_id: Option<String> = None;
	let mut status_filter: Option<Option<CueDraftStatus>> = None;
	let mut prompt_text: Option<String> = None;
	let mut answer_text: Option<String> = None;
	let mut trigger = String::from("manual_proposal");

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--status") {
			status_filter = Some(parse_draft_status(take_opt_value("--status", arg, &mut iter)?)?);
		} else if matches_flag(arg, "--prompt") {
			prompt_text = Some(take_opt_value("--prompt", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--answer") {
			answer_text = Some(take_opt_value("--answer", arg, &mut iter)?.to_owned());
		} else if matches_flag(arg, "--trigger") {
			trigger = take_opt_value("--trigger", arg, &mut iter)?.to_owned();
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for propose-cues: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for propose-cues: {arg}")));
		}
	}

	if let Some(ref id) = node_id
		&& find_node(id).is_none()
	{
		return Err(LearnError::UnknownNode(id.clone()).into());
	}

	let store = LearnStore::open_default()?;
	let mut created = None;
	if let Some(prompt) = prompt_text {
		let target_node = node_id
			.clone()
			.ok_or_else(|| CliError::usage("--prompt requires <node_id>"))?;
		let raw_answer = answer_text
			.ok_or_else(|| CliError::usage("--prompt also requires --answer \"<line1|line2>\""))?;
		let answer_lines: Vec<String> = raw_answer
			.split(['|', '\n'])
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty())
			.collect();
		let draft = store.propose_cue_draft(
			&CueDraftInput { node_id: target_node, prompt, answer_lines, trigger },
			now_ms(),
		)?;
		created = Some(draft);
	}

	let filter = status_filter.unwrap_or(None);
	let mut drafts = store.list_cue_drafts(filter)?;
	if let Some(ref id) = node_id {
		drafts.retain(|d| d.node_id == *id);
	}

	if json_out {
		print_json(&json!({
			"node_id": node_id,
			"count": drafts.len(),
			"created": created,
			"drafts": drafts,
		}))?;
	} else if drafts.is_empty() {
		stencil_trace::outln!("No cue drafts found.");
	} else {
		for d in &drafts {
			stencil_trace::outln!(
				"{} [{:?}] ({}) — {} [trigger={}]",
				d.draft_id,
				d.status,
				d.node_id,
				d.prompt,
				d.trigger
			);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_approve_cue(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut draft_id: Option<String> = None;
	for arg in args {
		if arg == "--json" {
			json_out = true;
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for approve-cue: {arg}")));
		} else if draft_id.is_none() {
			draft_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for approve-cue: {arg}")));
		}
	}
	let draft_id = draft_id.ok_or_else(|| CliError::usage("approve-cue requires <draft_id>"))?;
	let store = LearnStore::open_default()?;
	let cue = store.approve_cue_draft(&draft_id, now_ms())?;

	if json_out {
		print_json(&json!({
			"draft_id": draft_id,
			"approved": true,
			"cue": cue,
		}))?;
	} else {
		stencil_trace::outln!(
			"Approved {} -> active cue {} on {}",
			draft_id,
			cue.cue_id,
			cue.node_id
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_dismiss_cue(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut draft_id: Option<String> = None;
	for arg in args {
		if arg == "--json" {
			json_out = true;
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for dismiss-cue: {arg}")));
		} else if draft_id.is_none() {
			draft_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for dismiss-cue: {arg}")));
		}
	}
	let draft_id = draft_id.ok_or_else(|| CliError::usage("dismiss-cue requires <draft_id>"))?;
	let store = LearnStore::open_default()?;
	let draft = store.dismiss_cue_draft(&draft_id, now_ms())?;

	if json_out {
		print_json(&json!({
			"draft_id": draft.draft_id,
			"dismissed": true,
			"draft": draft,
		}))?;
	} else {
		stencil_trace::outln!("Dismissed draft cue {}", draft.draft_id);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_sync_events(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut source: Option<String> = None;
	for arg in args {
		if arg == "--json" {
			json_out = true;
		} else if arg == "-" {
			if source.is_none() {
				source = Some("-".to_owned());
			} else {
				return Err(CliError::usage("unexpected second source '-'"));
			}
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for sync-events: {arg}")));
		} else if source.is_none() {
			source = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for sync-events: {arg}")));
		}
	}
	let source = source.ok_or_else(|| CliError::usage("sync-events requires <file.jsonl | ->"))?;

	let content = if source == "-" {
		let mut buf = String::new();
		io::stdin()
			.read_to_string(&mut buf)
			.map_err(|e| CliError::runtime(format!("failed reading stdin: {e}")))?;
		buf
	} else {
		fs::read_to_string(&source)
			.map_err(|e| CliError::runtime(format!("failed reading '{source}': {e}")))?
	};

	let mut events = Vec::new();
	for (idx, raw_line) in content.lines().enumerate() {
		let line = raw_line.trim();
		if line.is_empty() {
			continue;
		}
		let ev: ReviewEvent = serde_json::from_str(line).map_err(|e| {
			CliError::usage(format!("invalid JSONL review event at line {}: {e}", idx + 1))
		})?;
		events.push(ev);
	}

	let store = LearnStore::open_default()?;
	let summary = store.merge_review_events(&events)?;
	crate::learn::g2_session::invalidate_idle_summary_cache();

	if json_out {
		print_json(&summary)?;
	} else {
		stencil_trace::outln!(
			"Synced review events: received={}, applied={}, duplicates_ignored={}, rebuilt={}",
			summary.received,
			summary.applied,
			summary.duplicates_ignored,
			summary.triggered_rebuild
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_export_canvas(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut out_path: Option<PathBuf> = None;
	let mut format = String::from("tern");

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--out") {
			out_path = Some(PathBuf::from(take_opt_value("--out", arg, &mut iter)?));
		} else if matches_flag(arg, "--format") {
			format = take_opt_value("--format", arg, &mut iter)?.to_ascii_lowercase();
			if !matches!(format.as_str(), "tern" | "stx") {
				return Err(CliError::usage(format!(
					"invalid --format '{format}': expected tern|stx"
				)));
			}
		} else {
			return Err(CliError::usage(format!("unknown argument for export-canvas: {arg}")));
		}
	}

	let store = LearnStore::open_default()?;
	let now = now_ms();
	let target_path = out_path.unwrap_or_else(|| {
		let file = if format == "stx" {
			"probability-map.stx"
		} else {
			"probability-map.terncanvas"
		};
		store.paths().canvas_dir().join(file)
	});

	if format == "stx" {
		let doc = export_stx_snapshot(&store, now)?;
		if let Some(parent) = target_path.parent()
			&& !parent.as_os_str().is_empty()
		{
			fs::create_dir_all(parent)
				.map_err(|e| CliError::runtime(format!("cannot create {}: {e}", parent.display())))?;
		}
		let mut bytes = serde_json::to_vec_pretty(&doc)
			.map_err(|e| CliError::runtime(format!("JSON encode failed: {e}")))?;
		bytes.push(b'\n');
		fs::write(&target_path, bytes)
			.map_err(|e| CliError::runtime(format!("write {} failed: {e}", target_path.display())))?;
		let shape_count = doc["snapshot"]["shapes"].as_array().map_or(0, Vec::len);
		if json_out {
			print_json(&json!({
				"path": target_path,
				"output_path": target_path,
				"format": "stx",
				"version": 3,
				"shape_count": shape_count,
			}))?;
		} else {
			stencil_trace::outln!(
				"Exported .stx knowledge map ({shape_count} shapes) -> {}",
				target_path.display()
			);
		}
	} else {
		let report = export_terncanvas(&store, &target_path, now)?;
		if json_out {
			print_json(&json!({
				"path": report.output_path,
				"output_path": report.output_path,
				"format": report.format,
				"version": report.version,
				"title": report.title,
				"node_count": report.node_count,
				"edge_count": report.edge_count,
				"edit_count": report.edit_count,
				"bounds": report.bounds,
			}))?;
		} else {
			stencil_trace::outln!(
				"Exported .terncanvas ({} nodes, {} edges) -> {}",
				report.node_count,
				report.edge_count,
				report.output_path.display()
			);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_backup(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut out_dir: Option<PathBuf> = None;

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--out") {
			out_dir = Some(PathBuf::from(take_opt_value("--out", arg, &mut iter)?));
		} else {
			return Err(CliError::usage(format!("unknown argument for backup: {arg}")));
		}
	}

	let store = LearnStore::open_default()?;
	let target_dir = out_dir.unwrap_or_else(|| {
		store
			.paths()
			.backups_dir()
			.join(format!("backup-{}", now_ms()))
	});
	let manifest = store.backup_snapshot(&target_dir)?;

	if json_out {
		print_json(&manifest)?;
	} else {
		stencil_trace::outln!(
			"Backup snapshot created ({} files) -> {}",
			manifest.files_sha256.len(),
			manifest.snapshot_dir.display()
		);
	}
	Ok(ExitCode::SUCCESS)
}

fn resolve_lab_binary() -> PathBuf {
	if let Some(custom) = std::env::var_os("TERN_LEARN_LAB_BIN")
		&& !custom.is_empty()
	{
		return PathBuf::from(custom);
	}
	let preferred = PathBuf::from(DEFAULT_LAB_BIN);
	if preferred.is_file() {
		return preferred;
	}
	if let Some(home) = std::env::var_os("HOME") {
		let candidate = PathBuf::from(home).join(".local/bin/lab");
		if candidate.is_file() {
			return candidate;
		}
	}
	preferred
}

fn cmd_lab_run(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut print_only = false;
	let mut timeout_secs: u32 = 60;
	let mut device = String::from("cli");
	let mut node_id: Option<String> = None;

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if arg == "--print-only" {
			print_only = true;
		} else if matches_flag(arg, "--timeout") {
			let val = take_opt_value("--timeout", arg, &mut iter)?;
			timeout_secs = val.parse().map_err(|_| {
				CliError::usage(format!("invalid --timeout '{val}': expected seconds (1..=600)"))
			})?;
			if timeout_secs == 0 || timeout_secs > 600 {
				return Err(CliError::usage("--timeout must be between 1 and 600 seconds"));
			}
		} else if matches_flag(arg, "--device") {
			device = take_opt_value("--device", arg, &mut iter)?.to_owned();
		} else if arg.starts_with('-') {
			return Err(CliError::usage(format!("unknown flag for lab-run: {arg}")));
		} else if node_id.is_none() {
			node_id = Some(arg.clone());
		} else {
			return Err(CliError::usage(format!("unexpected argument for lab-run: {arg}")));
		}
	}

	let node_id = node_id.ok_or_else(|| CliError::usage("lab-run requires <node_id>"))?;
	let node = find_node(&node_id).ok_or_else(|| LearnError::UnknownNode(node_id.clone()))?;
	let default_eval = node.lab_model.evaluate(&node.lab_model.default_params());
	let lab_bin = resolve_lab_binary();

	if print_only {
		if json_out {
			print_json(&json!({
				"node_id": node.id,
				"title": node.title,
				"print_only": true,
				"sandbox_bin": lab_bin,
				"python_lab": node.python_lab,
				"default_evaluation": default_eval,
			}))?;
		} else {
			stencil_trace::outln!("{}", node.python_lab);
		}
		return Ok(ExitCode::SUCCESS);
	}

	// SECURITY INVARIANT: NEVER execute Python bare on host — strictly require
	// isolated sandbox execution through `~/.local/bin/lab` (`bwrap --unshare-all`).
	if !lab_bin.is_file() {
		return Err(CliError::runtime(format!(
			"sandbox binary not found at {} (refusing bare host execution; pass --print-only to inspect the script)",
			lab_bin.display()
		)));
	}

	let staging_dir = std::env::temp_dir().join(format!(
		"tern-learn-lab-{}-{}-{}",
		node.id,
		std::process::id(),
		now_ms()
	));
	fs::create_dir_all(&staging_dir)
		.map_err(|e| CliError::runtime(format!("failed to create lab staging dir: {e}")))?;
	let script_path = staging_dir.join("lab.py");
	fs::write(&script_path, &node.python_lab)
		.map_err(|e| CliError::runtime(format!("failed to write lab.py: {e}")))?;

	let output = Command::new(&lab_bin)
		.args(["explore"])
		.arg(&staging_dir)
		.args(["--exec", "python3 lab.py", "--timeout"])
		.arg(timeout_secs.to_string())
		.args(["--quiet", "--json"])
		.output();
	let _ = fs::remove_dir_all(&staging_dir);

	let output = output.map_err(|e| {
		CliError::runtime(format!("failed to launch sandbox {}: {e}", lab_bin.display()))
	})?;
	let stdout_str = String::from_utf8_lossy(&output.stdout).trim().to_owned();
	let stderr_str = String::from_utf8_lossy(&output.stderr).trim().to_owned();
	let sandbox_json: Option<Value> = serde_json::from_str(&stdout_str).ok();
	let guest_stdout = sandbox_json
		.as_ref()
		.and_then(|v| v.get("stdout_log").and_then(Value::as_str))
		.and_then(|p| fs::read_to_string(Path::new(p)).ok());

	let store = LearnStore::open_default()?;
	if output.status.success() {
		let _ = store.record_session_event(
			&node.id,
			SessionEventKind::LabRun {
				params:        default_eval.params.clone(),
				primary_value: default_eval.primary_value,
			},
			&device,
			now_ms(),
		);
	}

	if json_out {
		print_json(&json!({
			"node_id": node.id,
			"title": node.title,
			"print_only": false,
			"sandbox_bin": lab_bin,
			"success": output.status.success(),
			"exit_code": output.status.code(),
			"sandbox_summary": sandbox_json,
			"guest_stdout": guest_stdout,
			"stderr": stderr_str,
			"default_evaluation": default_eval,
		}))?;
	} else {
		if let Some(out) = guest_stdout {
			stencil_trace::outln!("{}", out.trim_end());
		} else if !stdout_str.is_empty() {
			stencil_trace::outln!("{stdout_str}");
		}
		if !output.status.success() && !stderr_str.is_empty() {
			stencil_trace::errln!("{stderr_str}");
		}
	}

	if output.status.success() {
		Ok(ExitCode::SUCCESS)
	} else {
		Ok(ExitCode::from(1))
	}
}

fn cmd_friction(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut config = FrictionConfig::default();

	let mut iter = args.iter();
	while let Some(arg) = iter.next() {
		if arg == "--json" {
			json_out = true;
		} else if matches_flag(arg, "--since-ms") {
			let val = take_opt_value("--since-ms", arg, &mut iter)?;
			config.since_ms = Some(val.parse().map_err(|_| {
				CliError::usage(format!("invalid --since-ms '{val}': expected i64"))
			})?);
		} else if matches_flag(arg, "--threshold") {
			let val = take_opt_value("--threshold", arg, &mut iter)?;
			config.friction_threshold = val.parse().map_err(|_| {
				CliError::usage(format!("invalid --threshold '{val}': expected u32"))
			})?;
		} else if matches_flag(arg, "--razbor-turns") {
			let val = take_opt_value("--razbor-turns", arg, &mut iter)?;
			config.razbor_stall_turns = val.parse().map_err(|_| {
				CliError::usage(format!("invalid --razbor-turns '{val}': expected u32"))
			})?;
		} else {
			return Err(CliError::usage(format!("unknown argument for friction: {arg}")));
		}
	}

	// Strictly read-only: scans JSONL logs without writer.lock or fsrs.sqlite.
	let report = scan_friction_default(config)?;

	if json_out {
		print_json(&report)?;
	} else {
		stencil_trace::outln!(
			"Friction scan (read-only): {} session + {} review events ({} triggered nodes)",
			report.session_events_seen,
			report.review_events_seen,
			report.triggered_nodes.len()
		);
		for node in &report.nodes {
			let flag = if node.triggered { "TRIGGERED" } else { "ok" };
			stencil_trace::outln!(
				"  [{flag}] {} — friction={} (side_q={} [seedless={}], idk={}, hint_r3+={}, unclear={}), razbor_turns={}, attempts={}",
				node.node_id,
				node.total_friction_signals,
				node.side_questions,
				node.seedless_side_questions,
				node.idk_count,
				node.deep_hints,
				node.flag_unclear,
				node.razbor_turns,
				node.check_attempts.saturating_add(node.practice_attempts)
			);
		}
	}
	Ok(ExitCode::SUCCESS)
}

fn cmd_doctor(args: &[String]) -> CliResult<ExitCode> {
	let mut json_out = false;
	let mut rebuild = false;
	for arg in args {
		if arg == "--json" {
			json_out = true;
		} else if arg == "--rebuild" {
			rebuild = true;
		} else {
			return Err(CliError::usage(format!("unknown argument for doctor: {arg}")));
		}
	}

	let store = LearnStore::open_default()?;
	if rebuild {
		store.rebuild_index()?;
	}
	let report = store.doctor()?;

	if json_out {
		print_json(&json!({
			"rebuilt": rebuild,
			"healthy": report.healthy,
			"sqlite_integrity": report.sqlite_integrity,
			"curriculum_nodes": report.curriculum_nodes,
			"jsonl_session_events": report.jsonl_session_events,
			"jsonl_review_events": report.jsonl_review_events,
			"sqlite_checkpoint_events": report.sqlite_checkpoint_events,
			"all_cues_g2_valid": report.all_cues_g2_valid,
			"issues": report.issues,
		}))?;
	} else {
		stencil_trace::outln!(
			"Doctor: {} | SQLite: {} | Nodes: {} | Events: {} session + {} review (checkpoints: {}) | G2 cues valid: {}",
			if report.healthy { "HEALTHY" } else { "UNHEALTHY" },
			report.sqlite_integrity,
			report.curriculum_nodes,
			report.jsonl_session_events,
			report.jsonl_review_events,
			report.sqlite_checkpoint_events,
			report.all_cues_g2_valid
		);
		for issue in &report.issues {
			stencil_trace::outln!("  ! {issue}");
		}
	}

	if report.healthy {
		Ok(ExitCode::SUCCESS)
	} else {
		Ok(ExitCode::from(1))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn mode_and_rung_parsers_validate_bounds() {
		assert_eq!(parse_learn_mode("razbor").unwrap(), LearnMode::Razbor);
		assert_eq!(parse_learn_mode("Разбор").unwrap(), LearnMode::Razbor);
		assert_eq!(parse_learn_mode("predict").unwrap(), LearnMode::Predict);
		assert_eq!(parse_learn_mode("practice").unwrap(), LearnMode::Practice);
		assert_eq!(parse_learn_mode("review").unwrap(), LearnMode::Review);
		assert!(parse_learn_mode("unknown").is_err());

		assert_eq!(parse_practice_mode("discrimination").unwrap(), PracticeMode::Discrimination);
		assert!(parse_practice_mode("invalid").is_err());

		assert_eq!(parse_rung("0").unwrap(), 0);
		assert_eq!(parse_rung("R3").unwrap(), 3);
		assert_eq!(parse_rung("5").unwrap(), 5);
		assert!(parse_rung("6").is_err());
		assert!(parse_rung("-1").is_err());
	}

	#[test]
	fn help_subcommand_and_flags_succeed_cleanly() {
		assert_eq!(run(&["--help".to_owned()]), ExitCode::SUCCESS);
		assert_eq!(run(&["status".to_owned(), "--help".to_owned()]), ExitCode::SUCCESS);
		assert_eq!(run(&["unknown-cmd".to_owned()]), ExitCode::from(2));
	}
}
