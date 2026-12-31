//! `distill low-power [on|off]`: the low power switch for scripts and for apps that run Distill, such as MacCode.

use anyhow::Result;
use distill_config::low_power::{self, LowPower};

#[derive(Debug, clap::Args, Clone)]
pub struct LowPowerArgs {
    /// Turn the mode on or off. Omit to print what it does now.
    pub switch: Option<Switch>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Switch {
    On,
    Off,
}

pub async fn run(args: LowPowerArgs) -> Result<()> {
    if let Some(switch) = args.switch {
        // Written before the first read in this process, so the line below shows the new state.
        distill_shell::util::config::set_low_power_mode(switch == Switch::On).await?;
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
        "enabled": state.enabled,
        "active": state.is_active(),
        "lowPowerMode": state.energy.low_power_mode,
        "onBattery": state.energy.on_battery,
        "holdsAutomaticWork": state.holds_automatic_work(),
        "slowsCommands": state.slows_commands(),
    })
}
