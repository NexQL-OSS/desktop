//! Cooperative cancellation for long-running background operations (data
//! compare, table transfer, imports) that also hold server-side queries in an
//! [`ActiveQueryRegistry`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nexql_desktop_engine::ActiveQueryRegistry;
use uuid::Uuid;

/// Shared handle held by both the UI (to request cancellation) and the
/// background task (to observe it and register server query IDs).
#[derive(Clone)]
pub struct CancelHandle {
    cancelled: Arc<AtomicBool>,
    registry: ActiveQueryRegistry,
    ids: Arc<std::sync::Mutex<Vec<Uuid>>>,
}

impl Default for CancelHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelHandle {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            registry: ActiveQueryRegistry::default(),
            ids: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    /// The registry to pass to sessions opened for this job so [`cancel`] can
    /// send server-side cancel requests to every active query.
    pub fn registry(&self) -> ActiveQueryRegistry {
        self.registry.clone()
    }

    /// Records a query ID that should be cancelled if the user cancels the job.
    pub fn track(&self, id: Uuid) {
        if let Ok(mut guard) = self.ids.lock() {
            guard.push(id);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Marks the job as cancelled and returns the query IDs to cancel on the
    /// server via [`cancel_server_queries`].
    pub fn request_cancel(&self) -> Vec<Uuid> {
        self.cancelled.store(true, Ordering::SeqCst);
        self.ids
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Cancels all tracked server-side queries. Best-effort: errors are ignored
    /// because a query may have already finished.
    pub async fn cancel_server_queries(&self) {
        let ids = self.request_cancel();
        for id in ids {
            let _ = self.registry.cancel(id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_handle_tracks_ids_and_flips_flag() {
        let handle = CancelHandle::new();
        assert!(!handle.is_cancelled());
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        handle.track(a);
        handle.track(b);
        let ids = handle.request_cancel();
        assert!(handle.is_cancelled());
        assert_eq!(ids, vec![a, b]);
    }
}
