use std::sync::Arc;

use core_types::PurchaseId;
use tokio::sync::Mutex;
use tokio_postgres::Client;

use super::db;
use super::error::CardError;
use super::model::{IssuerKind, Snapshot};

/// Card broker. `I` is the frozen [`core_types::Issuer`].
///
/// In simulator mode, construct this with a clone of the same `SimIssuer` the
/// store uses for `charge`. `SimIssuer` clones share one in-memory ledger.
/// [`CardBroker::issuer`] returns that value so an in-process store can call
/// `charge`. `Arc<dyn Issuer>` erases `charge`; clone the concrete issuer
/// before type-erasing it. The share does not cross a process boundary.
///
/// Database work is serialized on one `intent_app` connection. The caller spawns
/// the connection task. This type does not open sockets and does not call `charge`.
pub struct CardBroker<I> {
    issuer: I,
    db: Arc<Mutex<Client>>,
    kind: IssuerKind,
}

impl<I> CardBroker<I> {
    pub fn new(issuer: I, client: Client, kind: IssuerKind) -> Self {
        Self {
            issuer,
            db: Arc::new(Mutex::new(client)),
            kind,
        }
    }

    pub fn kind(&self) -> IssuerKind {
        self.kind
    }

    /// The issuer this broker creates, reveals, and cancels.
    pub fn issuer(&self) -> &I {
        &self.issuer
    }

    pub(crate) fn db(&self) -> &Mutex<Client> {
        &self.db
    }

    pub(super) async fn read_snapshot(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<Snapshot, CardError> {
        let mut client = self.db.lock().await;
        let tx = client.transaction().await.map_err(CardError::from_db)?;
        let snap = db::load(&tx, purchase_id).await?;
        tx.commit().await.map_err(CardError::from_db)?;
        Ok(snap)
    }
}

impl<I: Clone> Clone for CardBroker<I> {
    fn clone(&self) -> Self {
        Self {
            issuer: self.issuer.clone(),
            db: Arc::clone(&self.db),
            kind: self.kind,
        }
    }
}
