//! `/low-power [on|off]`: turn the low power mode on or off, or say what it does right now.
//!
//! The mode itself follows the computer's Low Power Mode; this only decides whether Distill takes part in it.

use distill_config::low_power::LowPower;

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

pub struct LowPowerCommand;

impl SlashCommand for LowPowerCommand {
    slash_meta! {
        name: "low-power",
        description: "Save battery while this computer is in Low Power Mode (on/off)",
        usage: "/low-power [on|off]",
        arg_placeholder: "on/off",
    }

    fn run(&self, _ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        match args.trim().to_ascii_lowercase().as_str() {
            "on" => CommandResult::Action(Action::SetLowPowerMode(true)),
            "off" => CommandResult::Action(Action::SetLowPowerMode(false)),
            "" | "status" => {
                CommandResult::Message(status_line(distill_config::low_power::current()))
            }
            _ => CommandResult::Error("Usage: /low-power [on|off]".to_owned()),
        }
    }
}

/// What the switch and the state of the computer add up to. One short line, because a toast cuts what does not fit.
/// Shared with `distill low-power`.
pub(crate) fn status_line(state: LowPower) -> String {
    if !state.enabled {
        "Low power mode off. Distill runs at full speed even while this computer saves energy."
    } else if state.slows_commands() {
        "Low power mode on, on battery: loops and goals wait for the charger, commands run slower on half the energy."
    } else if state.holds_automatic_work() {
        "Low power mode on, on battery: loops and goals wait for the charger. Display off, so commands run at full speed."
    } else if state.is_active() {
        "Low power mode on, plugged in: only animations are reduced."
    } else {
        "Low power mode on. It starts when this computer enters its Low Power Mode."
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use distill_config::low_power::EnergyState;

    fn line(enabled: bool, low_power_mode: bool, on_battery: bool, display_off: bool) -> String {
        status_line(LowPower {
            enabled,
            energy: EnergyState {
                low_power_mode,
                on_battery,
                display_off,
            },
        })
    }

    #[test]
    fn the_status_says_what_the_mode_does_now() {
        assert!(line(false, true, true, false).starts_with("Low power mode off"));
        assert!(line(true, false, true, false).contains("It starts when"));
        assert!(line(true, true, false, false).contains("plugged in"));
        assert!(line(true, true, true, false).contains("commands run slower"));
        assert!(line(true, true, true, true).contains("commands run at full speed"));
    }
}
