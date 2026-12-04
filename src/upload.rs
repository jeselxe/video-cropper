//! The YouTube upload screen, split by job:
//!
//! - [`form`] — the title/description/visibility fields, plus the title and
//!   description the Cover tab can pre-fill;
//! - [`playlists`] — the picker, its remembered choice and its panel;
//! - [`state`] — [`UploadState`]: phases, bytes, ETA and the finalize checklist;
//! - [`failure`] — the plain-language copy and the one action per failure;
//! - [`record`] — the state file that survives a quit (resume and retry);
//! - [`view`] — the GPUI wiring: worker threads, handlers and the card layout.
//!
//! Everything is re-exported here, so the rest of the app keeps using
//! `crate::upload::…` and no call site had to learn about the split.

mod failure;
mod form;
mod playlists;
mod record;
mod state;
mod view;

#[cfg(test)]
mod test_support;

pub(crate) use failure::*;
pub(crate) use form::*;
pub(crate) use playlists::*;
pub(crate) use record::*;
pub(crate) use state::*;
