//! One owner of a pool's registration table. Requests carry no borrowed
//! state. S3 I/O runs on callers or on the bounded idle cleanup worker.
use super::{Duration, Entry, JoinHandle, State, thread};
use std::{io, sync::mpsc};

type Task = Box<dyn FnOnce(&mut State) + Send>;

pub(super) struct Owner {
    tasks: Option<mpsc::Sender<Task>>,
    worker: Option<JoinHandle<()>>,
}

impl Owner {
    pub(super) fn new(idle: Duration) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Task>();
        let (release, retired) = mpsc::sync_channel::<Entry>(1);
        let cleaner = thread::Builder::new()
            .name("s3graph-pin-release".into())
            .spawn(move || {
                for entry in retired {
                    drop(entry);
                }
            })?;
        let worker = thread::Builder::new()
            .name("s3graph-pin-owner".into())
            .spawn(move || {
                let mut state = State::default();
                loop {
                    if let Some(start) = state.idle_since {
                        match rx.recv_timeout(idle.saturating_sub(start.elapsed())) {
                            Ok(task) => task(&mut state),
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if let Some(entry) = state.drain_idle() {
                                    let _ = release.send(entry);
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else if let Ok(task) = rx.recv() {
                        task(&mut state)
                    } else {
                        break;
                    }
                }
                drop(release);
                let _ = cleaner.join();
            })?;
        Ok(Self {
            tasks: Some(tx),
            worker: Some(worker),
        })
    }

    pub(super) fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut State) -> R + Send + 'static,
    ) -> R {
        // At most one outstanding call per requesting thread.
        let (tx, rx) = mpsc::channel();
        self.tasks
            .as_ref()
            .unwrap()
            .send(Box::new(move |s| {
                let _ = tx.send(f(s));
            }))
            .expect("pin owner stopped");
        rx.recv().expect("pin owner stopped")
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        drop(self.tasks.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
