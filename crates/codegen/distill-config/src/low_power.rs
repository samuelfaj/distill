//! The low power mode: Distill saves energy while the computer is in its own Low Power Mode.
//!
//! The mode enters and leaves together with the computer. What the user turns on or off by hand ([`choose`]) holds
//! until the computer enters or leaves its Low Power Mode the next time. `[power] follow_low_power_mode = false` leaves
//! the mode to the user alone. All of this can change while a conversation runs, so callers ask [`current`] each time
//! they are about to do something the mode changes, instead of reading it once.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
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
    /// The mode enters and leaves together with the computer; on unless the config turns it off.
    pub automatic: bool,
    /// What the user chose by hand, while it holds.
    pub by_hand: Option<bool>,
    pub energy: EnergyState,
}

impl LowPower {
    /// The mode is in effect.
    pub fn is_active(self) -> bool {
        self.by_hand.unwrap_or(self.follows())
    }

    /// What the mode does without the user.
    fn follows(self) -> bool {
        self.automatic && self.energy.low_power_mode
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

fn cache() -> MutexGuard<'static, Option<(Instant, LowPower)>> {
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The mode as it is now, at most a few seconds old.
pub fn current() -> LowPower {
    let mut cache = cache();
    if let Some((read_at, state)) = *cache
        && read_at.elapsed() < REFRESH
    {
        return state;
    }
    let state = read();
    *cache = Some((Instant::now(), state));
    state
}

fn read() -> LowPower {
    // Read before the computer's state. The other way round, a choice made right after the computer changed would be
    // compared with the state before and dropped.
    let path = choice_file();
    let choice = read_choice(&path);
    let automatic = automatic_in(crate::load_effective_config_disk_only().ok().as_ref());
    let energy = match std::env::var_os(HOST_POWER_FILE_ENV) {
        Some(path) => host_energy_state(Path::new(&path)),
        None => distill_system_power::energy_state(),
    };
    LowPower {
        automatic,
        by_hand: choice.and_then(|choice| standing_choice(&path, choice, automatic, energy)),
        energy,
    }
}

/// Turns the mode on or off by hand, in every running Distill process and in MacCode.
pub fn choose(on: bool) -> io::Result<()> {
    let saved = save_choice(&choice_file(), read(), on);
    *cache() = None;
    saved
}

/// Drops what the user chose by hand, so the mode does what it does by itself.
pub fn forget_choice() -> io::Result<()> {
    let removed = remove_choice(&choice_file());
    *cache() = None;
    removed
}

/// Shows an `automatic` the user just changed in this process at once, while its config write is still on the way. The
/// next refresh reads it from the config again.
pub fn assume_automatic(automatic: bool) {
    let mut state = LowPower {
        automatic,
        ..current()
    };
    if automatic {
        state.by_hand = None;
    }
    *cache() = Some((Instant::now(), state));
}

/// The older key `low_power_mode` does not count: `/low-power off` wrote it up to 2.0.101, for "off right now". Read as a
/// wish not to follow the computer, it would keep the mode off for good.
fn automatic_in(config: Option<&toml::Value>) -> bool {
    config
        .and_then(|config| config.get("power")?.get("follow_low_power_mode")?.as_bool())
        .unwrap_or(true)
}

/// What the user chose by hand. MacCode reads, writes and removes this file too, so its name and keys are a contract.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
struct Choice {
    on: bool,
    /// Whether the computer was in its Low Power Mode then. The choice ends when that changes.
    low_power_mode: bool,
}

fn choice_file() -> PathBuf {
    crate::distill_home().join("low-power.json")
}

/// A broken file counts as no choice.
fn read_choice(path: &Path) -> Option<Choice> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The user's choice, if it still holds. One that is over is removed: left in place, it would come back the next time
/// the computer is as it was then.
// ponytail: seen only while some Distill or MacCode runs. When none does from before the computer changes until it has
// changed back, the choice holds on. Ending it then too needs a log of the computer's changes.
fn standing_choice(
    path: &Path,
    choice: Choice,
    automatic: bool,
    energy: EnergyState,
) -> Option<bool> {
    if automatic && choice.low_power_mode != energy.low_power_mode {
        let _ = drop_choice(path, choice);
        return None;
    }
    Some(choice.on)
}

/// Removes a choice that is over, but not a new one that another process saved since it was read.
fn drop_choice(path: &Path, over: Choice) -> io::Result<()> {
    let taken = path.with_extension(format!("{}.json", std::process::id()));
    std::fs::rename(path, &taken)?;
    if read_choice(&taken) != Some(over) {
        // Fails when there is an even newer one by now, which then counts.
        let _ = std::fs::hard_link(&taken, path);
    }
    std::fs::remove_file(taken)
}

fn save_choice(path: &Path, state: LowPower, on: bool) -> io::Result<()> {
    if on == state.follows() {
        return remove_choice(path);
    }
    let choice = Choice {
        on,
        low_power_mode: state.energy.low_power_mode,
    };
    crate::fs_atomic::write_atomically(path, &serde_json::to_string(&choice)?, None)
}

fn remove_choice(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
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

    fn state(
        automatic: bool,
        low_power_mode: bool,
        on_battery: bool,
        display_off: bool,
    ) -> LowPower {
        LowPower {
            automatic,
            by_hand: None,
            energy: EnergyState {
                low_power_mode,
                on_battery,
                display_off,
            },
        }
    }

    #[test]
    fn the_mode_follows_the_computer_unless_the_config_says_otherwise() {
        assert!(state(true, true, false, false).is_active());
        assert!(
            !state(true, false, true, false).is_active(),
            "the computer is not saving energy"
        );
        let off = state(false, true, true, false);
        assert!(!off.is_active() && !off.holds_automatic_work() && !off.slows_commands());
    }

    /// A computer whose Low Power Mode comes and goes, and the switch of the user.
    struct Computer {
        file: PathBuf,
        automatic: bool,
        _dir: tempfile::TempDir,
    }

    impl Computer {
        fn new(automatic: bool) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            Self {
                file: dir.path().join("low-power.json"),
                automatic,
                _dir: dir,
            }
        }

        fn mode(&self, low_power_mode: bool) -> LowPower {
            let mut state = state(self.automatic, low_power_mode, true, false);
            state.by_hand = read_choice(&self.file).and_then(|choice| {
                standing_choice(&self.file, choice, self.automatic, state.energy)
            });
            state
        }

        /// Whether the mode is in effect, as any process sees it.
        fn is_on(&self, low_power_mode: bool) -> bool {
            self.mode(low_power_mode).is_active()
        }

        fn turn(&self, on: bool, low_power_mode: bool) {
            save_choice(&self.file, self.mode(low_power_mode), on).expect("save");
            assert_eq!(self.is_on(low_power_mode), on, "the switch answers at once");
        }
    }

    #[test]
    fn turned_off_by_hand_it_comes_back_with_the_computers_next_low_power_mode() {
        let computer = Computer::new(true);
        computer.turn(false, true);
        assert!(!computer.is_on(true), "holds while the computer stays");
        assert!(!computer.is_on(false));
        assert!(
            computer.is_on(true),
            "the computer entered its mode again, and the choice was for the last time"
        );
    }

    #[test]
    fn turned_on_by_hand_it_still_leaves_with_the_computer() {
        let computer = Computer::new(true);
        computer.turn(true, false);
        assert!(computer.mode(false).holds_automatic_work());
        assert!(computer.is_on(true));
        assert!(!computer.is_on(false), "the computer left its mode");
    }

    #[test]
    fn choosing_what_the_mode_does_anyway_leaves_no_choice_behind() {
        let computer = Computer::new(true);
        computer.turn(false, true);
        computer.turn(true, true);
        assert!(!computer.file.exists());
        computer.turn(true, false);
        computer.turn(false, false);
        assert!(!computer.file.exists());
        computer.turn(false, false);
    }

    #[test]
    fn a_mode_left_to_the_user_ignores_the_computer() {
        let computer = Computer::new(false);
        assert!(!computer.is_on(true));
        computer.turn(true, true);
        assert!(computer.is_on(false) && computer.is_on(true));
        computer.turn(false, false);
        assert!(!computer.is_on(true));
    }

    /// Many processes find the same choice over at the same time. One that is late must not take away what the user chose
    /// meanwhile.
    #[test]
    fn dropping_a_choice_that_is_over_leaves_a_new_one_alone() {
        let computer = Computer::new(true);
        computer.turn(false, true);
        let over = read_choice(&computer.file).expect("choice");
        computer.turn(true, false);
        let new = read_choice(&computer.file).expect("new choice");
        drop_choice(&computer.file, over).expect("drop");
        assert!(computer.is_on(false), "the user just turned it on");
        drop_choice(&computer.file, new).expect("drop");
        assert!(!computer.is_on(false));
        let dir = computer.file.parent().expect("dir");
        assert_eq!(std::fs::read_dir(dir).expect("list").count(), 0);
    }

    #[test]
    fn a_broken_choice_is_no_choice() {
        let computer = Computer::new(true);
        for text in ["", "{", "{\"on\":false}", "[]"] {
            std::fs::write(&computer.file, text).expect("write");
            assert!(computer.is_on(true) && !computer.is_on(false), "{text}");
        }
    }

    /// MacCode reads this file with a parser of its own.
    #[test]
    fn the_choice_is_written_as_maccode_reads_it() {
        let computer = Computer::new(true);
        computer.turn(false, true);
        assert_eq!(
            std::fs::read_to_string(&computer.file).expect("read"),
            r#"{"on":false,"low_power_mode":true}"#
        );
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
    fn the_mode_is_automatic_unless_the_config_says_otherwise() {
        let parse = |text: &str| toml::from_str::<toml::Value>(text).expect("toml");
        assert!(automatic_in(None));
        assert!(automatic_in(Some(&parse("[ui]\ncompact_mode = true"))));
        assert!(automatic_in(Some(&parse(
            "[power]\nfollow_low_power_mode = true"
        ))));
        assert!(!automatic_in(Some(&parse(
            "[power]\nfollow_low_power_mode = false"
        ))));
    }

    /// Whoever turned the mode off once with an older version expects it back with the computer's next Low Power Mode.
    #[test]
    fn the_switch_of_older_versions_does_not_keep_the_mode_from_following() {
        let config =
            toml::from_str::<toml::Value>("[power]\nlow_power_mode = false").expect("toml");
        assert!(automatic_in(Some(&config)));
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
