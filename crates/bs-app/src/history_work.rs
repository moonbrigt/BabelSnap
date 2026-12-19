//! Serialize history operations off the single-threaded controller. An export,
//! search or clear issued right after delivery must see all earlier writes.
use std::{path::PathBuf, sync::Arc, time::Instant};

use bs_core::{HistoryQuery, HistoryRetention, NewHistoryEntry};
use bs_platform::diagnostics::{Stage, Trace};
use tokio::{sync::mpsc, task::JoinHandle};
use uuid::Uuid;

use crate::{
    commands::{Event, TranslationOutcome},
    controller::{AppError, AppResult, AppService, now_ms},
};

pub(crate) struct Record {
    id: Uuid,
    entry: NewHistoryEntry,
    created: i64,
    retention: HistoryRetention,
    trace: Trace,
    ack: Option<tokio::sync::oneshot::Sender<bool>>,
}

pub(crate) enum Work {
    Record(Record),
    Export(TranslationOutcome, PathBuf),
    Image(crate::io_work::ImageExport, PathBuf),
    Delete(String),
    Purge(HistoryRetention, i64),
    Clear,
    Search(i32, HistoryQuery, HistoryRetention),
    #[cfg(test)]
    Pause(std::sync::mpsc::Receiver<()>),
    Stop,
}

type Update = AppResult<Option<Event>>;

pub(crate) struct Queue {
    work: mpsc::Sender<Work>,
    updates: mpsc::UnboundedSender<Update>,
}

impl Queue {
    pub fn start(service: &Arc<AppService>) -> (mpsc::UnboundedReceiver<Update>, JoinHandle<()>) {
        let (work, mut jobs) = mpsc::channel(64);
        let (updates, receiver) = mpsc::unbounded_channel();
        assert!(
            service
                .history_work
                .set(Self {
                    work,
                    updates: updates.clone()
                })
                .is_ok()
        );
        let weak = Arc::downgrade(service);
        let task = tokio::spawn(async move {
            let mut pending = None;
            loop {
                let work = match pending.take() {
                    Some(work) => work,
                    None => match jobs.recv().await {
                        Some(work) => work,
                        None => break,
                    },
                };
                if matches!(work, Work::Stop) {
                    break;
                }
                let Some(service) = weak.upgrade() else { break };
                // Only combine records already waiting. Never wait to fill a batch,
                // and never let records pass a search, an export or a clear.
                let task = if let Work::Record(first) = work {
                    let retention = first.retention;
                    let mut records = vec![first];
                    while records.len() < 32 {
                        match jobs.try_recv() {
                            Ok(Work::Record(next)) if next.retention == retention => {
                                records.push(next)
                            }
                            Ok(other) => {
                                pending = Some(other);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    tokio::task::spawn_blocking(move || service.record_pending(records))
                } else {
                    tokio::task::spawn_blocking(move || service.run_history(work))
                };
                let result = task.await.unwrap_or(Err(AppError::Message("history-busy")));
                if updates.send(result).is_err() {
                    break;
                }
            }
        });
        (receiver, task)
    }

    pub fn submit(&self, work: Work) -> AppResult<()> {
        self.work
            .try_send(work)
            .map_err(|_| AppError::Message("history-busy"))
    }

    pub async fn shutdown(&self, task: JoinHandle<()>) {
        let _ = self.work.send(Work::Stop).await;
        let _ = task.await;
    }
}

impl AppService {
    pub(crate) fn history_queue(&self) -> &Queue {
        self.history_work
            .get()
            .expect("history worker started before command dispatch")
    }

    pub(crate) fn enqueue_search(&self, ticket: i32, query: HistoryQuery) -> AppResult<()> {
        let retention = self.settings.general()?.history_retention;
        self.history_queue()
            .submit(Work::Search(ticket, query, retention))
    }

    pub(crate) fn enqueue_history_traced(
        &self,
        entry: NewHistoryEntry,
        trace: Trace,
    ) -> Option<String> {
        let Some(queue) = self.history_work.get() else {
            // Services used without an event loop have no pending exports.
            return self.record_translation(&entry).ok().flatten();
        };
        match self.settings.general() {
            Ok(settings) if settings.history_retention == HistoryRetention::Off => return None,
            Ok(settings) => {
                let id = Uuid::new_v4();
                match queue.submit(Work::Record(Record {
                    id,
                    entry,
                    created: now_ms(),
                    retention: settings.history_retention,
                    trace,
                    ack: None,
                })) {
                    Ok(()) => return Some(id.to_string()),
                    Err(error) => {
                        let _ = queue.updates.send(Err(error));
                        return None;
                    }
                }
            }
            Err(_) => {}
        }
        let _ = queue.updates.send(Err(AppError::Message("history-write")));
        None
    }

    pub(crate) fn document_history(
        &self,
        entry: NewHistoryEntry,
        retention: HistoryRetention,
    ) -> bs_docs::HistoryWrite {
        use bs_docs::HistoryWrite;
        let Some(queue) = self.history_work.get() else {
            return HistoryWrite::Finished(self.record_translation(&entry).is_ok());
        };
        let (ack, receipt) = tokio::sync::oneshot::channel();
        let work = Work::Record(Record {
            id: Uuid::new_v4(),
            entry,
            created: now_ms(),
            retention,
            trace: Trace::start(),
            ack: Some(ack),
        });
        match queue.submit(work) {
            Ok(()) => HistoryWrite::Pending(receipt),
            Err(_) => HistoryWrite::Finished(false),
        }
    }

    fn record_pending(&self, records: Vec<Record>) -> Update {
        let started = Instant::now();
        let write = || -> AppResult<()> {
            // Eligibility is fixed when the result is accepted. Do not
            // retroactively skip a pending write and acknowledge it as saved.
            let retention = records[0].retention;
            self.history_for(retention)?.record_batch(
                records.iter().map(|r| (r.id, &r.entry, r.created)),
                retention,
            )?;
            Ok(())
        };
        let saved = write().is_ok();
        let elapsed = started.elapsed();
        let mut report_failure = false;
        for record in records {
            record.trace.duration(Stage::HistoryWrite, elapsed);
            if let Some(ack) = record.ack {
                let _ = ack.send(saved);
            } else if !saved {
                report_failure = true;
            }
        }
        if report_failure {
            return Err(AppError::Message("history-write"));
        }
        Ok(None)
    }

    fn run_history(&self, work: Work) -> Update {
        match work {
            Work::Record(_) => unreachable!("records handled by the ordered batch writer"),
            Work::Search(ticket, query, retention) => Ok(Some(Event::History(
                ticket,
                self.search_with_retention(&query, retention),
            ))),
            Work::Export(outcome, dir) => self
                .save_text_markdown(&dir, outcome.entry, outcome.history_id.as_deref())
                .map(|path| Some(Event::Exported(path))),
            Work::Image(export, dir) => self
                .save_translated_image(&dir, &export)
                .map(|path| Some(Event::Exported(path))),
            Work::Delete(id) => self.delete_history(&id).map(|()| None),
            Work::Purge(retention, changed_at) => {
                self.history()?.purge_expired(retention, changed_at)?;
                Ok(None)
            }
            Work::Clear => self
                .clear_history()
                .map(|()| Some(Event::Notice("history-cleared"))),
            #[cfg(test)]
            Work::Pause(rx) => {
                // The test owns the only sender and drops it on failure.
                rx.recv().expect("release test writer");
                Ok(None)
            }
            Work::Stop => unreachable!(),
        }
    }
}
