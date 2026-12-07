// Modified for Distill by Samuel Fajreldines, 2026.
//! Starting a run and saying where it stands (upstream `lib/init.mjs`, `lib/status.mjs`).

use crate::{CmdResult, Ctx};

pub const INIT_USAGE: &str = "";

pub fn run_init(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("init")
}

pub const STATUS_USAGE: &str = "";

pub fn run_status(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("status")
}
