//! The server's federation key pair: its public half is published in the
//! OCM discovery, its private half signs what this server sends to others
//! (`super::signature`). One per instance, made on first use, the private
//! half sealed like TOTP secrets (layer schema step 27).

use rsa::RsaPrivateKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use sqlx::PgPool;
use tokio::sync::OnceCell;

/// The key pair, read once per process.
pub struct ServerKey {
    pub private: RsaPrivateKey,
    pub public_pem: String,
}

static KEY: OnceCell<ServerKey> = OnceCell::const_new();

/// The instance's key, made on first use. A concurrent first use on another
/// instance may win; then its key is the one read back.
pub async fn server_key(pool: &PgPool) -> Result<&'static ServerKey, String> {
    KEY.get_or_try_init(|| load_or_make(pool)).await
}

async fn load_or_make(pool: &PgPool) -> Result<ServerKey, String> {
    if let Some(k) = load(pool).await? {
        return Ok(k);
    }
    let private = tokio::task::spawn_blocking(|| {
        RsaPrivateKey::new(&mut aes_gcm::aead::OsRng, 2048).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let public_pem = private
        .to_public_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| e.to_string())?;
    let der = private.to_pkcs8_der().map_err(|e| e.to_string())?;
    let (nonce, sealed, kid) =
        crate::inplace::totp::seal(der.as_bytes()).map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO inplace.nc_federation_key (public_key, nonce, private_key, key_id)
         VALUES ($1, $2, $3, $4) ON CONFLICT (one) DO NOTHING",
    )
    .bind(&public_pem)
    .bind(&nonce)
    .bind(&sealed)
    .bind(&kid)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    load(pool)
        .await?
        .ok_or_else(|| "federation key vanished after insert".to_owned())
}

async fn load(pool: &PgPool) -> Result<Option<ServerKey>, String> {
    let row: Option<(String, Vec<u8>, Vec<u8>, String)> = sqlx::query_as(
        "SELECT public_key, nonce, private_key, key_id FROM inplace.nc_federation_key",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some((public_pem, nonce, sealed, kid)) = row else {
        return Ok(None);
    };
    let der = crate::inplace::totp::open(&nonce, &sealed, &kid)
        .ok_or("federation key sealed with another key (ENOIKO_TOTP_KEY changed?)")?;
    let private = RsaPrivateKey::from_pkcs8_der(&der).map_err(|e| e.to_string())?;
    Ok(Some(ServerKey {
        private,
        public_pem,
    }))
}
