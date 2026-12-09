//! # wyvern_plot
//!
//! Draws DataQL `PLOT` statements. Depends only on `wyvern_parse` (AST) and
//! `wyvern_storage` (column types); the engine feeds it data, not the other way round.
//!
//! * **static**  `PlotSpec::from_ast` -> `render_static(&spec, &frames)` writes png / jpg /
//!   bmp / svg / animated gif with plotters.
//! * **realtime** `PlotSpec::from_ast` -> `spawn_realtime(spec, provider, opts)`: a polling
//!   thread plus an egui_plot window that never blocks (or exits) the caller.

mod data;
mod error;
mod frame;
mod rt;
mod spec;
mod style;
mod util;

#[cfg(feature = "static")]
mod static_plot;
#[cfg(feature = "realtime")]
mod realtime;
#[cfg(feature = "realtime")]
mod viewer;

pub use error::*;
pub use frame::*;
pub use spec::*;

#[cfg(feature = "static")]
pub use static_plot::render_static;
#[cfg(feature = "realtime")]
pub use realtime::{spawn_realtime, Backend, DataProvider, PlotHandle, RealtimeOptions};
#[cfg(feature = "realtime")]
pub use viewer::maybe_run_viewer;


