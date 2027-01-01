//! `/low-power [on|off|auto|manual]`: turn the low power mode on or off, or say what it does right now.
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
        description: "Save battery while this computer is in Low Power Mode (on/off/auto/manual)",
        usage: "/low-power [on|off|auto|manual]",
        arg_placeholder: "on/off/auto/manual",
    }

    fn run(&self, _ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        match args.trim().to_ascii_lowercase().as_str() {
            "on" => CommandResult::Action(Action::TurnLowPower(true)),
            "off" => CommandResult::Action(Action::TurnLowPower(false)),
            "auto" => CommandResult::Action(Action::SetLowPowerMode(true)),
            "manual" => CommandResult::Action(Action::SetLowPowerMode(false)),
            "" | "status" => {
                CommandResult::Message(status_line(distill_config::low_power::current()))
            }
            _ => CommandResult::Error(format!("Usage: {}", self.usage())),
        }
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
    use crate::acp::model_state::ModelState;
    use crate::app::bundle::BundleState;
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
        let models = ModelState::default();
        let bundle = BundleState::default();
        let run = |args: &str| {
            let mut ctx = CommandExecCtx {
                models: &models,
                session_id: None,
                bundle_state: &bundle,
                screen_mode: crate::app::ScreenMode::Inline,
                billing_surface_visible: true,
                usage_command_visible: true,
                pager_state: Default::default(),
            };
            LowPowerCommand.run(&mut ctx, args)
        };
        use CommandResult::{Action as Does, Error};
        assert!(matches!(run("on"), Does(Action::TurnLowPower(true))));
        assert!(matches!(run(" OFF "), Does(Action::TurnLowPower(false))));
        assert!(matches!(run("auto"), Does(Action::SetLowPowerMode(true))));
        assert!(matches!(
            run("manual"),
            Does(Action::SetLowPowerMode(false))
        ));
        assert!(matches!(run("yes"), Error(_)));
    }
}
