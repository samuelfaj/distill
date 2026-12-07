// Modified for Distill by Samuel Fajreldines, 2026.
//! Planted defects that show a check can fail (upstream `lib/mutate.mjs`, `lib/mutate-all.mjs`, `100x verify mutate`).

use std::path::Path;

use crate::{CmdResult, Ctx};

/// `100x verify mutate` with the words after `mutate`, in the project at `root`.
pub fn run(_ctx: &mut Ctx<'_>, _root: &Path, _argv: &[String]) -> CmdResult {
    crate::cli::pending("verify mutate")
}
