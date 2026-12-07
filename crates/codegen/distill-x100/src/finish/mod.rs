// Modified for Distill by Samuel Fajreldines, 2026.
//! Closing a run and its report (upstream `lib/finish.mjs`, `lib/report.mjs`).

use crate::{CmdResult, Ctx};

pub mod checks;
pub mod facts;
pub mod html;
pub mod report;

pub const FINISH_USAGE: &str = "";

pub fn run_finish(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("finish")
}

pub const REPORT_USAGE: &str = "";

pub fn run_report(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("report")
}
