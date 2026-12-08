use std::{
    future::Future,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use tokio::task::JoinHandle;

#[derive(Default)]
pub(crate) struct LatestJob {
    generation: AtomicU64,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl LatestJob {
    pub fn start<T: Future<Output = ()> + Send + 'static>(&self, run: impl FnOnce(u64) -> T) {
        let mut task = self.task.lock().expect("job slot poisoned");
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if let Some(previous) = task.take() {
            previous.abort();
        }
        *task = Some(tokio::spawn(run(generation)));
    }

    pub fn cancel(&self) {
        let mut task = self.task.lock().expect("job slot poisoned");
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Some(task) = task.take() {
            task.abort();
        }
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Relaxed) == generation
    }
}

impl Drop for LatestJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
