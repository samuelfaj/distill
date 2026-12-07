// Modified for Distill by Samuel Fajreldines, 2026.
//! The challenge files of a solo run (upstream `lib/solo.mjs`, `lib/solo-check.mjs`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("solo")
}
