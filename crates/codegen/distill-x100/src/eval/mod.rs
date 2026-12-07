// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x eval`: routing and bake-off evals for the skills (upstream
//! `lib/commands/eval.mjs` and `lib/eval/`).

use crate::{CmdResult, Ctx, Fail};

pub mod blind;
pub mod pictures;
pub mod plan;
pub mod receipt;
pub mod routing;
pub mod screen;
pub mod stats;
pub mod tally;
pub mod words;

/// The hash of the embedded `evals/PROTOCOL.md`, recorded by `bakeoff init`.
pub fn protocol_hash() -> String {
    let text = crate::embedded::text("evals/PROTOCOL.md").unwrap_or_default();
    receipt::sha256_hex(text.as_bytes())
}

pub const USAGE: &str = "";

pub fn run(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    Err(Fail::new("100x eval is not wired yet."))
}
