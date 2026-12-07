// Modified for Distill by Samuel Fajreldines, 2026.
//! The decisions log, `.100x/decisions.tsv` (upstream `lib/decisions.mjs`, `100x log`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("log")
}
