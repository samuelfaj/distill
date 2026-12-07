// Modified for Distill by Samuel Fajreldines, 2026.
//! The prompt in `.100x/project.md` and its check (upstream `lib/prompt.mjs`, `100x prompt`).

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("prompt")
}
