use super::*;
use vibe_core::storage::lease::{LeaseError, SessionLease};

pub(in crate::server) type Leases = Arc<Mutex<BTreeMap<String, SessionLease>>>;

#[must_use = "dropping the guard releases the lease it took"]
pub(in crate::server) struct LeaseGuard {
    taken: Option<(Leases, String)>,
}

impl LeaseGuard {
    fn take(leases: &Leases, root: &Path, session_id: &str) -> Result<Self, LeaseError> {
        let mut held = lock(leases);
        if held.contains_key(session_id) {
            return Ok(Self { taken: None });
        }
        held.insert(
            session_id.to_owned(),
            SessionLease::acquire(root, session_id)?,
        );
        Ok(Self {
            taken: Some((Arc::clone(leases), session_id.to_owned())),
        })
    }

    pub(in crate::server) fn keep(mut self) {
        self.taken = None;
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Some((leases, session_id)) = self.taken.take() {
            let lease = lock(&leases).remove(&session_id);
            drop(lease);
        }
    }
}

impl From<LeaseError> for ProtocolFault {
    fn from(error: LeaseError) -> Self {
        match error {
            LeaseError::Busy(_) => {
                ProtocolFault::plain(ProtocolErrorCode::Conflict, error.to_string())
            }
            error => ProtocolFault::internal(error.to_string()),
        }
    }
}

impl AppServer {
    pub(in crate::server) fn acquire_lease(
        &self,
        session_id: &str,
    ) -> Result<LeaseGuard, LeaseError> {
        if !self.workspace.session_logging().enabled {
            return Ok(LeaseGuard { taken: None });
        }
        LeaseGuard::take(&self.leases, self.workspace.session_root(), session_id)
    }

    pub(in crate::server) fn release_lease(&self, session_id: &str) {
        let lease = lock(&self.leases).remove(session_id);
        drop(lease);
    }
}

#[cfg(test)]
mod leases_tests;
