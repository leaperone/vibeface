//! Dedicated SQLite worker threads owning the single writer and read-only reader connections.
use super::Store;
use crate::identity::NetworkState;
use anyhow::{Context, Result, anyhow};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::sync::{Mutex, mpsc, oneshot, watch};

const CAPACITY: usize = 64;

type Job = Box<dyn FnOnce(&mut Store) -> bool + Send>;
struct Request {
    operation: &'static str,
    job: Job,
}

#[derive(Debug)]
pub(crate) enum StoreCallError {
    NotAdmitted,
    OutcomeUnknown,
}

impl std::fmt::Display for StoreCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAdmitted => "database is closed; operation was not admitted",
            Self::OutcomeUnknown => {
                "database worker stopped; accepted operation outcome is unknown"
            }
        })
    }
}
impl std::error::Error for StoreCallError {}

fn unconfirmed_operation() -> anyhow::Error {
    anyhow!(StoreCallError::OutcomeUnknown).context(vibeface_protocol::OutcomeUnknown(
        "database worker stopped; check the original operation before retrying".into(),
    ))
}

struct Lane {
    admission: Mutex<Option<mpsc::Sender<Request>>>,
    done: watch::Receiver<bool>,
    worker: StdMutex<Option<JoinHandle<()>>>,
}

impl Lane {
    fn start(
        name: &'static str,
        open: impl FnOnce() -> Result<Store> + Send + 'static,
    ) -> Result<(Self, oneshot::Receiver<Result<()>>)> {
        let (sender, mut receiver) = mpsc::channel::<Request>(CAPACITY);
        let (ready_tx, ready) = oneshot::channel();
        let (done_tx, done) = watch::channel(false);
        let worker = thread::Builder::new().name(name.into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut store = match open() {
                    Ok(store) => store,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                while let Some(request) = receiver.blocking_recv() {
                    let healthy = (request.job)(&mut store);
                    if !healthy {
                        tracing::error!(
                            worker = name,
                            operation = request.operation,
                            "database worker stopped after an operation panic"
                        );
                        break;
                    }
                }
            }));
            if result.is_err() {
                tracing::error!(worker = name, "database worker exited after a panic");
            }
            let _ = done_tx.send(true);
        })?;
        Ok((
            Self {
                admission: Mutex::new(Some(sender)),
                done,
                worker: StdMutex::new(Some(worker)),
            },
            ready,
        ))
    }

    async fn call<T: Send + 'static>(
        &self,
        operation: &'static str,
        job: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let sender = self.admission.lock().await;
        let Some(sender) = sender.as_ref() else {
            return Err(StoreCallError::NotAdmitted.into());
        };
        let permit = sender
            .reserve()
            .await
            .map_err(|_| StoreCallError::NotAdmitted)?;
        let (reply_tx, reply) = oneshot::channel();
        permit.send(Request {
            operation,
            job: Box::new(move |store| {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(store))) {
                    Ok(result) => {
                        let _ = reply_tx.send(result);
                        true
                    }
                    Err(_) => {
                        let _ = reply_tx.send(Err(unconfirmed_operation()));
                        false
                    }
                }
            }),
        });
        reply.await.map_err(|_| unconfirmed_operation())?
    }

    async fn shutdown(&self) {
        self.admission.lock().await.take();
        let mut done = self.done.clone();
        while !*done.borrow() {
            if tokio::time::timeout(Duration::from_secs(5), done.changed())
                .await
                .is_err()
            {
                break;
            }
        }
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(worker) = worker {
            let _ = tokio::task::spawn_blocking(move || worker.join()).await;
        }
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.admission.get_mut().take();
        if let Some(worker) = self
            .worker
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = worker.join();
        }
    }
}

#[derive(Clone)]
#[allow(dead_code)]
pub(crate) enum ClientAuthorityState {
    Initializing,
    Updating,
    Ready(Option<Arc<NetworkState>>),
    Unavailable,
}

impl ClientAuthorityState {
    pub(crate) fn pending(&self) -> bool {
        matches!(self, Self::Initializing | Self::Updating)
    }
}

pub(crate) type ClientMembership = (u64, ClientAuthorityState);

struct MembershipPublication {
    dirty: Arc<AtomicBool>,
    authority: watch::Sender<ClientMembership>,
    changed: watch::Sender<u64>,
}

impl MembershipPublication {
    fn refresh(&self, store: &Store) -> Result<()> {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        let state = match store.network()? {
            Some(network) => store.trust_bundle(&network)?,
            None => None,
        };
        let previous = self.authority.borrow().clone();
        let unchanged = matches!(&previous.1, ClientAuthorityState::Ready(prev) if prev.as_deref() == state.as_ref());
        if !unchanged {
            let generation = previous.0.saturating_add(1);
            self.authority
                .send_replace((generation, ClientAuthorityState::Ready(state.map(Arc::new))));
            self.changed.send_replace(generation);
        } else {
            self.changed.send_modify(|_| {});
        }
        Ok(())
    }
}

pub struct StoreActor {
    writer: Lane,
    reader: Option<Lane>,
    publication: Option<Arc<MembershipPublication>>,
}

impl StoreActor {
    pub(crate) async fn open(
        path: PathBuf,
        process_lock: Arc<std::fs::File>,
        initialize: impl FnOnce(&mut Store) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let writer_path = path.clone();
        let reader_lock = process_lock.clone();
        let (writer, ready) = Lane::start("store-writer", move || {
            let mut store = Store::open(writer_path)?;
            store.attach_process_lock(process_lock);
            initialize(&mut store)?;
            Ok(store)
        })?;
        ready
            .await
            .context("database writer failed during startup")??;
        let (reader, ready) = Lane::start("store-reader", move || {
            let mut store = Store::open_readonly(path)?;
            store.attach_process_lock(reader_lock);
            Ok(store)
        })?;
        ready
            .await
            .context("database reader failed during startup")??;
        Ok(Self {
            writer,
            reader: Some(reader),
            publication: None,
        })
    }

    pub(crate) fn set_publication(
        &mut self,
        authority: watch::Sender<ClientMembership>,
        changed: watch::Sender<u64>,
    ) {
        self.publication = Some(Arc::new(MembershipPublication {
            dirty: Arc::new(AtomicBool::new(true)),
            authority,
            changed,
        }));
    }

    pub(crate) fn mark_membership_dirty(&self) {
        if let Some(pub_) = &self.publication {
            pub_.dirty.store(true, Ordering::Release);
        }
    }

    pub(crate) async fn refresh_membership(&self) -> Result<()> {
        let Some(pub_) = self.publication.clone() else {
            return Ok(());
        };
        self.writer
            .call("membership.refresh", move |store| pub_.refresh(store))
            .await
    }

    pub(crate) async fn call<T: Send + 'static>(
        &self,
        operation: &'static str,
        job: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.writer.call(operation, job).await
    }

    pub(crate) async fn read<T: Send + 'static>(
        &self,
        operation: &'static str,
        job: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        match &self.reader {
            Some(reader) => reader.call(operation, job).await,
            None => self.writer.call(operation, job).await,
        }
    }

    pub(crate) async fn shutdown(&self) {
        if let Some(reader) = &self.reader {
            reader.shutdown().await;
        }
        self.writer.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_store_response_is_unknown_to_mcp_and_internal_callers() {
        let error = unconfirmed_operation();
        assert!(matches!(
            error.downcast_ref::<StoreCallError>(),
            Some(StoreCallError::OutcomeUnknown)
        ));
        let result = vibeface_control::mcp::tool_call_error(&error, "internal failure");
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["structuredContent"]["error"]["code"],
            "outcome_unknown"
        );
        let refused =
            vibeface_control::mcp::tool_call_error(&StoreCallError::NotAdmitted.into(), "refused");
        assert!(refused.get("structuredContent").is_none());
    }
}
