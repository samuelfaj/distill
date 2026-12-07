// Modified for Distill by Samuel Fajreldines, 2026.
//! Health of what 100x needs on this machine.

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("doctor")
}
