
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
