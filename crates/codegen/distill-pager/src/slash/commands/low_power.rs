//! `/low-power [on|off|auto|manual|status]`: turn the low power mode on or off, or toggle it with no argument.
//!
//! The mode enters and leaves together with the computer's Low Power Mode. `on` and `off` hold until that changes the
//! next time; `manual` ends the following for good and `auto` brings it back.

use distill_config::low_power::LowPower;

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

pub struct LowPowerCommand;

impl SlashCommand for LowPowerCommand {
    slash_meta! {
        name: "low-power",
        description: "Toggle the low power mode, which also follows this computer's Low Power Mode",
        usage: "/low-power [on|off|auto|manual|status]",
        arg_placeholder: "on/off/auto/manual/status",
    }

    fn run(&self, _ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        parse(args, distill_config::low_power::current())
    }
}

fn parse(args: &str, state: LowPower) -> CommandResult {
    match args.trim().to_ascii_lowercase().as_str() {
        "" => CommandResult::Action(Action::TurnLowPower(!state.is_active())),
        "on" => CommandResult::Action(Action::TurnLowPower(true)),
        "off" => CommandResult::Action(Action::TurnLowPower(false)),
        "auto" => CommandResult::Action(Action::SetLowPowerMode(true)),
        "manual" => CommandResult::Action(Action::SetLowPowerMode(false)),
        "status" => CommandResult::Message(status_line(state)),
        _ => CommandResult::Error(format!("Usage: {}", LowPowerCommand.usage())),
    }
}

/// What the mode does now and why. One short line, because a toast cuts what does not fit. Shared with
/// `distill low-power`.
pub(crate) fn status_line(state: LowPower) -> String {
    if !state.is_active() {
        if !state.automatic {
            "Low power mode off. /low-power auto lets it follow this computer's Low Power Mode."
        } else if state.energy.low_power_mode {
            "Low power mode off until this computer enters its Low Power Mode again."
        } else {
            "Low power mode off. It starts when this computer enters its Low Power Mode."
        }
    } else if state.slows_commands() {
        "Low power mode on, on battery: loops and goals wait for the charger, commands run slower on half the energy."
    } else if state.holds_automatic_work() {
        "Low power mode on, on battery: loops and goals wait for the charger. Display off, so commands run at full speed."
    } else {
        "Low power mode on, plugged in: only animations are reduced."
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use distill_config::low_power::EnergyState;

    fn line(
        by_hand: Option<bool>,
        low_power_mode: bool,
        on_battery: bool,
        display_off: bool,
    ) -> String {
        status_line(LowPower {
            automatic: true,
            by_hand,
            energy: EnergyState {
                low_power_mode,
                on_battery,
                display_off,
            },
        })
    }

    #[test]
    fn the_status_says_what_the_mode_does_now() {
        assert!(line(None, false, true, false).contains("off. It starts when"));
        assert!(line(None, true, false, false).contains("plugged in"));
        assert!(line(None, true, true, false).contains("commands run slower"));
        assert!(line(None, true, true, true).contains("commands run at full speed"));
        assert!(line(Some(false), true, true, false).contains("off until"));
        assert!(line(Some(true), false, false, false).contains("on, plugged in"));
        let left_to_the_user = LowPower {
            energy: EnergyState {
                low_power_mode: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(status_line(left_to_the_user).contains("/low-power auto"));
    }

    /// `off` must not turn the mode off for good: the user expects it back with the computer's next Low Power Mode.
    #[test]
    fn on_and_off_are_for_now_and_auto_and_manual_for_good() {
        use CommandResult::{Action as Does, Error};
        let run = |args: &str| parse(args, LowPower::default());
        assert!(matches!(run("on"), Does(Action::TurnLowPower(true))));
        assert!(matches!(run(" OFF "), Does(Action::TurnLowPower(false))));
        assert!(matches!(run("auto"), Does(Action::SetLowPowerMode(true))));
        assert!(matches!(
            run("manual"),
            Does(Action::SetLowPowerMode(false))
        ));
        assert!(matches!(run("status"), CommandResult::Message(_)));
        assert!(matches!(run("yes"), Error(_)));
    }

    /// The user types the bare command to change what they see, whoever turned the mode on or off before.
    #[test]
    fn without_an_argument_it_turns_the_mode_to_what_it_is_not_now() {
        let toggled = |by_hand, low_power_mode| {
            let state = LowPower {
                automatic: true,
                by_hand,
                energy: EnergyState {
                    low_power_mode,
                    ..Default::default()
                },
            };
            match parse(" ", state) {
                CommandResult::Action(Action::TurnLowPower(on)) => on,
                _ => panic!("must turn the mode"),
            }
        };
        assert!(!toggled(None, true), "on with the computer");
        assert!(toggled(None, false));
        assert!(toggled(Some(false), true), "turned off by hand before");
        assert!(!toggled(Some(true), false));
    }
}
