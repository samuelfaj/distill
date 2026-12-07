// Modified for Distill by Samuel Fajreldines, 2026.
//! The run facts, `.100x/run.json` (upstream `lib/runfile.mjs`, `100x run`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("run")
}
