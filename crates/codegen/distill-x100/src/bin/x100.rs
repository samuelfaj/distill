// Modified for Distill by Samuel Fajreldines, 2026.
//! A standalone `100x` for development and tests. Distill itself runs the
//! command as `distill x100`.

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(distill_x100::cli::main(&argv));
}
