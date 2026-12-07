// Modified for Distill by Samuel Fajreldines, 2026.
//! Settings: defaults, the global file and the project file (upstream `lib/config.mjs`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("config")
}
