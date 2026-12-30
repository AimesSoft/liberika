//! A renderer owns its compiler until all driver calls have returned. A mode
//! change never joins a running compile. It cancels it and replaces the one
//! waiting request, including any model or GPU resources held by that request.

use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
};

#[derive(Default)]
pub(super) struct Cancellation(AtomicBool);

impl Cancellation {
    pub(super) fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

type Task = Box<dyn FnOnce(&Cancellation) + Send>;

#[derive(Default)]
struct State {
    pending: Option<Task>,
    running: Option<Arc<Cancellation>>,
    shutdown: bool,
}

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    wake: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn replace(&self, task: Option<Task>, shutdown: bool) {
        let previous = {
            let mut state = self.lock();
            if let Some(running) = &state.running {
                running.0.store(true, Ordering::Relaxed);
            }
            state.shutdown = shutdown;
            std::mem::replace(&mut state.pending, task)
        };
        self.wake.notify_one();
        drop(previous);
    }

    fn run(&self) {
        let mut state = self.lock();
        loop {
            state = self
                .wake
                .wait_while(state, |s| !s.shutdown && s.pending.is_none())
                .unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return;
            }
            let Some(task) = state.pending.take() else {
                continue;
            };
            let cancellation = Arc::new(Cancellation::default());
            state.running = Some(cancellation.clone());
            drop(state);
            // A panicking driver or optional candidate disconnects its
            // receiver. A later mode can still be compiled by this worker.
            let _ = catch_unwind(AssertUnwindSafe(|| task(&cancellation)));
            state = self.lock();
            state.running = None;
        }
    }
}

pub(super) struct BuildWorker {
    name: &'static str,
    worker: Option<(Arc<Queue>, JoinHandle<()>)>,
}

impl Default for BuildWorker {
    fn default() -> Self {
        Self::new("erika-sr-compile")
    }
}

impl BuildWorker {
    pub(super) fn new(name: &'static str) -> Self {
        Self { name, worker: None }
    }

    pub(super) fn submit<T: Send + 'static>(
        &mut self,
        build: impl FnOnce(&Cancellation) -> T + Send + 'static,
    ) -> io::Result<Receiver<T>> {
        let queue = match &self.worker {
            Some((queue, _)) => queue,
            None => {
                let queue = Arc::new(Queue::default());
                let thread_queue = queue.clone();
                let handle = thread::Builder::new()
                    .name(self.name.into())
                    .spawn(move || thread_queue.run())?;
                &self.worker.insert((queue, handle)).0
            }
        };
        let (sender, receiver) = mpsc::channel();
        let task = Box::new(move |cancel: &Cancellation| {
            if !cancel.cancelled() {
                let result = build(cancel);
                if !cancel.cancelled() {
                    let _ = sender.send(result);
                }
            }
        });
        queue.replace(Some(task), false);
        Ok(receiver)
    }

    pub(super) fn cancel(&mut self) {
        if let Some((queue, _)) = &self.worker {
            queue.replace(None, false);
        }
    }
}

impl Drop for BuildWorker {
    fn drop(&mut self) {
        if let Some((queue, handle)) = self.worker.take() {
            queue.replace(None, true);
            // Native plugins may unload immediately after renderer teardown.
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn a_burst_replaces_queued_work_and_cancels_the_active_build() {
        let mut worker = BuildWorker::new("test-compiler");
        assert!(worker.worker.is_none());
        let (started, active) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (observed, cancelled) = mpsc::channel();
        let first = worker
            .submit(move |cancel| {
                started.send(thread::current().id()).unwrap();
                wait.recv_timeout(TIMEOUT).unwrap();
                observed.send(cancel.cancelled()).unwrap();
            })
            .unwrap();
        let id = active.recv_timeout(TIMEOUT).unwrap();
        let mut previous = None;
        for i in 0..64 {
            let current = worker.submit(move |_| (i, thread::current().id())).unwrap();
            if let Some(replaced) = previous.replace(current) {
                assert_eq!(replaced.try_recv(), Err(mpsc::TryRecvError::Disconnected));
            }
        }
        release.send(()).unwrap();
        assert!(cancelled.recv_timeout(TIMEOUT).unwrap());
        assert_eq!(
            first.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(previous.unwrap().recv_timeout(TIMEOUT).unwrap(), (63, id));
    }

    #[test]
    fn drop_retires_running_work_and_never_starts_a_queued_build() {
        let mut worker = BuildWorker::new("test-teardown");
        let (started, active) = mpsc::channel();
        let (exited, joined) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let _first = worker
            .submit(move |cancel| {
                started.send(()).unwrap();
                wait.recv_timeout(TIMEOUT).unwrap();
                assert!(cancel.cancelled());
                exited.send(()).unwrap();
            })
            .unwrap();
        active.recv_timeout(TIMEOUT).unwrap();
        let second = worker.submit(|_| 2).unwrap();
        worker.cancel();
        release.send(()).unwrap();
        drop(worker);
        assert_eq!(joined.try_recv(), Ok(()));
        assert_eq!(second.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }
}
