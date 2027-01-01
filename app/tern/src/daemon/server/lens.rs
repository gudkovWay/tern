//! Live phone → local window projection. Source and destination are derived
//! from the authenticated connection, never from a tab name or text label.

use super::{ClientKind, Daemon, send_omp, wire};
use crate::daemon::omp::{OmpReply, lens::Message};

impl Daemon {
	pub(super) fn lens_request(&mut self, from: u64, id: u64, message: Message) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		if !client.conn.ready || client.key.closed || client.conn.version < wire::LENS_LEVEL {
			return;
		}
		let local = client.conn.kind == ClientKind::Window;
		let user = client.conn.identity.acting().user.clone();
		match message {
			Message::Watch if local => {
				client.sessions.lens_watch = Some(id);
				let tx = client.conn.tx.clone();
				for source in self.clients.values() {
					if source.conn.identity.acting().user == user
						&& let Some((_, page)) = &source.sessions.page
					{
						send_omp(&tx, id, &OmpReply::Lens(page.clone()));
					}
				}
			},
			Message::Page { revision, model, .. } if client.conn.kind == ClientKind::Remote => {
				if revision == 0
					|| model.lines.len() > 8
					|| model.right_lines.len() > 8
					|| model.level > 100
					|| model.page > model.pages
				{
					return;
				}
				if let Some((holder, Message::Page { revision: old, .. })) = &client.sessions.page
					&& (*holder != id || revision < *old)
				{
					return;
				}
				let page = Message::Page { from, revision, model: Box::new(model.projection()) };
				client.sessions.page = Some((id, page.clone()));
				self.lens_broadcast(&user, page);
			},
			Message::Replay { ticket, json, .. }
				if client.conn.kind == ClientKind::Remote
					&& client.sessions.page.as_ref().is_some_and(|(holder, _)| *holder == id)
					&& json.len() <= crate::daemon::omp::lens::MAX_REPLAY =>
			{
				// Only one local consumer; the history directory is shared by
				// the user's windows. Never cache the clip on the broker.
				if let Some((viewer, watch)) = self.clients.values().find_map(|c| {
					(c.conn.kind == ClientKind::Window && !c.key.closed
						&& c.conn.identity.acting().user == user)
						.then_some((c, c.sessions.lens_watch?))
				}) {
					send_omp(&viewer.conn.tx, watch, &OmpReply::Lens(Message::Replay { from, ticket, json }));
				}
			},
			Message::Stored { to, ticket, ok } if local && client.sessions.lens_watch == Some(id) => {
				if let Some(source) = self.clients.get(&to)
					&& source.conn.identity.acting().user == user
					&& let Some((holder, _)) = source.sessions.page.as_ref()
				{
					send_omp(&source.conn.tx, *holder, &OmpReply::Lens(Message::Stored { to, ticket, ok }));
				}
			},
			Message::Control { to, revision, action }
				if local && client.sessions.lens_watch == Some(id) =>
			{
				let Some(source) = self.clients.get(&to) else {
					return;
				};
				let Some((holder, Message::Page { revision: visible, model, .. })) =
					&source.sessions.page
				else {
					return;
				};
				if source.conn.identity.acting().user == user
					&& revision == *visible
					&& action.from_desktop(model)
				{
					send_omp(
						&source.conn.tx,
						*holder,
						&OmpReply::Lens(Message::Control { to, revision, action }),
					);
				}
			},
			_ => {},
		}
	}

	fn lens_broadcast(&self, user: &str, page: Message) {
		let reply = OmpReply::Lens(page);
		for client in self.clients.values() {
			if let Some(id) = client.sessions.lens_watch
				&& !client.key.closed
				&& client.conn.kind == ClientKind::Window
				&& client.conn.identity.acting().user == user
			{
				send_omp(&client.conn.tx, id, &reply);
			}
		}
	}

	pub(super) fn lens_departed(&self, from: u64, user: &str) {
		self.lens_broadcast(user, Message::Gone(from));
	}

	pub(super) fn lens_close(&mut self, from: u64, id: u64) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		if client.sessions.lens_watch == Some(id) {
			client.sessions.lens_watch = None;
		}
		if client
			.sessions
			.page
			.as_ref()
			.is_some_and(|(holder, _)| *holder == id)
		{
			client.sessions.page = None;
			let user = client.conn.identity.acting().user.clone();
			self.lens_departed(from, &user);
		}
	}
}
