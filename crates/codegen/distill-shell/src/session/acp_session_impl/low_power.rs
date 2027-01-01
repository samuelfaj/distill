//! What the low power mode changes in a conversation: a goal's next round waits for the charger, and the model knows
//! that commands cost battery.
use super::*;
use crate::session::goal_tracker::{GoalPauseReason, GoalStatus};
use distill_config::low_power::LowPower;

/// How often a held goal looks whether the charger is back.
const HELD_GOAL_RECHECK: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(20)
} else {
    std::time::Duration::from_secs(10)
};

const GOAL_HELD: &str = "Waiting for the charger: in low power mode a goal starts no new round on battery. \
     It goes on by itself when the charger is connected. /goal resume continues now on battery.";

const ON_BATTERY_NOTE: &str = "This computer runs on battery in low power mode. Commands may take two to three times \
     as long, and their timeouts are stretched to match. Reach the same result with less work: run the narrowest \
     check that proves the change instead of the whole suite, reuse a build, server or browser that is already \
     running, start one only when the task needs it, and stop what you started once you are done with it. Never skip \
     a check the task needs.";

const PLUGGED_IN_NOTE: &str = "The computer no longer saves battery: commands run at full speed and the note about low power mode is void.";

// Tests set the mode themselves, so they do not depend on the battery of the machine they run on.
#[cfg(test)]
thread_local! {
    pub(in crate::session) static LOW_POWER: std::cell::Cell<LowPower> = std::cell::Cell::new(LowPower::default());
}

#[cfg(test)]
fn low_power() -> LowPower {
    LOW_POWER.get()
}

#[cfg(not(test))]
fn low_power() -> LowPower {
    distill_config::low_power::current()
}

impl SessionActor {
    /// The user just started or resumed the goal. On battery that is an order to work on battery.
    pub(super) fn note_goal_ordered(&self) {
        self.goal_tracker.lock().run_on_battery = low_power().holds_automatic_work();
    }

    /// Pauses the goal before its next round while the low power mode holds automatic work. Returns whether it did.
    pub(super) async fn hold_goal_for_charger(&self) -> bool {
        let power = low_power();
        {
            let mut tracker = self.goal_tracker.lock();
            if !power.energy.on_battery {
                tracker.run_on_battery = false;
            }
            if !power.holds_automatic_work()
                || tracker.run_on_battery
                || tracker.status() != Some(GoalStatus::Active)
            {
                return false;
            }
        }
        if !self
            .auto_pause_goal_if_active_with_message(GoalPauseReason::Power, GOAL_HELD.to_owned())
            .await
        {
            return false;
        }
        self.resume_goal_when_charging();
        self.send_slash_command_output(GOAL_HELD).await;
        true
    }

    /// Re-enters the run loop like the retry timer does, which checks that the goal is still the one held here.
    fn resume_goal_when_charging(&self) {
        let Some((goal_id, generation)) = self.goal_tracker.lock().power_resume_key() else {
            return;
        };
        let cmd_tx = self.session_cmd_tx.clone();
        tokio::task::spawn_local(async move {
            loop {
                tokio::time::sleep(HELD_GOAL_RECHECK).await;
                let Some(cmd_tx) = cmd_tx.upgrade() else {
                    return;
                };
                if !low_power().holds_automatic_work() {
                    let _ = cmd_tx.send(crate::session::commands::SessionCommand::GoalInfraRetry {
                        goal_id,
                        generation,
                    });
                    return;
                }
            }
        });
    }

    /// Tells the model once when the computer starts to save battery, and once when it stops.
    pub(super) fn maybe_inject_low_power_note(&self) {
        let saving = low_power().holds_automatic_work();
        if self.low_power_announced.replace(saving) == saving {
            return;
        }
        self.push_system_reminder(if saving {
            ON_BATTERY_NOTE
        } else {
            PLUGGED_IN_NOTE
        });
    }
}
