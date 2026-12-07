// Modified for Distill by Samuel Fajreldines, 2026.
//! A night of several briefs and the watchdog (upstream `lib/night.mjs`, `lib/watchdog.mjs`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("night")
}

pub const WATCHDOG_USAGE: &str = "";

pub fn run_watchdog(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("watchdog")
}
