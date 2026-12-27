// Seeing and working the PC the app runs on: the wire a caller speaks, the platform boundary, turns and cuts.

pub mod cuts;
pub mod platform;
pub mod registry;
mod serve;
pub mod wire;

pub use serve::{Control, PORT};
