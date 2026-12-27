//! Runs the real control logic against a simulated Aqua Logic, on a clock that
//! skips the waiting.

use std::collections::VecDeque;

use rstest::rstest;

use super::*;
use crate::{
    config::HeaterConfig,
    hydro::pool_controller::{
        frame::Frame,
        mode_watch,
        state::tests::{display_payload, led_payload},
    },
};

const PRESS_LAG: Duration = Duration::from_millis(100);
const LED_PERIOD: Duration = Duration::from_secs(2);
/// Longer than any change can take.
const LONG: Duration = Duration::from_secs(20 * 60);

/// What happens to one press. Presses without a plan register.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    Registers,
    /// Written to the bus, but the controller didn't catch it.
    Lost,
    /// Never written: no keep-alive came in time.
    NotSent,
}

pub(in crate::hydro) struct Panel {
    mode: PoolMode,
    spillover_enabled: bool,
    pub(in crate::hydro) filter: bool,
    light: bool,
    aux1: bool,
    display: [&'static str; 2],
    pub(in crate::hydro) service: bool,
    /// Whether the filter comes back by itself after the valves have turned.
    restores_filter: bool,
    filter_works: bool,
    valve_time: Duration,
    turning_until: Option<Instant>,
    filter_before: bool,
    /// When the controller ends spa mode by itself.
    spa_ends: Option<Instant>,
    silent: bool,
    fates: VecDeque<Fate>,
    presses: Vec<(Key, Instant)>,
    heater_was_on_during_press: bool,
}

impl Panel {
    pub(in crate::hydro) fn new(mode: PoolMode) -> Self {
        Self {
            mode,
            spillover_enabled: false,
            filter: true,
            light: false,
            aux1: false,
            display: ["", ""],
            service: false,
            restores_filter: false,
            filter_works: true,
            valve_time: VALVE_TIME,
            turning_until: None,
            filter_before: false,
            spa_ends: None,
            silent: false,
            fates: VecDeque::new(),
            presses: Vec::new(),
            heater_was_on_during_press: false,
        }
    }

    fn next_mode(&mut self) {
        self.mode = match self.mode {
            PoolMode::Pool => PoolMode::Spa,
            PoolMode::Spa if self.spillover_enabled => PoolMode::Spillover,
            PoolMode::Spa | PoolMode::Spillover => PoolMode::Pool,
        };
        if self.turning_until.is_none() {
            self.filter_before = self.filter;
        }
        self.filter = false;
        self.turning_until = Some(now() + self.valve_time);
    }

    fn press(&mut self, key: Key) {
        self.presses.push((key, now()));
        match key {
            Key::PoolSpa => self.next_mode(),
            Key::Lights => self.light = !self.light,
            Key::Aux1 => self.aux1 = !self.aux1,
            Key::Menu | Key::Left | Key::Right | Key::Plus | Key::Minus => {}
            Key::Filter => {
                // The thing the real sequence must never do.
                assert!(self.turning_until.is_none(), "Filter pressed too early");
                self.filter = !self.filter && self.filter_works;
            }
        }
    }

    fn tick(&mut self) {
        if self.turning_until.is_some_and(|at| now() >= at) {
            self.turning_until = None;
            self.filter = self.restores_filter && self.filter_before;
        }
        if self.spa_ends.is_some_and(|at| now() >= at) {
            self.spa_ends = None;
            self.next_mode();
        }
    }

    fn report(&self, state: &watch::Sender<PoolState>) {
        if self.silent {
            return;
        }
        let mut leds = vec![match self.mode {
            PoolMode::Pool => Led::Pool,
            PoolMode::Spa => Led::Spa,
            PoolMode::Spillover => Led::Spillover,
        }];
        leds.extend(self.filter.then_some(Led::Filter));
        leds.extend(self.light.then_some(Led::Lights));
        leds.extend(self.aux1.then_some(Led::Aux1));
        leds.extend(self.service.then_some(Led::Service));
        let mut frames = vec![
            ([1, 2], led_payload(&leds, &[])),
            ([1, 3], display_payload(self.display[0], self.display[1])),
        ];
        if self.turning_until.is_some() {
            let text = format!("Filter Off {}sec", self.valve_time.as_secs());
            frames.push(([1, 3], display_payload("Pool Only", &text)));
        }
        if let Some(ends) = self.spa_ends {
            let minutes = (ends - now()).as_secs() / 60;
            let text = format!("{}:{:02} remaining", minutes / 60, minutes % 60);
            frames.push(([1, 3], display_payload("Spa-CountDn", &text)));
        }

        state.send_modify(|s| {
            for (kind, payload) in frames {
                s.apply(Ok(Frame { kind, payload }), now());
            }
        });
    }
}

pub(in crate::hydro) struct Sim {
    pub(in crate::hydro) controls: Controls,
    pub(in crate::hydro) state: watch::Receiver<PoolState>,
    panel: Arc<Mutex<Panel>>,
    pub(in crate::hydro) heater: Heater,
}

impl Sim {
    /// Starts the panel and waits until its mode counts as settled.
    pub(in crate::hydro) async fn start(panel: Panel) -> Self {
        Self::start_with(panel, true).await
    }

    async fn start_with(panel: Panel, can_control: bool) -> Self {
        let sim = Self::start_unsettled(panel, can_control);
        tokio::time::sleep(Duration::from_secs(60)).await;
        sim
    }

    fn start_unsettled(panel: Panel, can_control: bool) -> Self {
        let (tx, rx) = watch::channel(PoolState {
            connected: true,
            ..Default::default()
        });
        let (keys_tx, mut keys) = mpsc::channel::<KeyPress>(1);
        let heater = heater();
        let panel = Arc::new(Mutex::new(panel));
        panel.lock().unwrap().report(&tx);

        let (shared, relay) = (panel.clone(), heater.clone());
        tokio::spawn(async move {
            let mut reports = tokio::time::interval(LED_PERIOD);
            loop {
                tokio::select! {
                    _ = reports.tick() => {
                        let mut panel = shared.lock().unwrap();
                        panel.tick();
                        panel.report(&tx);
                    }
                    press = keys.recv() => {
                        let Some(press) = press else { return };
                        assert!(now() <= press.expires);
                        let fate = shared.lock().unwrap().fates.pop_front();
                        if fate == Some(Fate::NotSent) {
                            continue;
                        }
                        let _ = press.sent.send(());
                        if fate == Some(Fate::Lost) {
                            continue;
                        }
                        let heating = relay.is_on().await;
                        tokio::time::sleep(PRESS_LAG).await;
                        let mut panel = shared.lock().unwrap();
                        panel.heater_was_on_during_press |= heating;
                        panel.press(press.key);
                        panel.report(&tx);
                    }
                }
            }
        });

        let controls = Controls::new(rx.clone(), keys_tx, heater.clone(), Handle::current());
        tokio::spawn(mode_watch::run(
            rx.clone(),
            heater.clone(),
            can_control.then(|| controls.clone()),
        ));
        Self {
            controls,
            state: rx,
            panel,
            heater,
        }
    }

    pub(in crate::hydro) fn panel(&self) -> MutexGuard<'_, Panel> {
        self.panel.lock().unwrap()
    }

    pub(in crate::hydro) fn keys(&self) -> Vec<Key> {
        self.panel().presses.iter().map(|(key, _)| *key).collect()
    }

    fn step(&self) -> Option<Step> {
        self.controls.mode_change().map(|c| c.step)
    }

    /// Switches and waits for the end.
    pub(in crate::hydro) async fn switch(&self, target: TargetMode) -> Result<(), ControlError> {
        assert_eq!(
            self.controls.start_mode_change(target),
            Ok(Outcome::Changed)
        );
        let give_up = now() + LONG;
        loop {
            let change = self.controls.mode_change().unwrap();
            match change.step {
                Step::Done => return Ok(()),
                Step::Failed => return Err(change.error.unwrap()),
                _ => assert!(now() < give_up, "stuck at {:?}", change.step),
            }
            tokio::time::sleep(PRESS_LAG).await;
        }
    }
}

fn heater() -> Heater {
    Heater::new(&HeaterConfig { control_pin: 10 }, &gpio_with_memory()).unwrap()
}

/// Outputs that remember their level.
pub(in crate::hydro) fn gpio_with_memory() -> crate::hydro::gpio::MockGpio {
    use crate::hydro::gpio::{MockGpio, MockOutputPin, MockPin};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    let mut gpio = MockGpio::new();
    gpio.expect_get().returning(|_| {
        let mut pin = MockPin::new();
        pin.expect_into_output_low().returning(|| {
            let level = Arc::new(AtomicBool::new(false));
            let (on, off, read) = (level.clone(), level.clone(), level);
            let mut output = MockOutputPin::new();
            output.expect_on().returning(move || on.store(true, SeqCst));
            output
                .expect_off()
                .returning(move || off.store(false, SeqCst));
            output.expect_is_on().returning(move || read.load(SeqCst));
            Box::new(output)
        });
        Ok(Box::new(pin))
    });
    gpio
}

#[tokio::test(start_paused = true)]
async fn turns_the_filter_back_on_after_the_valves() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;

    assert_eq!(sim.switch(TargetMode::Pool).await, Ok(()));

    let panel = sim.panel();
    let [(Key::PoolSpa, switched), (Key::Filter, restored)] = panel.presses[..] else {
        panic!("{:?}", panel.presses);
    };
    assert!(restored - switched >= VALVE_TIME + VALVE_MARGIN);
    assert_eq!(panel.mode, PoolMode::Pool);
    assert!(panel.filter);
}

#[tokio::test(start_paused = true)]
async fn leaves_a_filter_alone_that_came_back_by_itself() {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.restores_filter = true;
    let sim = Sim::start(panel).await;

    assert_eq!(sim.switch(TargetMode::Spa).await, Ok(()));
    assert_eq!(sim.keys(), [Key::PoolSpa]);
    assert!(sim.panel().filter);
}

#[tokio::test(start_paused = true)]
async fn leaves_a_filter_off_that_was_off() {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.filter = false;
    let sim = Sim::start(panel).await;

    assert_eq!(sim.switch(TargetMode::Pool).await, Ok(()));
    assert_eq!(sim.keys(), [Key::PoolSpa]);
    assert!(!sim.panel().filter);
}

#[tokio::test(start_paused = true)]
async fn waits_longer_if_the_display_says_so() {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.valve_time = Duration::from_secs(90);
    let sim = Sim::start(panel).await;

    // The panel itself fails the test if Filter is pressed too early.
    assert_eq!(sim.switch(TargetMode::Pool).await, Ok(()));
    let presses = &sim.panel().presses;
    assert!(presses[1].1 - presses[0].1 >= Duration::from_secs(100));
}

#[rstest]
#[case::lost_once(vec![Fate::Lost])]
#[case::lost_repeatedly(vec![Fate::Lost; MAX_PRESSES - 1])]
#[case::no_chance_to_send(vec![Fate::NotSent])]
#[case::filter_press_lost(vec![Fate::Registers, Fate::Lost, Fate::NotSent])]
#[tokio::test(start_paused = true)]
async fn retries_lost_presses_without_overshooting(#[case] fates: Vec<Fate>) {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.fates = fates.into();
    let sim = Sim::start(panel).await;

    assert_eq!(sim.switch(TargetMode::Pool).await, Ok(()));
    assert_eq!(sim.keys(), [Key::PoolSpa, Key::Filter]);
    assert_eq!(sim.panel().mode, PoolMode::Pool);
    assert!(sim.panel().filter);
}

#[tokio::test(start_paused = true)]
async fn presses_on_through_spillover() {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.spillover_enabled = true;
    let sim = Sim::start(panel).await;

    assert_eq!(sim.switch(TargetMode::Pool).await, Ok(()));
    assert_eq!(sim.keys(), [Key::PoolSpa, Key::PoolSpa, Key::Filter]);
    assert_eq!(sim.panel().mode, PoolMode::Pool);
}

#[tokio::test(start_paused = true)]
async fn gives_up_when_nothing_registers() {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.fates = vec![Fate::Lost; 100].into();
    let sim = Sim::start(panel).await;

    let result = sim.switch(TargetMode::Pool).await;
    assert_eq!(result, Err(ControlError::NoReaction));
    assert_eq!(sim.panel().fates.len(), 100 - MAX_PRESSES);
    assert!(sim.panel().filter);
}

#[tokio::test(start_paused = true)]
async fn reports_a_filter_that_stays_off() {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.filter_works = false;
    let sim = Sim::start(panel).await;

    let result = sim.switch(TargetMode::Pool).await;
    assert_eq!(result, Err(ControlError::FilterStayedOff));
}

#[tokio::test(start_paused = true)]
async fn keeps_the_heater_off_during_a_switch() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);

    sim.controls.start_mode_change(TargetMode::Pool).unwrap();
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(sim.step(), Some(Step::ValvesTurning));
    assert!(!heater.on().await);
    assert!(!heater.is_on().await);

    tokio::time::sleep(LONG).await;
    assert_eq!(sim.step(), Some(Step::Done));
    assert!(!sim.panel().heater_was_on_during_press);
    // Not turned back on by itself, but allowed again.
    assert!(!heater.is_on().await);
    assert!(heater.on().await);
}

#[tokio::test(start_paused = true)]
async fn allows_one_change_at_a_time() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    sim.controls.start_mode_change(TargetMode::Pool).unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;

    let again = sim.controls.start_mode_change(TargetMode::Spa);
    assert_eq!(again, Err(ControlError::Busy));
    assert_eq!(
        sim.controls.set(Equipment::PoolLight, true).await,
        Err(ControlError::Busy)
    );

    tokio::time::sleep(LONG).await;
    assert_eq!(sim.step(), Some(Step::Done));
    assert_eq!(
        sim.controls.set(Equipment::PoolLight, true).await,
        Ok(Outcome::Changed)
    );
}

#[tokio::test(start_paused = true)]
async fn waits_after_a_change_made_at_the_panel() {
    let sim = Sim::start(Panel::new(PoolMode::Pool)).await;
    sim.panel().next_mode();
    tokio::time::sleep(Duration::from_secs(5)).await;

    let result = sim.controls.start_mode_change(TargetMode::Pool);
    assert_eq!(result, Err(ControlError::ValvesTurning));

    tokio::time::sleep(Duration::from_secs(60)).await;
    let result = sim.controls.start_mode_change(TargetMode::Pool);
    assert_eq!(result, Ok(Outcome::Changed));
}

/// After a restart, a change may have been under way that we never saw start.
#[tokio::test(start_paused = true)]
async fn waits_after_first_contact() {
    let sim = Sim::start_unsettled(Panel::new(PoolMode::Pool), true);
    let result = sim.controls.start_mode_change(TargetMode::Spa);
    assert_eq!(result, Err(ControlError::ValvesTurning));
}

#[tokio::test(start_paused = true)]
async fn stops_if_someone_else_switches_meanwhile() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    sim.controls.start_mode_change(TargetMode::Pool).unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    sim.panel().next_mode();
    tokio::time::sleep(LONG).await;

    let error = sim.controls.mode_change().unwrap().error;
    assert_eq!(error, Some(ControlError::ChangedElsewhere));
    assert_eq!(sim.keys(), [Key::PoolSpa]);
}

#[tokio::test(start_paused = true)]
async fn stops_for_service_mode() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    sim.controls.start_mode_change(TargetMode::Pool).unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    sim.panel().service = true;
    tokio::time::sleep(LONG).await;

    let locked = ControlError::Blocked(Blocked::LockedOut);
    assert_eq!(sim.controls.mode_change().unwrap().error, Some(locked));
    assert_eq!(sim.keys(), [Key::PoolSpa]);
    assert_eq!(
        sim.controls.set(Equipment::PoolLight, true).await,
        Err(locked)
    );
}

#[tokio::test(start_paused = true)]
async fn stops_when_contact_is_lost() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    sim.controls.start_mode_change(TargetMode::Pool).unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    sim.panel().silent = true;
    tokio::time::sleep(LONG).await;

    let no_contact = ControlError::Blocked(Blocked::NoContact);
    assert_eq!(sim.controls.mode_change().unwrap().error, Some(no_contact));
    assert_eq!(sim.keys(), [Key::PoolSpa]);
}

/// With no news after a press, it may well have worked. Don't press again.
#[tokio::test(start_paused = true)]
async fn does_not_repeat_a_press_it_cannot_judge() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    sim.panel().silent = true;

    let result = sim.controls.set(Equipment::PoolLight, true).await;
    assert_eq!(result, Err(ControlError::Blocked(Blocked::NoContact)));
    assert_eq!(sim.keys(), [Key::Lights]);
}

#[tokio::test(start_paused = true)]
async fn does_nothing_when_already_there() {
    let sim = Sim::start(Panel::new(PoolMode::Spa)).await;
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);

    let mode = sim.controls.start_mode_change(TargetMode::Spa);
    assert_eq!(mode, Ok(Outcome::AlreadyDone));
    let light = sim.controls.set(Equipment::PoolLight, false).await;
    assert_eq!(light, Ok(Outcome::AlreadyDone));
    assert!(sim.keys().is_empty());
    assert!(heater.is_on().await);
}

#[tokio::test(start_paused = true)]
async fn switches_the_light_on_and_off() {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.fates = vec![Fate::Lost, Fate::NotSent].into();
    let sim = Sim::start(panel).await;

    assert_eq!(
        sim.controls.set(Equipment::PoolLight, true).await,
        Ok(Outcome::Changed)
    );
    assert!(sim.panel().light);
    assert_eq!(
        sim.controls.set(Equipment::PoolLight, false).await,
        Ok(Outcome::Changed)
    );
    assert!(!sim.panel().light);
    assert_eq!(sim.keys(), [Key::Lights, Key::Lights]);
}

/// A panel in spa mode whose time runs out `minutes` after the start.
fn spa_ending_in(minutes: u64) -> Panel {
    let mut panel = Panel::new(PoolMode::Spa);
    panel.spa_ends = Some(now() + Duration::from_secs(minutes * 60));
    panel
}

#[tokio::test(start_paused = true)]
async fn finishes_the_job_when_spa_time_runs_out() {
    let sim = Sim::start(spa_ending_in(10)).await;
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);

    tokio::time::sleep(Duration::from_secs(8 * 60)).await;
    assert!(heater.is_on().await);
    assert_eq!(sim.step(), None);

    // 20 seconds after the end. The panel fails the test if Filter is pressed
    // while the valves turn.
    tokio::time::sleep(Duration::from_secs(80)).await;
    assert_eq!(sim.panel().mode, PoolMode::Pool);
    assert_eq!(sim.step(), Some(Step::ValvesTurning));
    assert!(!heater.is_on().await);
    assert!(!heater.on().await);
    assert_eq!(
        sim.controls.set(Equipment::PoolLight, true).await,
        Err(ControlError::Busy)
    );

    tokio::time::sleep(LONG).await;
    assert_eq!(sim.step(), Some(Step::Done));
    assert_eq!(sim.keys(), [Key::Filter]);
    assert!(sim.panel().filter);
    assert!(!heater.is_on().await);
    assert!(heater.on().await);
}

#[tokio::test(start_paused = true)]
async fn retries_the_filter_when_spa_time_runs_out() {
    let mut panel = spa_ending_in(10);
    panel.fates = vec![Fate::Lost, Fate::NotSent].into();
    let sim = Sim::start(panel).await;
    tokio::time::sleep(LONG).await;

    assert_eq!(sim.keys(), [Key::Filter]);
    assert!(sim.panel().filter);
}

#[tokio::test(start_paused = true)]
async fn leaves_the_filter_off_if_it_was_off_when_spa_time_ran_out() {
    let mut panel = spa_ending_in(10);
    panel.filter = false;
    let sim = Sim::start(panel).await;
    tokio::time::sleep(LONG).await;

    assert_eq!(sim.panel().mode, PoolMode::Pool);
    assert!(sim.keys().is_empty());
}

/// Someone at the remote may want the filter off; only the heater is ours.
#[tokio::test(start_paused = true)]
async fn only_stops_the_heater_for_a_change_made_elsewhere() {
    let sim = Sim::start(spa_ending_in(60)).await;
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);

    {
        let mut panel = sim.panel();
        panel.spa_ends = None;
        panel.next_mode();
    }
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!heater.is_on().await);
    assert!(!heater.on().await);

    tokio::time::sleep(LONG).await;
    assert!(sim.keys().is_empty());
    assert!(!sim.panel().filter);
    assert!(heater.on().await);
}

#[tokio::test(start_paused = true)]
async fn read_only_still_stops_the_heater_when_spa_time_runs_out() {
    let sim = Sim::start_with(spa_ending_in(10), false).await;
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);
    tokio::time::sleep(LONG).await;

    assert_eq!(sim.panel().mode, PoolMode::Pool);
    assert!(!heater.is_on().await);
    assert!(sim.keys().is_empty());
}

/// First contact is not a change: a running heater is left alone.
#[tokio::test(start_paused = true)]
async fn first_contact_leaves_the_heater_on() {
    let sim = Sim::start_unsettled(Panel::new(PoolMode::Spa), true);
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);
    tokio::time::sleep(LONG).await;
    assert!(heater.is_on().await);
}

#[rstest]
#[case(Equipment::PoolLight, Key::Lights)]
#[case(Equipment::SpaLight, Key::Aux1)]
#[case(Equipment::Filter, Key::Filter)]
#[tokio::test(start_paused = true)]
async fn switches_each_piece_of_equipment(#[case] equipment: Equipment, #[case] key: Key) {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.filter = false;
    let sim = Sim::start(panel).await;

    assert_eq!(
        sim.controls.set(equipment, true).await,
        Ok(Outcome::Changed)
    );
    assert_eq!(
        sim.controls.set(equipment, false).await,
        Ok(Outcome::Changed)
    );
    assert_eq!(sim.keys(), [key, key]);
}

/// The web app hangs up after 15 seconds, and would never show the reason.
#[tokio::test(start_paused = true)]
async fn says_a_light_did_not_react_before_the_web_app_hangs_up() {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.fates = vec![Fate::Lost; 100].into();
    let sim = Sim::start(panel).await;

    let started = now();
    let result = sim.controls.set(Equipment::PoolLight, true).await;
    assert_eq!(result, Err(ControlError::NoReaction));
    assert!(now() - started < Duration::from_secs(14));
}

#[tokio::test(start_paused = true)]
async fn turning_the_filter_off_stops_the_heater_first() {
    let sim = Sim::start(Panel::new(PoolMode::Pool)).await;
    let mut heater = sim.heater.clone();
    assert!(heater.on().await);

    let result = sim.controls.set(Equipment::Filter, false).await;
    assert_eq!(result, Ok(Outcome::Changed));
    assert!(!sim.panel().heater_was_on_during_press);
    assert!(!heater.is_on().await);
}

#[tokio::test(start_paused = true)]
async fn refuses_the_filter_while_the_valves_turn() {
    let sim = Sim::start(Panel::new(PoolMode::Pool)).await;
    sim.panel().next_mode();
    tokio::time::sleep(Duration::from_secs(5)).await;

    for on in [true, false] {
        let result = sim.controls.set(Equipment::Filter, on).await;
        assert_eq!(result, Err(ControlError::ValvesTurning));
    }
}

#[tokio::test(start_paused = true)]
async fn presses_menu_keys_once() {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.fates = vec![Fate::Registers, Fate::NotSent].into();
    let sim = Sim::start(panel).await;

    assert_eq!(sim.controls.press_menu_key(MenuKey::Menu).await, Ok(()));
    let unsent = sim.controls.press_menu_key(MenuKey::Right).await;
    assert_eq!(unsent, Err(ControlError::NoReaction));
    tokio::time::sleep(LONG).await;
    assert_eq!(sim.keys(), [Key::Menu]);
}

#[tokio::test(start_paused = true)]
async fn never_changes_the_configuration_menu() {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.display = ["Configuration", "Menu-Unlocked"];
    let sim = Sim::start(panel).await;

    for key in [MenuKey::Plus, MenuKey::Minus] {
        let result = sim.controls.press_menu_key(key).await;
        assert_eq!(result, Err(ControlError::ConfigurationMenu));
    }
    // Leaving it is fine.
    assert_eq!(sim.controls.press_menu_key(MenuKey::Menu).await, Ok(()));
}
