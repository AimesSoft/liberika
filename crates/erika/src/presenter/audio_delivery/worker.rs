//! A single device owner, started on demand. Display ticks only publish
//! eligibility changes. Controls are barriers and are checked before PCM.

use std::{
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use crossbeam_channel::{Receiver, Select, Sender, TryRecvError, bounded, unbounded};

use super::{
    Command, Gate, Settings, Snapshot,
    pump::{Pump, Wait},
};
use crate::{
    audio::AudioOutputBackend,
    core::{Player, PlayerAudioFrame},
    trace,
};

// Service device backpressure and the audio-master clock even if no display
// event or new packet arrives. Input wakes an empty queue immediately.
const CLOCK_INTERVAL: Duration = Duration::from_millis(16);

enum Message {
    Run(Gate),
    Control(Command, Sender<(Snapshot, Duration)>),
    Exit,
}

pub(super) struct Worker {
    requested: Option<Gate>,
    commands: Sender<Message>,
    latest: Arc<Mutex<Snapshot>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn spawn(
        player: &Player,
        input: &Receiver<PlayerAudioFrame>,
        gate: Gate,
        settings: Settings,
        build: impl FnOnce() -> Box<dyn AudioOutputBackend> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (commands, events) = unbounded();
        let latest = Arc::new(Mutex::new(Snapshot::default()));
        let published = Arc::clone(&latest);
        let player = player.clone();
        let input = input.clone();
        let thread = thread::Builder::new()
            .name("erika-audio-output".into())
            .spawn(move || {
                // No Send requirement for the native backend. Open, configure,
                // sample, reconfigure and drop it on this one thread.
                let pump = Pump::new(build(), settings);
                run(pump, player, input, events, published, gate);
            })?;
        Ok(Self {
            requested: Some(gate),
            commands,
            latest,
            thread: Some(thread),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    pub fn wake(&mut self, gate: Gate) {
        if self.requested != Some(gate) {
            self.requested = Some(gate);
            let _ = self.commands.send(Message::Run(gate));
        }
    }

    pub fn control(&mut self, command: Command) -> Option<(Snapshot, Duration)> {
        if command.parks() {
            self.requested = None;
        }
        let (tx, rx) = bounded(1);
        self.commands.send(Message::Control(command, tx)).ok()?;
        rx.recv().ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.commands.send(Message::Exit);
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            trace::diagnostic_at(trace::LogLevel::Warn, "Erika audio output thread panicked");
        }
    }
}

fn run(
    mut pump: Pump,
    player: Player,
    input: Receiver<PlayerAudioFrame>,
    events: Receiver<Message>,
    latest: Arc<Mutex<Snapshot>>,
    initial: Gate,
) {
    let mut active = Some(initial);
    let mut both = Select::new_biased();
    both.recv(&events);
    both.recv(&input);
    let mut control_only = Select::new();
    control_only.recv(&events);
    loop {
        // No polling while idle or paused. A control reply is sent only after
        // prior device operations and any in-progress receive have finished.
        let event = if active.is_none() {
            match events.recv() {
                Ok(event) => Some(event),
                Err(_) => break,
            }
        } else {
            match events.try_recv() {
                Ok(event) => Some(event),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            }
        };
        if let Some(event) = event {
            match event {
                Message::Run(next) => active = Some(next),
                Message::Exit => break,
                Message::Control(command, reply) => {
                    if command.parks() {
                        active = None;
                    }
                    let latency = pump.control(&player, command);
                    *latest.lock().unwrap_or_else(|e| e.into_inner()) = pump.current;
                    let _ = reply.send((pump.current, latency));
                }
            }
            continue;
        }
        let Some(gate) = active else {
            continue;
        };
        let status = player.audio_delivery_status();
        if status.generation != gate.generation || !status.playing {
            active = None;
            continue;
        }
        let wait = pump.cycle(&player, &input, gate, status, |snapshot| {
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
        });
        // ready_timeout only observes readiness. Recheck control messages
        // before actually removing a frame, so a racing reset cannot lose
        // the first packet of the new generation.
        match wait {
            Wait::Input => {
                let _ = both.ready_timeout(CLOCK_INTERVAL);
            }
            Wait::Device => {
                let _ = control_only.ready_timeout(CLOCK_INTERVAL);
            }
            Wait::More => {}
            Wait::Finished => active = None,
        }
    }
}
