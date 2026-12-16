//! Wideband multi-signal skimmers. Today: a **CW skimmer** that decodes many
//! simultaneous Morse signals across a wide window and reports each as a
//! [`sdroxide_types::SkimmerSpot`], PSK and RTTY skimmers, and an RSID
//! skimmer that finds fldigi's mode ID bursts. Native-only (runs in the engine); the wire
//! event and UI overlay are skimmer-kind-agnostic so future skimmers plug in.

mod callsign;
mod controller;
mod cw;
mod deep;
mod digi;
pub mod rsid;

pub use controller::{SkimmerAction, SkimmerController};
pub use cw::CwSkimmer;
pub use digi::DigiSkimmer;
