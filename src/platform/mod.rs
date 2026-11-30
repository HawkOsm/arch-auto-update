//! The real laptop: implements the interfaces the logic needs
//! (`update_cycle::Machine`, and `download::Link` in link.rs) with pacman, the
//! network and the desktop. Nothing outside this folder touches the system.

pub mod host;
mod link;
mod netlink;
pub mod news;
pub mod pacman;
pub mod recovery;

use crate::download::Rules;
use crate::problem::Res;
use crate::state;
use crate::update_cycle::{Lock, Machine, Pending, Piece, Post, Time};
use chrono::Local;
use std::path::{Path, PathBuf};

/// pacman's package cache.
pub const CACHE: &str = "/var/cache/pacman/pkg";

pub struct RealMachine {
    pub notify_user: String,
    pub dir: PathBuf,
    pub resumable: bool,
}

impl RealMachine {
    pub fn new(notify_user: &str, resumable: bool) -> Self {
        Self { notify_user: notify_user.to_string(), dir: PathBuf::from(state::DIR), resumable }
    }
}

impl Machine for RealMachine {
    fn now(&self) -> Time {
        Local::now().fixed_offset()
    }
    fn state_dir(&self) -> &Path {
        &self.dir
    }
    fn lock(&mut self) -> Lock {
        pacman::lock()
    }
    fn pending(&mut self) -> Res<Vec<Pending>> {
        // root (the wake): pinned to our private lists, which the install uses
        // too. Your user (the preview): checkupdates, read-only.
        if host::is_root() { pacman::pending_pinned() } else { pacman::pending() }
    }
    fn free_gib(&mut self) -> Res<u64> {
        host::free_gib(CACHE)
    }
    fn on_ac(&mut self) -> bool {
        host::on_ac()
    }
    fn downloaded(&mut self, pending: &[Pending]) -> usize {
        pacman::downloaded(pending, None)
    }
    fn download_piece(&mut self, pending: &[Pending], rules: &Rules) -> Res<Piece> {
        pacman::download_piece(pending, rules, self.resumable)
    }
    fn news_since(&mut self, since: Option<Time>) -> Res<Vec<Post>> {
        news::since(since)
    }
    fn last_full_upgrade(&mut self) -> Option<Time> {
        pacman::last_full_upgrade()
    }
    fn upgrade(&mut self) -> Res<()> {
        pacman::upgrade()
    }
    fn pacnew_files(&mut self) -> Vec<String> {
        host::pacnew_files()
    }
    fn stale_programs(&mut self) -> Vec<String> {
        host::stale_programs().into_keys().collect()
    }
    fn recovery_packages(&mut self) -> Vec<String> {
        recovery::packages()
    }
    fn notify(&mut self, title: &str, body: &str) {
        host::notify(&self.notify_user, title, body)
    }
}
