use super::low_power::LOW_POWER;
use super::support::{create_test_actor, set_goal_harness_for_tests};
use super::*;
use crate::session::commands::SessionCommand;
use crate::session::goal_tracker::{GoalStatus, GoalTracker};
use distill_config::low_power::{EnergyState, LowPower};
use std::time::Duration;

fn power(on_battery: bool) -> LowPower {
    LowPower {
        automatic: true,
        by_hand: None,
        energy: EnergyState {
            low_power_mode: true,
            on_battery,
            display_off: false,
        },
    }
}

/// An active goal in a session whose run-loop commands the test reads.
async fn goal_session() -> (
    Arc<SessionActor>,
    tokio::sync::mpsc::UnboundedSender<SessionCommand>,
    tokio::sync::mpsc::UnboundedReceiver<SessionCommand>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (gateway_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let (persistence_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    actor.goal_enabled = true;
    actor.session_cmd_tx = cmd_tx.downgrade();
    set_goal_harness_for_tests(&actor);
    let mut tracker = GoalTracker::new(dir.path().to_path_buf());
    tracker.create_goal(
        "goal-1".into(),
        "ship it".into(),
        None,
        0,
        "2026-12-31T00:00:00Z".into(),
        None,
    );
    actor.goal_tracker = Arc::new(parking_lot::Mutex::new(tracker));
    (Arc::new(actor), cmd_tx, cmd_rx, dir)
}

async fn on_local_set(test: impl std::future::Future<Output = ()>) {
    LOW_POWER.set(LowPower::default());
    tokio::task::LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_goal_pulled_off_the_charger_waits_and_goes_on_when_it_is_back() {
    on_local_set(async {
        let (actor, _cmd_tx, mut cmd_rx, _dir) = goal_session().await;
        LOW_POWER.set(power(false));
        assert!(
            !actor.hold_goal_for_charger().await,
            "the charger is connected"
        );

        LOW_POWER.set(power(true));
        assert!(actor.hold_goal_for_charger().await);
        assert_eq!(
            actor.goal_tracker.lock().status(),
            Some(GoalStatus::PowerPaused)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(cmd_rx.try_recv().is_err(), "resumed while still on battery");

        LOW_POWER.set(power(false));
        let command = tokio::time::timeout(Duration::from_secs(5), cmd_rx.recv())
            .await
            .expect("the charger resumes the goal")
            .expect("channel open");
        let SessionCommand::GoalInfraRetry {
            goal_id,
            generation,
        } = command
        else {
            panic!("unexpected command");
        };
        assert!(
            actor
                .goal_tracker
                .lock()
                .infra_retry_matches(&goal_id, generation)
        );
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_goal_the_user_resumes_on_battery_runs_there_until_the_next_charge() {
    on_local_set(async {
        let (actor, _cmd_tx, mut cmd_rx, _dir) = goal_session().await;
        LOW_POWER.set(power(true));
        assert!(actor.hold_goal_for_charger().await);

        actor.note_goal_ordered();
        let _ = actor.resume_goal(None).await;
        assert!(
            !actor.hold_goal_for_charger().await,
            "the user ordered it on battery"
        );
        assert_eq!(actor.goal_tracker.lock().status(), Some(GoalStatus::Active));

        LOW_POWER.set(power(false));
        assert!(!actor.hold_goal_for_charger().await);
        // The watcher of the first pause reports the charger too, for a pause that is over.
        let command = tokio::time::timeout(Duration::from_secs(5), cmd_rx.recv())
            .await
            .expect("the first watcher ends")
            .expect("channel open");
        let SessionCommand::GoalInfraRetry {
            goal_id,
            generation,
        } = command
        else {
            panic!("unexpected command");
        };
        assert!(
            !actor
                .goal_tracker
                .lock()
                .infra_retry_matches(&goal_id, generation)
        );

        LOW_POWER.set(power(true));
        assert!(
            actor.hold_goal_for_charger().await,
            "the order ended with the charge"
        );
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn turning_the_mode_off_releases_a_held_goal() {
    on_local_set(async {
        let (actor, _cmd_tx, mut cmd_rx, _dir) = goal_session().await;
        LOW_POWER.set(power(true));
        assert!(actor.hold_goal_for_charger().await);
        LOW_POWER.set(LowPower {
            by_hand: Some(false),
            ..power(true)
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(5), cmd_rx.recv())
                .await
                .expect("released")
                .is_some()
        );
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_model_hears_once_that_commands_cost_battery_and_once_that_they_do_not() {
    on_local_set(async {
        let (actor, _cmd_tx, _cmd_rx, _dir) = goal_session().await;
        let notes = || async {
            actor
                .chat_state_handle
                .get_conversation()
                .await
                .iter()
                .map(|item| item.text_content())
                .collect::<Vec<_>>()
        };
        actor.maybe_inject_low_power_note();
        assert!(notes().await.is_empty(), "no note on mains power");
        LOW_POWER.set(power(true));
        actor.maybe_inject_low_power_note();
        actor.maybe_inject_low_power_note();
        let on_battery = notes().await;
        assert_eq!(on_battery.len(), 1);
        assert!(
            on_battery
                .concat()
                .contains("Never skip a check the task needs")
        );
        LOW_POWER.set(power(false));
        actor.maybe_inject_low_power_note();
        assert_eq!(
            notes().await.len(),
            2,
            "the note must not outlive the battery stretch"
        );
    })
    .await;
}
