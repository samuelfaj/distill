// Modified for Distill by Samuel Fajreldines, 2026.
//! Judge rounds, the brief and the triage (upstream `lib/review.mjs`, `lib/rounds.mjs`).

use crate::{CmdResult, Ctx};

pub const BRIEF_USAGE: &str = "";

pub fn run_brief(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("brief")
}

pub const REVIEW_CALL_USAGE: &str = "";

pub fn run_review_call(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("review-call")
}

pub const REVIEW_RUN_USAGE: &str = "";

pub fn run_review_run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("review-run")
}

pub const REVIEW_VERIFY_USAGE: &str = "";

pub fn run_review_verify(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("review-verify")
}

pub const TRIAGE_USAGE: &str = "";

pub fn run_triage(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("triage")
}
