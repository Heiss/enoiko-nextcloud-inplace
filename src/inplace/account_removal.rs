//! Removing an account with everything in it, however much that is.
//!
//! One statement of the server may take 30 seconds, and a client or a proxy
//! gives up after a minute or so. Removing a hundred thousand files takes
//! longer than either, so without this a large account could never be
//! deleted: the timeout, or the closed connection, rolled everything back
//! (found by `inplace/tests/nc-import/bulk.py`).

use std::sync::Arc;

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::application::services::auth_application_service::AuthApplicationService;
use crate::domain::errors::DomainError;

/// No time limit for the statements of this transaction.
pub async fn unhurried(tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query("SET LOCAL statement_timeout = 0")
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

/// Delete the account's row and all that hangs on it.
pub async fn delete(tx: &mut Transaction<'_, Postgres>, user: Uuid) -> Result<(), sqlx::Error> {
    // They would go with the account, but only after it had been taken out of
    // each as author, one by one.
    sqlx::query(
        "DELETE FROM storage.files WHERE drive_id IN
            (SELECT id FROM storage.drives WHERE default_for_user = $1)",
    )
    .bind(user)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM auth.users WHERE id = $1")
        .bind(user)
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

/// `delete_user_admin`, which goes on when whoever asked has hung up.
pub async fn to_the_end(
    service: Arc<AuthApplicationService>,
    caller: Uuid,
    user: Uuid,
) -> Result<(), DomainError> {
    tokio::spawn(async move {
        let done = service.delete_user_admin(caller, user).await;
        // Nobody may be there to hear it.
        if let Err(e) = &done {
            tracing::warn!(target: "oxicloud::inplace", user_id = %user, error = %e,
                "account not deleted");
        }
        done
    })
    .await
    .unwrap_or_else(|e| {
        Err(DomainError::internal_error(
            "User",
            format!("deleting: {e}"),
        ))
    })
}
