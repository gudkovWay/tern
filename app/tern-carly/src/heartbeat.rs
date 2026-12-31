//! The heartbeat: a periodic turn in which Carly goes through
//! `HEARTBEAT.md` and speaks up only when something needs the user.
//!
//! openclaw's contract: a reply that is just [`ACK`] (or [`NO_REPLY`]), or
//! that carries one at its start or end with at most [`ACK_SLACK`]
//! characters beside it, is an all-clear and stays silent; anything else is
//! an alert. Scheduling and run history belong to the task store.

use std::{fmt::Write as _, time::Duration};

use crate::schedule::DelegationTask;

/// The all-clear reply.
pub const ACK: &str = "HEARTBEAT_OK";

/// The other silent reply (also what a memory flush ends with).
pub const NO_REPLY: &str = "NO_REPLY";

/// Most characters an all-clear may carry beside [`ACK`].
pub const ACK_SLACK: usize = 300;

/// The default interval.
pub const DEFAULT_EVERY: Duration = Duration::from_mins(30);

/// The heartbeat's prompt for `checklist` (`HEARTBEAT.md`).
pub fn prompt(checklist: &str) -> String {
	format!(
		"[heartbeat] Go through the checklist below against the current state of Tern (read the \
		 blocks it concerns). Recurring checks only; don't revive old tasks from earlier \
		 conversations. If nothing needs the user's attention, reply exactly {ACK}. Otherwise reply \
		 with only the alert, one or two short sentences, and no \
		 {ACK}.\n\n<checklist>\n{checklist}\n</checklist>"
	)
}

/// Formats active durable delegations for inclusion in a heartbeat turn.
pub fn format_delegations_checklist(delegations: &[DelegationTask]) -> String {
	let active: Vec<&DelegationTask> = delegations
		.iter()
		.filter(|item| !item.state.is_terminal())
		.collect();
	if active.is_empty() {
		return String::new();
	}
	let mut out = String::from(
		"\n\n<active_delegations>\nCheck each active durable delegation below against its live \
		 target session using `inspect` / `read_block` and update it via `delegations`.\n\
		 Rules:\n\
		 - NEVER spawn a duplicate agent if a matching live session already exists.\n\
		 - NEVER mark a delegation `done` unless its `done_criteria` is actually verified (pass `verified: true`).\n\
		 - Emit a concise G2-ready summary only on a real state transition (`needs_input`, `failed`, or verified `done`).\n",
	);
	for item in active {
		let _ = write!(
			out,
			"- #{} [{}] target={}",
			item.id.0,
			item.state.label_ru(),
			item.target_label
		);
		if let Some(pane) = item.target_pane {
			let _ = write!(out, " (pane {pane})");
		}
		if let Some(session_id) = &item.target_session_id {
			let _ = write!(out, " (session {session_id})");
		}
		let _ = write!(out, " · goal: {}", item.goal);
		if !item.done_criteria.trim().is_empty() {
			let _ = write!(out, " · done_criteria: {}", item.done_criteria);
		}
		out.push('\n');
	}
	out.push_str("</active_delegations>");
	out
}

/// Heartbeat prompt when `HEARTBEAT.md` is empty but active durable delegations
/// still need background continuity checks.
pub fn prompt_delegations_only(delegations_block: &str) -> String {
	format!(
		"[heartbeat] Check the active durable delegations below against live Tern sessions. \
		 Update their status via `delegations`. NEVER spawn duplicate agents and NEVER mark \
		 `done` before `done_criteria` is verified. If nothing changed state or needs the user's \
		 attention, reply exactly {ACK}. Otherwise reply with one concise G2-ready sentence and \
		 no {ACK}.{delegations_block}"
	)
}

/// Heartbeat prompt combining `HEARTBEAT.md` and active durable delegations.
pub fn prompt_with_delegations(checklist: &str, delegations: &[DelegationTask]) -> String {
	let block = format_delegations_checklist(delegations);
	if checklist.trim().is_empty() {
		if block.is_empty() {
			return String::new();
		}
		return prompt_delegations_only(&block);
	}
	let mut out = prompt(checklist);
	out.push_str(&block);
	out
}

/// Whether `reply` is an all-clear (see the module docs).
pub fn is_ack(reply: &str) -> bool {
	let reply = reply.trim();
	if reply.is_empty() || reply == NO_REPLY {
		return true;
	}
	let rest = if let Some(rest) = reply.strip_prefix(ACK) {
		rest
	} else if let Some(rest) = reply.strip_suffix(ACK) {
		rest
	} else {
		return false;
	};
	rest.trim().chars().count() <= ACK_SLACK
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn acks_are_silent_and_alerts_are_not() {
		for silent in [
			"HEARTBEAT_OK",
			"  NO_REPLY ",
			"",
			"HEARTBEAT_OK — all builds green.",
			"Nothing new. HEARTBEAT_OK",
		] {
			assert!(is_ack(silent), "{silent:?} is an all-clear");
		}
		for alert in [
			"The release build in tab 2 failed: missing symbol `foo`.",
			"Build failed. HEARTBEAT_OK is not the answer here, the tests in `cargo` broke",
			&format!("HEARTBEAT_OK {}", "x".repeat(ACK_SLACK + 1)),
		] {
			assert!(!is_ack(alert), "{alert:?} is an alert");
		}
	}

	#[test]
	fn heartbeat_includes_active_delegations_only_and_enforces_rules() {
		use crate::schedule::{DelegationContext, DelegationId, DelegationState};

		let working = DelegationTask {
			id:                  DelegationId(1),
			target_session_id:   Some(String::from("omp:astra")),
			target_pane:         Some(12),
			target_label:        String::from("Astra"),
			goal:                String::from("Verify G2 menu return"),
			done_criteria:       String::from("lens.test.ts passes"),
			created_at:          jiff::Timestamp::UNIX_EPOCH,
			last_checked_at:     None,
			state:               DelegationState::Working,
			last_notified_state: None,
			verified:            false,
			summary:             String::new(),
			source_context:      DelegationContext::default(),
		};
		let done = DelegationTask {
			id: DelegationId(2),
			state: DelegationState::Done,
			verified: true,
			..working.clone()
		};
		let text = prompt_with_delegations("", &[working, done]);
		assert!(text.contains("<active_delegations>"), "{text}");
		assert!(text.contains("#1 [Работает] target=Astra (pane 12)"), "{text}");
		assert!(!text.contains("#2"), "terminal delegations must be omitted: {text}");
		assert!(text.contains("NEVER spawn a duplicate agent"), "{text}");
		assert!(text.contains("done_criteria"), "{text}");
	}
}
