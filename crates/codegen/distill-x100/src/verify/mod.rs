// Modified for Distill by Samuel Fajreldines, 2026.
//! The proof ledger, `verify/ledger.tsv` (upstream `lib/verify.mjs`, `100x verify`).

pub mod mutate;

use crate::{CmdResult, Ctx};

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("verify")
}
