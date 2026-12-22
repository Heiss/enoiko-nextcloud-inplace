//! OAuth2 clients and the access users gave them, so that integrations go
//! on refreshing their tokens as if nothing had happened (decision
//! `inplace/docs/decisions/nc-oauth2.md`).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::source::{Arg, Source};
use super::target::Target;
use crate::inplace::oauth2;

/// One client's access to one account.
pub struct Grant {
    client_identifier: String,
    hashed_code: String,
    token_count: i64,
    code_created_at: DateTime<Utc>,
}

/// The registered clients. They belong to the instance, not to an account;
/// taking them over twice changes nothing.
pub async fn clients(src: &Source, dst: &Target) -> Result<(), String> {
    if !src.has_table("oauth2_clients").await? {
        return Ok(());
    }
    for r in src
        .rows(
            "SELECT name, redirect_uri, client_identifier, secret FROM {oauth2_clients}",
            &[],
        )
        .await?
    {
        oauth2::import_client(
            &dst.pool,
            &r.text("name"),
            &r.text("redirect_uri"),
            &r.text("client_identifier"),
            &r.text("secret"),
        )
        .await
        .map_err(|e| format!("OAuth2 client: {e}"))?;
    }
    Ok(())
}

/// The account's grants by the id of the `oc_authtoken` row behind each.
pub async fn grants(src: &Source, uid: &str) -> Result<HashMap<i64, Grant>, String> {
    if !src.has_table("oauth2_access_tokens").await? {
        return Ok(HashMap::new());
    }
    let rows = src
        .rows(
            "SELECT int(g.token_id) AS token_id, c.client_identifier, g.hashed_code, \
                    int(g.token_count) AS token_count, int(g.code_created_at) AS created \
             FROM {oauth2_access_tokens} g \
             JOIN {oauth2_clients} c ON c.id = g.client_id \
             JOIN {authtoken} t ON t.id = g.token_id \
             WHERE t.uid = ?",
            &[Arg::S(uid)],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let grant = Grant {
                client_identifier: r.text("client_identifier"),
                hashed_code: r.text("hashed_code"),
                token_count: r.int("token_count"),
                code_created_at: DateTime::from_timestamp(r.int("created"), 0).unwrap_or_default(),
            };
            (r.int("token_id"), grant)
        })
        .collect())
}

impl Grant {
    /// The client never picked its access up, and its code is too old now.
    pub fn abandoned(&self) -> bool {
        self.token_count == 0
            && (Utc::now() - self.code_created_at).num_seconds() > oauth2::CODE_TTL_SECS
    }

    /// `access_until`: when the access token the client holds runs out.
    pub async fn store(
        &self,
        dst: &Target,
        user: Uuid,
        app_password: Uuid,
        access_until: DateTime<Utc>,
    ) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO inplace.nc_oauth_grants
                 (client_id, user_id, hashed_code, token_count, code_created_at,
                  app_password_id, access_expires_at)
             SELECT id, $2, $3, $4, $5, $6, $7
               FROM inplace.nc_oauth_clients WHERE client_identifier = $1",
        )
        .bind(&self.client_identifier)
        .bind(user)
        .bind(&self.hashed_code)
        .bind(i32::try_from(self.token_count).unwrap_or(i32::MAX))
        .bind(self.code_created_at)
        .bind(app_password)
        .bind(access_until)
        .execute(dst.pool.as_ref())
        .await
        .map_err(|e| format!("Enoiko database: {e}"))?;
        Ok(())
    }
}
