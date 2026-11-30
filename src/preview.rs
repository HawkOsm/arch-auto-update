//! What you see when you run `osm-update` as your normal user: the cycle's
//! state, what the next wake will do, and the pending updates. Changes nothing.
//! It only needs the `Machine` interface, like the cycle itself.

use crate::config::{self, Config};
use crate::problem::Res;
use crate::state::{self, CycleState, Outcome};
use crate::update_cycle::{self, Machine};

pub fn show(cfg: &Config, from_file: bool, machine: &mut dyn Machine) -> Res<()> {
    let dir = machine.state_dir().to_path_buf();
    let cy = CycleState::load(&dir);
    println!("preview only, nothing is changed (the hourly timer runs this as root)");
    println!(
        "rules: {}",
        if from_file {
            config::DEFAULT_PATH.to_string()
        } else {
            format!("built-in defaults ({} not found)", config::DEFAULT_PATH)
        }
    );
    println!(
        "cycle: {:?}, started {}, downloaded {}/{}",
        cy.phase,
        cy.started.as_deref().unwrap_or("never"),
        cy.downloaded,
        cy.total
    );
    if let Some(e) = &cy.last_error {
        println!("last problem: {e}");
    }
    println!("next wake will: {}", update_cycle::next_step(cfg, machine, &cy));

    let pending = machine.pending()?;
    let mut st = update_cycle::status(machine, Outcome::InProgress, "");
    let reasons = update_cycle::hold_reasons(cfg, machine, &pending, &mut st);
    println!("\npending now: {} updates, {} already downloaded", pending.len(), machine.downloaded(&pending));
    let recovery = machine.recovery_packages();
    for p in &pending {
        let mark = if cfg.held_by(&p.name).is_some() {
            "  HOLD"
        } else if recovery.contains(&p.name) {
            "  HOLD (recovery path)"
        } else {
            ""
        };
        println!("  {:<32} {} -> {}{}", p.name, p.from, p.to, mark);
    }
    if reasons.is_empty() {
        println!("\nif downloaded and on AC, this batch would install automatically");
    } else {
        println!("\nthis batch would be HELD for you: {}", reasons.join(" | "));
    }
    let path = state::status_path(&dir);
    match std::fs::read_to_string(&path) {
        Ok(t) => println!("\nlast result ({}):\n{t}", path.display()),
        Err(_) => println!("\nlast result: none yet ({} missing)", path.display()),
    }
    Ok(())
}
