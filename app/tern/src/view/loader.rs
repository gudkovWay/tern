//! Reusable GPU-accelerated loader primitive (`styles/loader.css`).
//!
//! Renders an orbiting `perimeter-gradient()` comet ring with soft chromatic
//! bloom and a subtle breathing core, optionally seated inside a matte-glass
//! island surface with optional label/detail copy.

use stencil_ui::{Document, NodeId, Sheet, Tag, sheet};

/// Global stylesheet for [`Loader`], added by [`super::shell::mount`].
pub(in crate::view) const SHEET: Sheet = sheet!("../../styles/loader.css", effects);

/// Physical diameter and stroke weight of a [`Loader`] orb.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoaderSize {
	/// Compact 16px orb without a center core (inline rows, buttons, chips).
	Sm,
	/// Standard 28px orb with breathing core.
	#[default]
	Md,
	/// Large 40px orb for centered viewports and full-screen stages.
	Lg,
}

impl LoaderSize {
	const fn class(self) -> &'static str {
		match self {
			Self::Sm => "sm",
			Self::Md => "md",
			Self::Lg => "lg",
		}
	}
}

/// Layout and chrome framing around a [`Loader`] orb.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoaderKind {
	/// Orb (and optional stacked copy) directly on the host surface.
	#[default]
	Bare,
	/// Centered matte-glass island framing the orb and optional copy.
	Surface,
	/// Horizontal row with orb beside optional copy.
	Inline,
}

/// Builder for Tern's reusable loading indicator.
#[derive(Clone, Debug, Default)]
pub struct Loader {
	size:       LoaderSize,
	kind:       LoaderKind,
	centered:   bool,
	label:      String,
	detail:     String,
	aria_label: String,
	immediate:  bool,
}

impl Loader {
	/// Creates a bare medium loader.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Creates a centered large loader inside a matte-glass island surface.
	#[must_use]
	pub fn stage() -> Self {
		Self { kind: LoaderKind::Surface, size: LoaderSize::Lg, centered: true, ..Self::default() }
	}

	/// Creates a compact inline loader suitable for rows and status lines.
	#[must_use]
	pub fn inline() -> Self {
		Self { kind: LoaderKind::Inline, size: LoaderSize::Sm, ..Self::default() }
	}

	/// Sets the orb diameter and stroke weight.
	#[must_use]
	pub const fn size(mut self, size: LoaderSize) -> Self {
		self.size = size;
		self
	}

	/// Sets the framing layout ([`LoaderKind`]).
	#[must_use]
	pub const fn kind(mut self, kind: LoaderKind) -> Self {
		self.kind = kind;
		self
	}

	/// Centers the loader within a flex parent via `margin: auto`.
	#[must_use]
	pub const fn centered(mut self, centered: bool) -> Self {
		self.centered = centered;
		self
	}

	/// Sets optional primary label text below (or beside) the orb.
	#[must_use]
	pub fn label(mut self, label: impl Into<String>) -> Self {
		self.label = label.into();
		self
	}

	/// Sets optional secondary detail text under the primary label.
	#[must_use]
	pub fn detail(mut self, detail: impl Into<String>) -> Self {
		self.detail = detail.into();
		self
	}

	/// Sets the accessible status name (`aria-label`).
	#[must_use]
	pub fn aria_label(mut self, aria_label: impl Into<String>) -> Self {
		self.aria_label = aria_label.into();
		self
	}

	/// Skips the default 80ms anti-flash entrance delay.
	#[must_use]
	pub const fn immediate(mut self, immediate: bool) -> Self {
		self.immediate = immediate;
		self
	}

	/// Mounts the loader under `parent` and returns its root node id.
	pub fn mount(self, ui: &mut Document, parent: NodeId) -> NodeId {
		let has_label = !self.label.is_empty();
		let has_detail = !self.detail.is_empty();
		let has_copy = has_label || has_detail;

		let root = ui.create(Tag::Div);
		ui.add_class(root, "tn-loader");
		ui.add_class(root, self.size.class());
		match self.kind {
			LoaderKind::Bare => {},
			LoaderKind::Surface => ui.add_class(root, "surface"),
			LoaderKind::Inline => ui.add_class(root, "inline"),
		}
		if self.centered {
			ui.add_class(root, "centered");
		}
		if self.immediate {
			ui.add_class(root, "immediate");
		}
		if has_copy {
			ui.add_class(root, "with-copy");
		}

		ui.set_attr(root, "role", "status");
		ui.set_attr(root, "aria-busy", "true");
		let aria = if !self.aria_label.is_empty() {
			self.aria_label
		} else if has_label {
			self.label.clone()
		} else {
			"Loading".to_owned()
		};
		ui.set_attr(root, "aria-label", aria);

		let orb = ui.create(Tag::Div);
		ui.add_class(orb, "tn-loader-orb");
		ui.set_attr(orb, "aria-hidden", "true");
		for class in ["tn-loader-track", "tn-loader-bloom", "tn-loader-ring", "tn-loader-core"] {
			let layer = ui.create(Tag::Span);
			ui.add_class(layer, class);
			ui.append(orb, layer);
		}
		ui.append(root, orb);

		if has_copy {
			let copy = ui.create(Tag::Div);
			ui.add_class(copy, "tn-loader-copy");
			if has_label {
				let label = ui.create(Tag::Span);
				ui.add_class(label, "tn-loader-label");
				ui.set_text(label, &self.label);
				ui.append(copy, label);
			}
			if has_detail {
				let detail = ui.create(Tag::Span);
				ui.add_class(detail, "tn-loader-detail");
				ui.set_text(detail, &self.detail);
				ui.append(copy, detail);
			}
			ui.append(root, copy);
		}

		ui.append(parent, root);
		root
	}
}
