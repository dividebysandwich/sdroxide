use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sdroxide_radio::{
    Complex32, ControlUpdate, EngineConfig, IqSource, RadioError, Result, start_engine,
};
use sdroxide_types::{Command, DeviceCaps, RadioEvent, RadioState};

#[derive(Default)]
struct Link {
    updates: Mutex<Vec<ControlUpdate>>,
    requests: Mutex<Vec<bool>>,
    fail: AtomicBool,
}

struct Rig {
    link: Arc<Link>,
    supports_power: bool,
}

impl IqSource for Rig {
    fn sample_rate(&self) -> f64 {
        48_000.0
    }
    fn center_hz(&self) -> f64 {
        14_100_000.0
    }
    fn set_center_hz(&mut self, _: f64) -> Result<()> {
        Ok(())
    }
    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        std::thread::sleep(Duration::from_millis(5));
        let n = buf.len().min(1024);
        buf[..n].fill(Complex32::new(0.0, 0.0));
        Ok(n)
    }
    fn describe(&self) -> String {
        "rig with remote power".into()
    }
    fn commands_rig_power(&self) -> bool {
        self.supports_power
    }
    fn set_rig_power(&mut self, on: bool) -> Result<()> {
        if self.link.fail.load(Ordering::SeqCst) {
            return Err(RadioError::Msg("control link failed".into()));
        }
        self.link.requests.lock().unwrap().push(on);
        Ok(())
    }
    fn poll_control(&mut self) -> Vec<ControlUpdate> {
        std::mem::take(&mut *self.link.updates.lock().unwrap())
    }
}

fn wait_state(
    rx: &crossbeam_channel::Receiver<RadioEvent>,
    want: impl Fn(&RadioState) -> bool,
) -> RadioState {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(RadioEvent::State(state)) = rx.recv_timeout(Duration::from_millis(100))
            && want(&state)
        {
            return state;
        }
    }
    panic!("expected power state was never published");
}

#[test]
fn power_follows_live_radio_data_and_requests_but_not_sound_card_capture() {
    let link = Arc::new(Link::default());
    let mut h = start_engine(
        Box::new(Rig { link: Arc::clone(&link), supports_power: true }),
        DeviceCaps { audio_mode: true, ..Default::default() },
        EngineConfig::default(),
    );
    let thread = h.thread.take();
    wait_state(&h.event_rx, |s| s.rig_power_on.is_none());

    link.updates.lock().unwrap().push(ControlUpdate::RigPower(true));
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(true));
    let quiet_check = Instant::now() + Duration::from_millis(300);
    while Instant::now() < quiet_check {
        if let Ok(RadioEvent::State(state)) = h.event_rx.recv_timeout(Duration::from_millis(50)) {
            assert_eq!(state.rig_power_on, Some(true), "missing rig data is not proof of OFF");
        }
    }

    h.cmd_tx.send(Command::SetRigPower(false)).unwrap();
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(false));
    let off_at = Instant::now();
    link.updates.lock().unwrap().push(ControlUpdate::RigPower(true));
    let settle_check = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle_check {
        if let Ok(RadioEvent::State(state)) = h.event_rx.recv_timeout(Duration::from_millis(50)) {
            assert_eq!(state.rig_power_on, Some(false), "in-flight data relit PWR after OFF");
        }
    }

    std::thread::sleep(Duration::from_secs(2).saturating_sub(off_at.elapsed()));
    h.cmd_tx.send(Command::SetVolume { rx: sdroxide_types::RxId::Main, v: 0.27 }).unwrap();
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(false) && s.rx[0].volume == 0.27);
    // Capture still returns samples, but only a fresh rig update can prove ON.
    link.updates.lock().unwrap().push(ControlUpdate::RigPower(true));
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(true));

    link.fail.store(true, Ordering::SeqCst);
    h.cmd_tx.send(Command::SetRigPower(false)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "failed power request was not reported");
        match h.event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(RadioEvent::Notice(Some(note))) if note.contains("control link failed") => break,
            Ok(RadioEvent::State(state)) => assert_eq!(state.rig_power_on, Some(true)),
            _ => {}
        }
    }
    h.cmd_tx.send(Command::SetVolume { rx: sdroxide_types::RxId::Main, v: 0.31 }).unwrap();
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(true) && s.rx[0].volume == 0.31);
    assert_eq!(*link.requests.lock().unwrap(), [false]);

    link.fail.store(false, Ordering::SeqCst);
    h.cmd_tx.send(Command::SetRigPower(false)).unwrap();
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(false));
    h.cmd_tx.send(Command::SetRigPower(true)).unwrap();
    h.cmd_tx.send(Command::SetVolume { rx: sdroxide_types::RxId::Main, v: 0.37 }).unwrap();
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(false) && s.rx[0].volume == 0.37);
    assert_eq!(*link.requests.lock().unwrap(), [false, false, true]);
    link.updates.lock().unwrap().push(ControlUpdate::RigPower(true));
    wait_state(&h.event_rx, |s| s.rig_power_on == Some(true));

    drop(h);
    thread.unwrap().join().unwrap();
}

#[test]
fn power_requests_and_observations_are_ignored_without_the_capability() {
    let link = Arc::new(Link::default());
    link.updates.lock().unwrap().push(ControlUpdate::RigPower(true));
    let mut h = start_engine(
        Box::new(Rig { link: Arc::clone(&link), supports_power: false }),
        DeviceCaps::default(),
        EngineConfig::default(),
    );
    let thread = h.thread.take();
    h.cmd_tx.send(Command::SetRigPower(true)).unwrap();
    h.cmd_tx.send(Command::SetVolume { rx: sdroxide_types::RxId::Main, v: 0.37 }).unwrap();
    wait_state(&h.event_rx, |s| s.rig_power_on.is_none() && s.rx[0].volume == 0.37);
    assert!(link.requests.lock().unwrap().is_empty());
    drop(h);
    thread.unwrap().join().unwrap();
}
