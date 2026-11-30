//! osm-update as a library, so the tests in tests/ can drive the logic with
//! fake machines. main.rs is only the entry point.
//!
//! Dependencies point one way:
//!   update_cycle, download = the logic; each defines the interface it needs
//!   platform               = the real laptop, implementing those interfaces
//!   preview                = what you see when you run it as yourself
//!   config, state, problem = shared plumbing

pub mod config;
pub mod download;
pub mod platform;
pub mod preview;
pub mod problem;
pub mod state;
pub mod update_cycle;
