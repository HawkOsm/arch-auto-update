//! osm-update: background Arch update handler. Takes no arguments.
//!
//! As root (the hourly systemd timer): one step of the weekly update cycle
//! (update_cycle.rs). As your normal user: a preview that changes nothing
//! (preview.rs).

use osm_update::config::{self, Config};
use osm_update::platform::{RealMachine, host};
use osm_update::{preview, update_cycle};
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let res = Config::load(Path::new(config::DEFAULT_PATH)).and_then(|(cfg, from_file)| {
        let mut machine = RealMachine::new(&cfg.notify_user, cfg.resumable_downloads);
        if host::is_root() { update_cycle::wake(&cfg, &mut machine) } else { preview::show(&cfg, from_file, &mut machine) }
    });
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(p) => {
            eprintln!("{p}");
            ExitCode::FAILURE
        }
    }
}
