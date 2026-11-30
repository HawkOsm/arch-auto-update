//! Arch news: posts here announce upgrades that need manual steps.

use crate::problem::{Problem, Res};
use chrono::{DateTime, FixedOffset};
use std::process::Command;

pub const FEED: &str = "https://archlinux.org/feeds/news/";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Post {
    pub title: String,
    pub link: String,
    pub date: String,
}

pub fn fetch() -> Res<Vec<(DateTime<FixedOffset>, Post)>> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "20", FEED])
        .output()
        .map_err(|e| Problem::new("could not start curl to read Arch news", e.to_string(), "install curl, or set check_news = false"))?;
    if !out.status.success() {
        return Err(Problem::new(
            "could not download Arch news",
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
            format!("check the network (curl -I {FEED}). Updates stay held until news can be read, because a missed manual step can break boot"),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let doc = roxmltree::Document::parse(&text).map_err(|e| {
        Problem::new("Arch news feed could not be parsed", e.to_string(), "try again later; if it persists set check_news = false and read https://archlinux.org/news/ yourself")
    })?;
    let mut posts = vec![];
    for item in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let child = |name: &str| {
            item.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).unwrap_or("").trim().to_string()
        };
        let date = child("pubDate");
        if let Ok(dt) = DateTime::parse_from_rfc2822(&date) {
            posts.push((dt, Post { title: child("title"), link: child("link"), date }));
        }
    }
    Ok(posts)
}

/// Posts published after `since` (your last full upgrade). Upgrading yourself
/// moves `since` forward, which clears the hold; no separate acknowledgement.
pub fn since(since: Option<DateTime<FixedOffset>>) -> Res<Vec<Post>> {
    Ok(fetch()?.into_iter().filter(|(dt, _)| since.is_none_or(|s| *dt > s)).map(|(_, p)| p).collect())
}
