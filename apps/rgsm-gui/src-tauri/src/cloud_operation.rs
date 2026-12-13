use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use rgsm_core::cloud_sync::CloudSyncTaskManager;
use tauri::{AppHandle, Manager};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

#[derive(Default, Debug, PartialEq)]
pub struct Changes {
    pub full: bool,
    pub library: bool,
    pub games: BTreeSet<String>,
}
impl Changes {
    pub fn is_empty(&self) -> bool {
        !self.full && !self.library && self.games.is_empty()
    }
}
#[derive(Clone, Default)]
pub struct CloudOperationState {
    operation_lock: Arc<Mutex<()>>,
    wakeup: Arc<Notify>,
    changes: Arc<std::sync::Mutex<Changes>>,
    sync_cancellation: Arc<std::sync::Mutex<CancellationToken>>,
}

pub async fn run<T>(app: &AppHandle, operation: impl Future<Output = T>) -> T {
    let state = app.state::<CloudOperationState>().inner().clone();
    state.run(operation).await
}

pub async fn run_after_cancelling<T>(app: &AppHandle, operation: impl Future<Output = T>) -> T {
    let manager = Arc::clone(app.state::<Arc<CloudSyncTaskManager>>().inner());
    let state = app.state::<CloudOperationState>().inner().clone();
    state.cancel_sync();
    manager.cancel_all().await;
    run(app, async move {
        manager.cancel_all_and_wait().await;
        state.reset_sync();
        let result = operation.await;
        state.request_sync();
        result
    })
    .await
}

impl CloudOperationState {
    pub async fn run<T>(&self, operation: impl Future<Output = T>) -> T {
        let _guard = self.operation_lock.lock().await;
        operation.await
    }

    /// A Notify permit coalesces requests and retains one wakeup during an active pass.
    pub fn request_game(&self, id: &str) {
        self.changes.lock().unwrap().games.insert(id.to_owned());
        self.wakeup.notify_one();
    }

    pub fn take_changes(&self) -> Changes {
        std::mem::take(&mut *self.changes.lock().unwrap())
    }

    pub fn request_library(&self) {
        self.changes.lock().unwrap().library = true;
        self.wakeup.notify_one();
    }

    pub fn request_sync(&self) {
        self.changes.lock().unwrap().full = true;
        self.wakeup.notify_one();
    }

    pub async fn requested(&self) {
        self.wakeup.notified().await;
    }

    pub fn cancel_current_sync(&self) {
        let mut token = self
            .sync_cancellation
            .lock()
            .expect("sync cancellation lock");
        token.cancel();
        *token = CancellationToken::new();
    }

    fn cancel_sync(&self) {
        self.sync_cancellation
            .lock()
            .expect("sync cancellation lock")
            .cancel();
    }

    fn reset_sync(&self) {
        *self
            .sync_cancellation
            .lock()
            .expect("sync cancellation lock") = CancellationToken::new();
    }

    /// Claim pending edits only after entering the cloud operation. A full
    /// refresh covers them too. Edits made while it runs stay queued.
    pub async fn run_sync<T, F, Fut>(&self, operation: F) -> Option<T>
    where
        F: FnOnce(CancellationToken, Changes) -> Fut,
        Fut: Future<Output = T>,
    {
        let _guard = self.operation_lock.lock().await;
        let cancellation = self
            .sync_cancellation
            .lock()
            .expect("sync cancellation lock")
            .clone();
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => None,
            result = async { operation(cancellation.clone(), self.take_changes()).await } => Some(result),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::*;

    #[test]
    fn pending_games_coalesce_and_do_not_consume_later_edits() {
        let state = CloudOperationState::default();
        for id in ["a", "a", "b"] {
            state.request_game(id);
        }
        assert_eq!(
            state.take_changes().games,
            BTreeSet::from(["a".into(), "b".into()])
        );
        state.request_game("a");
        assert_eq!(state.take_changes().games, BTreeSet::from(["a".into()]));
        assert!(state.take_changes().is_empty());
    }

    #[tokio::test]
    async fn requests_coalesce_and_survive_an_active_pass() {
        let state = CloudOperationState::default();
        state.request_sync();
        state.request_sync();
        tokio::time::timeout(Duration::from_millis(50), state.requested())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), state.requested())
                .await
                .is_err()
        );
        let claimed = state
            .run_sync(|_, changes| async {
                state.request_game("new");
                changes
            })
            .await
            .unwrap();
        assert!(claimed.full);
        let remaining = state.take_changes();
        assert!(!remaining.full);
        assert_eq!(remaining.games, BTreeSet::from(["new".into()]));
        tokio::time::timeout(Duration::from_millis(50), state.requested())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn cancelling_background_releases_cloud_boundary() {
        let state = CloudOperationState::default();
        let worker = state.clone();
        let (started, ready) = oneshot::channel();
        let task = tokio::spawn(async move {
            worker
                .run_sync(|_, _| async {
                    started.send(()).unwrap();
                    std::future::pending::<()>().await;
                })
                .await;
        });
        ready.await.unwrap();
        state.cancel_sync();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        state.reset_sync();
        let mut ran = false;
        state
            .run_sync(|_, _| async {
                ran = true;
            })
            .await;
        assert!(ran);
    }

    #[tokio::test]
    async fn operations_enter_one_at_a_time() {
        let state = CloudOperationState::default();
        let first_state = state.clone();
        let (first_started_tx, first_started_rx) = oneshot::channel();
        let (release_first_tx, release_first_rx) = oneshot::channel();
        let first = tokio::spawn(async move {
            first_state
                .run(async move {
                    first_started_tx.send(()).unwrap();
                    release_first_rx.await.unwrap();
                })
                .await;
        });
        first_started_rx.await.unwrap();

        let second_state = state.clone();
        let (second_started_tx, mut second_started_rx) = oneshot::channel();
        let second = tokio::spawn(async move {
            second_state
                .run(async move {
                    second_started_tx.send(()).unwrap();
                })
                .await;
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut second_started_rx)
                .await
                .is_err()
        );

        release_first_tx.send(()).unwrap();
        first.await.unwrap();
        second_started_rx.await.unwrap();
        second.await.unwrap();
    }
}
