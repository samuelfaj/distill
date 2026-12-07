// Modified for Distill by Samuel Fajreldines, 2026.
//! The registry of finished runs and the morning page (upstream `lib/registry.mjs`, `lib/gallery.mjs`).

use crate::{CmdResult, Ctx};

pub const MORNING_USAGE: &str = "";

pub fn run_morning(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("morning")
}

pub const REGISTRY_USAGE: &str = "";

pub fn run_registry(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("registry")
}
