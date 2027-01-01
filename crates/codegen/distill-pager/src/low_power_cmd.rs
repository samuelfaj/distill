//! `distill low-power [on|off|auto|manual]`: the low power switch for scripts and for apps that run Distill, such as
//! MacCode.

use anyhow::Result;
use distill_config::low_power::{self, LowPower};

#[derive(Debug, clap::Args, Clone)]
pub struct LowPowerArgs {
    /// What the mode does from now on. Omit to print what it does now.
    pub switch: Option<Switch>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Switch {
    /// Turn the mode on until this computer enters or leaves its Low Power Mode
    On,
    /// Turn the mode off until this computer enters or leaves its Low Power Mode
    Off,
    /// Turn the mode on and off together with this computer's Low Power Mode (default)
    Auto,
    /// Change the mode only when told to
    Manual,
}

pub async fn run(args: LowPowerArgs) -> Result<()> {
    // Written before the first read in this process, so the line below shows the new state.
    match args.switch {
        Some(Switch::On) => low_power::choose(true)?,
        Some(Switch::Off) => low_power::choose(false)?,
        Some(Switch::Auto) => distill_shell::util::config::set_low_power_mode(true).await?,
        Some(Switch::Manual) => distill_shell::util::config::set_low_power_mode(false).await?,
        None => {}
    }
    let state = low_power::current();
    if args.json {
        println!("{}", json(state));
    } else {
        println!("{}", crate::slash::commands::low_power::status_line(state));
    }
    Ok(())
}

fn json(state: LowPower) -> serde_json::Value {
    serde_json::json!({
        "automatic": state.automatic,
        "active": state.is_active(),
        "lowPowerMode": state.energy.low_power_mode,
        "onBattery": state.energy.on_battery,
        "holdsAutomaticWork": state.holds_automatic_work(),
        "slowsCommands": state.slows_commands(),
    })
}
