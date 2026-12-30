use stencil_ui::{Document, NodeId, css::Length, ui};
use tern_icons::Icon;

use super::{Action, Click, Model, clock, flag, mute_label};

pub(super) fn desktop(doc: &mut Document, root: NodeId, m: &Model, prefs: bool) {
	ui!(retain doc, root =>
		<div class="g2-content">
			<div class="g2-head">
				<button type="button" class="g2-tab" disabled={!prefs} aria-pressed={flag(!prefs)} on:click={Click::Call}>
					<i:sparkle/>"Carly"
				</button>
				<button type="button" class="g2-tab" disabled={prefs} aria-pressed={flag(prefs)} on:click={Click::Settings}>
					<i:gear/>"Even G2 и голос"
				</button>
				<button class="g2-close" type="button" aria-label="Закрыть" on:click={Click::Close}><i:x/></button>
			</div>
			if prefs {
				{|doc, parent| settings(doc, parent, m, false)}
			} else {
				{|doc, parent| call(doc, parent, m, false)}
				if m.live || !m.online {
					{|doc, parent| controls(doc, parent, m, false)}
				}
			}
		</div>
	);
}

pub(super) fn controls(doc: &mut Document, parent: NodeId, m: &Model, phone: bool) -> NodeId {
	ui!(retain doc, parent =>
		<div class="g2-controls">
			if m.live {
				<button class="g2-key g2-mic tp-press" class:off={m.muted} type="button"
					aria-label={mute_label(m.muted)} title={mute_label(m.muted)} aria-pressed={flag(m.muted)}
					on:click={Click::Act(Action::Mute(!m.muted))}><i:mic/>{if m.muted { "Вкл." } else { "Выкл." }}</button>
				if phone || m.online {
					<button class="g2-key tp-press" type="button" disabled={!m.speaking}
						on:click={Click::Act(Action::Silence)}>"Перебить"</button>
				}
				<button class="g2-key g2-end tp-press" type="button" aria-label="Завершить звонок"
					on:click={Click::Act(Action::End)}>"Отбой"</button>
			} else {
				<button class="g2-key g2-start tp-press" type="button" on:click={Click::Act(Action::Start)}>
					<i:mic/>{if phone { "Начать звонок" } else { "Начать звонок на ПК" }}
				</button>
			}
		</div>
	)
}

fn status(m: &Model) -> &str {
	// A pairing response may also set a human-readable status. Never echo
	// the code into the call, the desktop or the Attention row.
	if !m.pin.is_empty() && m.status.contains(m.pin.as_str()) {
		"Код доступен в настройках на телефоне"
	} else {
		&m.status
	}
}

pub(super) fn call(doc: &mut Document, parent: NodeId, m: &Model, phone: bool) -> NodeId {
	let show = phone || (!m.online && !m.sensitive) || m.mirror;
	let state = status(m);
	// An empty queue repeats the phone header on the lens.
	let lens_clock = phone && m.list && m.waiting == 0;
	let spoken_page = phone
		&& !lens_clock
		&& !m.answer.is_empty()
		&& (m.answer == m.title
			|| m.answer.lines().eq(m.lines.iter().map(String::as_str))
			|| (m.choices > 0
				&& !m.review
				&& m
					.answer
					.strip_prefix(m.title.as_str())
					.and_then(|s| s.strip_prefix(" · "))
					.is_some_and(|said| {
						said.split(" · ").eq(
							m.lines
								.iter()
								.filter_map(|line| line.split_once(" · ").map(|(_, label)| label)),
						)
					})));
	ui!(retain doc, parent =>
		<div class="g2-panel">
			<div class="g2-head">
				<span class="g2-orbit" class:on={m.live && !m.muted}><i:sparkle/></span>
				<div class="g2-who">
					<span class="g2-title">"Carly" if m.live && !m.target.is_empty() { " · "{&m.target} }</span>
					if !m.route.is_empty() { <span class="g2-sub">{&m.route}</span> }
				</div>
				if m.live { <span class="g2-clock">{clock(m.elapsed_sec)}</span> }
				if phone {
					<button class="g2-key g2-gear tp-press" type="button" aria-label="Even G2 и голос"
						on:click={Click::Settings}><i:gear/></button>
				}
			</div>
			if m.live && m.muted { <span class="g2-muted">"Микрофон выключен"</span> }
			if m.live && !m.muted && m.recording {
				<div class="g2-meter" aria-hidden="true"><div style:width={Length::Percent(f32::from(m.level.min(100)))}/></div>
			}
			if !state.is_empty() && !(m.live && m.muted && state == "Микрофон выключен") {
				<span class="g2-state" role="status">{state}</span>
			}
			if !m.live {
				<p class="g2-copy">"Скажи, кому передать задачу, или спроси: «Кто ждёт ответа?»"</p>
				if phone {
					<p class="g2-sub">"Экран можно погасить. В наушниках Carly отвечает голосом, без них — текстом на телефоне и в очках."</p>
					if !m.online { <p class="g2-sub">"Подключи компьютер в Tern для работы с агентами."</p> }
				} else {
					<p class="g2-sub">"Для звонка с телефона открой Внимание → Звонок в Tern на телефоне."</p>
				}
			} else {
				if show && !m.transcript.is_empty() { <p class="g2-said">{&m.transcript}</p> }
				if show && !m.answer.is_empty() && !spoken_page { <p class="g2-copy">{&m.answer}</p> }
				if phone || !m.lens || !m.wearing {
					if show && !lens_clock && (!m.title.is_empty() || !m.lines.is_empty()) {
						<div class="g2-page">
							if !m.title.is_empty() { <span class="g2-title">{&m.title}</span> }
							for (i, line) in m.lines.iter().enumerate(), key = i {
								<div class="g2-row" class:cursor={line.starts_with('›')}>
									if let Some(click) = row_click(m, i) {
										<button type="button" class="g2-pick" on:click={click}>{line}</button>
									} else {
										<span>{line}</span>
									}
								</div>
							}
						</div>
					}
				} else {
					{|doc, parent| projection(doc, parent, m)}
				}
				if show {
					{|doc, parent| navigation(doc, parent, m)}
				} else {
					<button class="g2-key" type="button" on:click={Click::Settings}>"Настроить показ на ПК"</button>
				}
			}
		</div>
	)
}

// The lens carries a four-row page, and agent labels (A1, A2…) aren't
// question ordinals. Only the cursor-bearing list and option pages have
// tappable rows. Never send arbitrary text from a row as a command.
fn row_click(m: &Model, i: usize) -> Option<Click> {
	if m.waiting == 0 || !m.lines.iter().any(|line| line.starts_with('›')) {
		return None;
	}
	let line = m.lines.get(i)?.trim_start_matches(['›', ' ']);
	let index = m.page.checked_sub(1)?.checked_mul(4)?.checked_add(i + 1)?;
	if m.list && line.starts_with('A') {
		return Some(Click::Question(index));
	}
	if m.review || index > m.choices {
		return None;
	}
	let (number, _) = line.split_once(" · ")?;
	(number.parse::<usize>() == Ok(index)).then_some(Click::Option(index))
}

fn navigation(doc: &mut Document, parent: NodeId, m: &Model) -> NodeId {
	let review = m.review;
	let queue = m.waiting > 0;
	let pages = m.pages > 1;
	ui!(retain doc, parent =>
		<div class="g2-nav">
			if review {
				<button type="button" class="g2-key g2-start" on:click={Click::Command("подтвердить")}>"Подтвердить"</button>
			}
			if pages || (!review && queue) {
				<div class="g2-step">
					<button type="button" class="g2-key" aria-label="Вверх" on:click={Click::Command("вверх")}><i:arrow-up/></button>
					if pages { <span class="g2-sub">{m.page}" / "{m.pages}</span> }
					<button type="button" class="g2-key" aria-label="Вниз" on:click={Click::Command("вниз")}><i:arrow-down/></button>
					if !review && (m.list || m.choices > 0) {
						<button type="button" class="g2-key g2-open" on:click={Click::Command("открыть")}>"Открыть"</button>
					}
				</div>
			}
			<div class="g2-wrap">
				if !m.list {
					<button type="button" class="g2-key" on:click={Click::Command("назад")}>"Назад"</button>
					<button type="button" class="g2-key" on:click={Click::Command("очередь")}>"Очередь · "{m.waiting}</button>
				}
				if queue && !review {
					<button type="button" class="g2-key" on:click={Click::Command("расскажи про первый вопрос")}>"Первый вопрос"</button>
					<button type="button" class="g2-key" on:click={Click::Command("варианты")}>"Варианты"</button>
				}
			</div>
			<div class="g2-wrap">
				if queue {
					<button type="button" class="g2-key" on:click={Click::Command("на что это повлияет")}>"Объяснить"</button>
				}
				if !m.list {
					<button type="button" class="g2-key" on:click={Click::Command("покажи цитату")}>"Цитата"</button>
					<button type="button" class="g2-key" on:click={Click::Command("весь ответ")}>"Весь текст"</button>
				}
				<button type="button" class="g2-key" on:click={Click::Command("что изменилось")}>"Что изменилось?"</button>
				<button type="button" class="g2-key" on:click={Click::Command("история")}>"История"</button>
			</div>
			<div class="g2-wrap">
				if queue {
					<button type="button" class="g2-key" on:click={Click::Command("отложить")}>"Отложить"</button>
					if m.waiting > 1 {
						<button type="button" class="g2-key" on:click={Click::Command("отложить все")}>"Отложить все"</button>
					}
					<button type="button" class="g2-key" on:click={Click::Command("закладка")}>"Закладка"</button>
				}
				<button type="button" class="g2-key" on:click={Click::Command("к закладке")}>"К закладке"</button>
				<button type="button" class="g2-key" on:click={Click::Command("статус ответа")}>"Статус ответа"</button>
			</div>
		</div>
	)
}

fn projection(doc: &mut Document, parent: NodeId, m: &Model) -> NodeId {
	ui!(retain doc, parent =>
		<div class="g2-projection">
			if !m.mirror {
				<span class="g2-sub">"Показ на ПК выключен"</span>
			} else if !m.lens || !m.wearing || (m.sensitive && !m.live) || (m.title.is_empty() && m.lines.is_empty()) {
				<span class="g2-sub">"Нет проекции"</span>
			} else {
				<svg class="g2-lens" viewBox="0 0 576 288" role="img" aria-label="Проекция Even G2">
					<text class="g2-caption" x="20" y="42">{&m.title}</text>
					for (i, line) in m.lines.iter().enumerate(), key = i {
						<text class="g2-pixel" x="20" y={(92 + 46 * i).to_string()}>{line}</text>
					}
				</svg>
				<span class="g2-sub">"Even G2 · 576 × 288"</span>
			}
		</div>
	)
}

fn switches<const N: usize>(
	doc: &mut Document,
	parent: NodeId,
	available: bool,
	rows: [(&str, bool, Action); N],
) -> NodeId {
	ui!(retain doc, parent =>
		<div class="g2-group">
			for (i, (label, value, action)) in rows.into_iter().enumerate(), key = i {
				<button type="button" role="switch" class="g2-switch ps-row tp-press" disabled={!available}
					aria-checked={flag(value)} on:click={Click::Act(action)}>
					<span class="ps-lbl">{label}</span><span class="ps-sw" aria-hidden="true"><i/></span>
				</button>
			}
		</div>
	)
}

pub(super) fn settings(doc: &mut Document, parent: NodeId, m: &Model, phone: bool) -> NodeId {
	let state = status(m);
	ui!(retain doc, parent =>
		<div class="g2-panel">
			<div class="g2-head">
				<span class="g2-title">"Even G2"</span>
				if !m.wear.is_empty() { <span class="g2-sub">{&m.wear}</span> }
			</div>
			if !state.is_empty() { <span class="g2-state" role="status">{state}</span> }
			if !phone { {|doc, parent| projection(doc, parent, m)} }
			<div>
				{|doc, parent| switches(doc, parent, phone || m.online, [
					("Текст на линзах", m.lens, Action::Lens(!m.lens)),
					("Показ на ПК", m.mirror, Action::Mirror(!m.mirror)),
				])}
			</div>
			if phone {
				<div class="g2-group g2-pair">
					<span class="g2-title">"Плагин Even G2"</span>
					<p class="g2-sub">"Получи код. Открой Tern в Even Hub и введи шесть цифр. Для первого запуска отсканируй QR в Even Hub."</p>
					if !m.pin.is_empty() { <span class="g2-code">{&m.pin}</span> }
					<div class="g2-wrap">
						<button type="button" class="g2-key" on:click={Click::Act(Action::Pair)}>
							{if m.pin.is_empty() { "Получить код" } else { "Новый код" }}
						</button>
						<button type="button" class="g2-key g2-end" on:click={Click::Act(Action::Unpair)}>"Отвязать"</button>
					</div>
				</div>
			} else if !m.online {
				<p class="g2-sub">"Телефон не подключён. Для сопряжения открой на телефоне Внимание → Звонок → Even G2 и голос."</p>
			}
			<span class="g2-title">"Сигнал"</span>
			<div>
				{|doc, parent| switches(doc, parent, phone || m.online, [
					("Сигнал о вопросах", m.signals, Action::Signals(!m.signals)),
					("Не беспокоить", m.dnd, Action::Dnd(!m.dnd)),
				])}
			</div>
			if !m.next_signal.is_empty() { <p class="g2-sub">"Следующий сигнал · "{&m.next_signal}</p> }
			<button type="button" class="g2-key" disabled={!phone && !m.online} on:click={Click::Act(Action::TestSignal)}>"Пробный сигнал"</button>
			<span class="g2-title">"Голос"</span>
			<div>
				{|doc, parent| switches(doc, parent, phone || m.online, [
					("Озвучивать в наушниках", m.voice, Action::Voice(!m.voice)),
				])}
			</div>
			if !m.route.is_empty() { <p class="g2-sub">{&m.route}</p> }
			if m.live && m.voice && m.headset {
				<div class="g2-step">
					<button type="button" class="g2-key" aria-label="Тише" on:click={Click::Act(Action::Volume(-1))}>"−"</button>
					<span>"Громкость"</span>
					<button type="button" class="g2-key" aria-label="Громче" on:click={Click::Act(Action::Volume(1))}>"+"</button>
				</div>
			}
			if phone {
				<div class="g2-group g2-pair">
					<span class="g2-title">"Hey Even · Сводка"</span>
					<p class="g2-sub">"Без звонка: сколько агентов ждут ответа. В Even AI → Custom agent укажи имя Carly, адрес и токен. Тексты чатов не передаются."</p>
					if !m.lens { <p class="g2-sub">"Сначала включи «Текст на линзах»."</p> }
					if !m.summary_notice.is_empty() { <span class="g2-state" role="status">{&m.summary_notice}</span> }
					<div class="g2-wrap">
						<button type="button" class="g2-key" on:click={Click::Act(Action::SummaryUrl)}>"Копировать адрес"</button>
						<button type="button" class="g2-key g2-token" disabled={!m.lens} on:click={Click::Act(Action::SummaryKey(true))}>
							{if m.summary_enabled { "Заменить токен" } else { "Создать и скопировать токен" }}
						</button>
						if m.summary_enabled {
							<button type="button" class="g2-key g2-end" on:click={Click::Act(Action::SummaryKey(false))}>"Отозвать токен"</button>
						}
					</div>
				</div>
			}
		</div>
	)
}
