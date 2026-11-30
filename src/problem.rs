//! Explanatory errors: every failure says what happened, why, and what to do.

use std::fmt;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Problem {
    /// What went wrong, in one line.
    pub what: String,
    /// Why it happened (or the most likely reason), including raw details.
    pub why: String,
    /// What the user can do about it: a command or a concrete step.
    pub fix: String,
}

impl Problem {
    pub fn new(what: impl Into<String>, why: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { what: what.into(), why: why.into(), fix: fix.into() }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "error: {}", self.what)?;
        writeln!(f, "  why: {}", self.why)?;
        write!(f, "  fix: {}", self.fix)
    }
}

pub type Res<T> = Result<T, Problem>;
