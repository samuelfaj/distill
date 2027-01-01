//! The low power mode: Distill saves energy while the computer is in its own Low Power Mode.
//!
//! The user can turn it off (`[power] low_power_mode = false`, `/low-power off`, `distill low-power off`). Both that
//! switch and the state of the computer can change while a conversation runs, so callers ask [`current`] each time
//! they are about to do something the mode changes, instead of reading it once.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use distill_system_power::EnergyState;

/// Names a JSON file with the [`EnergyState`] of the computer that hosts this process. A container or a virtual
/// machine cannot see that computer's battery, so whoever runs Distill there writes the file and keeps it current.
pub const HOST_POWER_FILE_ENV: &str = "DISTILL_HOST_POWER_FILE";

/// How long an answer of [`current`] is reused. Long enough that a sweep can ask ten times a second.
const REFRESH: Duration = Duration::from_secs(5);

/// How much longer a command may take at low priority: a compile measured on an Apple M5 Max took 2.3 times as long.
pub const SLOWED_COMMAND_FACTOR: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LowPower {
    /// The user's switch; on unless turned off.
    pub enabled: bool,
    pub energy: EnergyState,
}

impl LowPower {
    /// The mode is in effect: the user allows it and the computer is in its Low Power Mode.
    pub fn is_active(self) -> bool {
        self.enabled && self.energy.low_power_mode
    }

    /// Work nobody asked for right now (loops, the next round of a goal) waits for the charger.
    pub fn holds_automatic_work(self) -> bool {
        self.is_active() && self.energy.on_battery
    }

    /// Commands run at the priority that uses the efficient cores at a low clock: about half the energy, two to three
    /// times the time. Not with the display off: then the computer stays awake only for this work, and its idle draw
    /// over the extra time costs more than the slower clock saves.
    pub fn slows_commands(self) -> bool {
        self.holds_automatic_work() && !self.energy.display_off
    }
}

static CACHE: Mutex<Option<(Instant, LowPower)>> = Mutex::new(None);

/// The mode as it is now, at most a few seconds old.
pub fn current() -> LowPower {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((read_at, state)) = *cache
        && read_at.elapsed() < REFRESH
    {
        return state;
    }
    let state = LowPower {
        enabled: enabled_in(crate::load_effective_config_disk_only().ok().as_ref()),
        energy: match std::env::var_os(HOST_POWER_FILE_ENV) {
            Some(path) => host_energy_state(Path::new(&path)),
            None => distill_system_power::energy_state(),
        },
    };
    *cache = Some((Instant::now(), state));
    state
}

/// Shows a switch the user just flipped in this process at once, while its config write is still on the way. The next
/// refresh reads it from the config again.
pub fn assume_enabled(enabled: bool) {
    let state = LowPower {
        enabled,
        ..current()
    };
    *CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), state));
}

fn enabled_in(config: Option<&toml::Value>) -> bool {
    config
        .and_then(|config| config.get("power")?.get("low_power_mode")?.as_bool())
        .unwrap_or(true)
}

/// A missing or unreadable file reads as a computer on mains power.
fn host_energy_state(path: &Path) -> EnergyState {
    let json = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .unwrap_or_default();
    let flag = |key: &str| json.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    EnergyState {
        low_power_mode: flag("low_power_mode"),
        on_battery: flag("on_battery"),
        display_off: flag("display_off"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(enabled: bool, low_power_mode: bool, on_battery: bool, display_off: bool) -> LowPower {
        LowPower {
            enabled,
            energy: EnergyState {
                low_power_mode,
                on_battery,
                display_off,
            },
        }
    }

    #[test]
    fn the_mode_follows_the_computer_and_the_users_switch() {
        assert!(state(true, true, false, false).is_active());
        assert!(
            !state(true, false, true, false).is_active(),
            "the computer is not saving energy"
        );
        let off = state(false, true, true, false);
        assert!(!off.is_active() && !off.holds_automatic_work() && !off.slows_commands());
    }

    #[test]
    fn work_waits_and_slows_down_only_on_battery() {
        let plugged_in = state(true, true, false, false);
        assert!(!plugged_in.holds_automatic_work() && !plugged_in.slows_commands());
        let on_battery = state(true, true, true, false);
        assert!(on_battery.holds_automatic_work() && on_battery.slows_commands());
    }

    #[test]
    fn commands_keep_full_speed_while_the_display_is_off() {
        let dark = state(true, true, true, true);
        assert!(!dark.slows_commands());
        assert!(
            dark.holds_automatic_work(),
            "a dark display does not charge the battery"
        );
    }

    #[test]
    fn the_switch_is_on_unless_the_config_turns_it_off() {
        let parse = |text: &str| toml::from_str::<toml::Value>(text).expect("toml");
        assert!(enabled_in(None));
        assert!(enabled_in(Some(&parse("[ui]\ncompact_mode = true"))));
        assert!(enabled_in(Some(&parse("[power]\nlow_power_mode = true"))));
        assert!(!enabled_in(Some(&parse("[power]\nlow_power_mode = false"))));
    }

    #[test]
    fn a_guest_reads_the_hosts_battery_and_treats_a_bad_file_as_mains_power() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("power.json");
        assert_eq!(host_energy_state(&file), EnergyState::default());
        std::fs::write(&file, r#"{"low_power_mode":true,"on_battery":true}"#).expect("write");
        assert_eq!(
            host_energy_state(&file),
            EnergyState {
                low_power_mode: true,
                on_battery: true,
                display_off: false
            }
        );
        std::fs::write(&file, "{\"low_power_mode\":").expect("write");
        assert_eq!(host_energy_state(&file), EnergyState::default());
    }
}
