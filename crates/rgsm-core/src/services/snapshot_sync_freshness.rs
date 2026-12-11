//! Decides whether a background round can be skipped. A round is only needed
//! when the cloud library or the local sync inputs differ from what the last
//! successful round saw; checking the cloud costs one listing request instead
//! of a full round's reads.

use std::sync::Mutex;

use opendal::Operator;

use crate::cloud_sync::v2::library_signature;
use crate::config::cloud_bootstrap_inputs;

use super::cloud_library_target::cloud_library_target;
use super::snapshot_sync::local_fingerprint;

#[derive(Clone, PartialEq, Eq)]
struct Checkpoint {
    library_id: String,
    cloud: String,
    local: u64,
}

static LAST_ROUND: Mutex<Option<Checkpoint>> = Mutex::new(None);

pub(super) struct FreshnessProbe {
    library_id: String,
    operator: Operator,
    cloud: Option<String>,
}

impl FreshnessProbe {
    pub(super) async fn begin() -> Option<Self> {
        let (_, _, state) = cloud_bootstrap_inputs().ok()?;
        let library_id = state.cloud_library_id.clone()?;
        let operator = cloud_library_target(&state).ok()?.operator();
        // A failed or unreliable listing simply means "run the round".
        let cloud = library_signature(&operator).await.ok().flatten();
        Some(Self {
            library_id,
            operator,
            cloud,
        })
    }

    pub(super) fn matches_last_round(&self) -> bool {
        let (Some(cloud), Some(local)) = (&self.cloud, local_fingerprint()) else {
            return false;
        };
        let current = Checkpoint {
            library_id: self.library_id.clone(),
            cloud: cloud.clone(),
            local,
        };
        LAST_ROUND
            .lock()
            .is_ok_and(|last| last.as_ref() == Some(&current))
    }

    /// Remember a successful round only when the cloud signature stayed
    /// identical from start to finish. If the remote library changed during
    /// the round (either from our own write or from another device pushing a
    /// concurrent update), clear the cached checkpoint so the next timer check
    /// runs one compensating round and observes any concurrent remote change
    /// before steady-state skipping resumes.
    pub(super) async fn record(self) {
        let after_cloud = library_signature(&self.operator).await.ok().flatten();
        let checkpoint = Self::stable_checkpoint(
            self.library_id,
            self.cloud,
            after_cloud,
            local_fingerprint(),
        );
        if let Ok(mut last) = LAST_ROUND.lock() {
            *last = checkpoint;
        }
    }

    fn stable_checkpoint(
        library_id: String,
        before_cloud: Option<String>,
        after_cloud: Option<String>,
        local: Option<u64>,
    ) -> Option<Checkpoint> {
        match (before_cloud, after_cloud, local) {
            (Some(before), Some(after), Some(local)) if before == after => Some(Checkpoint {
                library_id,
                cloud: after,
                local,
            }),
            _ => None,
        }
    }
}

pub(super) fn forget_last_round() {
    if let Ok(mut last) = LAST_ROUND.lock() {
        *last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_with_changed_signature_clears_checkpoint_until_stable() {
        // Another device updated the cloud while the round was running (S0 -> S1):
        // must not cache S1 as already processed.
        assert!(
            FreshnessProbe::stable_checkpoint(
                "lib".into(),
                Some("sig-0".into()),
                Some("sig-1".into()),
                Some(42),
            )
            .is_none()
        );

        // Once the next round runs cleanly against S1 with no change (S1 -> S1),
        // S1 is cached and steady-state ticks can skip.
        let stable = FreshnessProbe::stable_checkpoint(
            "lib".into(),
            Some("sig-1".into()),
            Some("sig-1".into()),
            Some(42),
        )
        .expect("unchanged round should cache checkpoint");
        assert_eq!(stable.cloud, "sig-1");
        assert_eq!(stable.local, 42);
    }
}
