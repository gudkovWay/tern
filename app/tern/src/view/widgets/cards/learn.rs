//! The Tern Learn widget's hover card in `#widgetbar`:
//! shows live FSRS-6 due count, soft daily goal progress (`N / 6 сегодня`),
//! active topic, and a button to open or focus Tern Learn.

use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{super::draw::Act, Card, Cx};
use crate::{
	view::{
		commands::Command,
		learn::{self, state::LearnBadgeSummary},
	},
	widgets::Builtin,
};

/// The Tern Learn widget's hover card.
pub fn card() -> Box<dyn Card> {
	Box::new(LearnCard::default())
}

#[derive(Default)]
struct LearnCard {
	model: LearnBadgeSummary,
}

impl Card for LearnCard {
	fn read(&mut self, _cx: &Cx<'_>) -> bool {
		let next = learn::widget_summary();
		let changed = next != self.model;
		self.model = next;
		changed
	}

	fn paint(&mut self, doc: &mut Document, body: NodeId) {
		let m = &self.model;
		let hero = if m.due_count > 0 {
			format!("{} к повтору", m.due_count)
		} else {
			String::from("Очередь пуста")
		};
		let goal = format!("{} / {} сегодня", m.reviewed_today, m.daily_goal);
		let topic = if m.next_topic.is_empty() {
			String::from("Вероятность и статистика")
		} else {
			format!("{} · {}", m.next_level_code, m.next_topic)
		};
		ui!(patch doc, body =>
			<div>
				<div class="wgc-head">
					<span class="wgc-ico" aria-hidden="true"><i:{Builtin::Learn.icon()}/></span>
					<span class="wgc-title">"Tern Learn · Учёба"</span>
				</div>
				<div class="wgc-hero">
					<span class="wgc-num">{hero.as_str()}</span>
					<span class="wgc-cap">{goal.as_str()}</span>
				</div>
				<div class="wgc-sec">
					<div class="wgc-cap">{topic.as_str()}</div>
				</div>
				<div class="wgc-foot">
					<span class="wgc-hint"/>
					<button class="wgc-btn" type="button"
						on:click={|doc, ev| {
							ev.stop();
							crate::view::defer(doc, |app| {
								super::close(app);
								super::super::act(
									app,
									&Act::Command(Command::NewLearnBlock.id().to_owned()),
								);
							});
						}}>
						<i:brain/>"Открыть Учёбу"
					</button>
				</div>
			</div>
		);
	}
}
