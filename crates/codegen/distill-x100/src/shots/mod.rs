// Modified for Distill by Samuel Fajreldines, 2026.
//! Screenshots and page checks across viewports over the DevTools protocol (upstream `lib/matrix.mjs`, `100x shots`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("shots")
}

pub const BROWSERS_USAGE: &str = "";

pub fn run_browsers(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("browsers")
}
