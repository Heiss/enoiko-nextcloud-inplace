//! TOTP as a second factor for password accounts (decision `nc-totp.md`).
//!
//! Nextcloud's `twofactor_totp` codes: RFC 6238, HMAC-SHA1, 6 digits,
//! 30 s steps. A code is accepted one step either side of now, and once
//! only: the last step used is stored, and an equal or older step is
//! refused. Backup codes are single use.
//!
//! Secrets are encrypted at rest (AES-256-GCM). The key is derived from
//! `ENOIKO_TOTP_KEY` when set, otherwise from the server's JWT secret, as
//! upstream already derives the WOPI secret from it. Every row records the
//! key's fingerprint, so a changed key is reported as such instead of as
//! a wrong code.
//!
//! Which doors ask for the factor: the password login and the OPAQUE login
//! take a code; a magic link is refused for an enrolled account. OIDC
//! accounts get their MFA from the IdP. App passwords never ask, as in
//! Nextcloud.

use std::sync::OnceLock;

use aes_gcm::aead::{Aead, KeyInit, OsRng, rand_core::RngCore};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, KeyInit as _, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::domain::errors::{DomainError, ErrorKind};

pub const DIGITS: u32 = 6;
pub const PERIOD: u64 = 30;
/// Steps accepted either side of now.
const WINDOW: u64 = 1;
pub const BACKUP_CODES: usize = 10;
const SECRET_BYTES: usize = 20;

/// The message the password login answers when a code is needed; the
/// handler maps it to `TotpRequired`.
pub const REQUIRED: &str = "Second factor required";
/// …and when the code given was wrong (`TotpInvalid`).
pub const INVALID: &str = "Invalid second factor";

static KEY: OnceLock<[u8; 32]> = OnceLock::new();

/// Seam (composition root): the key material. Called once at startup.
pub fn set_key_material(jwt_secret: &str) {
    let material = std::env::var("ENOIKO_TOTP_KEY")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| jwt_secret.to_owned());
    let _ = KEY.set(blake3::derive_key(
        "enoiko inplace totp secret v1",
        material.as_bytes(),
    ));
}

fn key() -> Result<&'static [u8; 32], DomainError> {
    KEY.get()
        .ok_or_else(|| DomainError::internal_error("TOTP", "TOTP key not initialised"))
}

fn key_id(key: &[u8; 32]) -> String {
    blake3::hash(key).to_hex()[..16].to_owned()
}

fn encrypt(key: &[u8; 32], secret: &[u8]) -> Result<(Vec<u8>, Vec<u8>), DomainError> {
    let cipher = Aes256Gcm::new(key.into());
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), secret)
        .map_err(|_| DomainError::internal_error("TOTP", "encryption failed"))?;
    Ok((nonce.to_vec(), ct))
}

fn decrypt(key: &[u8; 32], nonce: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    if nonce.len() != 12 {
        return None;
    }
    Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(nonce), ct)
        .ok()
}

/// The layer's at-rest key for other secrets (the push signing keys):
/// `(nonce, ciphertext, key id)`.
pub(super) fn seal(plain: &[u8]) -> Result<(Vec<u8>, Vec<u8>, String), DomainError> {
    let k = key()?;
    let (nonce, ct) = encrypt(k, plain)?;
    Ok((nonce, ct, key_id(k)))
}

/// The inverse of [`seal`]; `None` for another key or a damaged row.
pub(super) fn open(nonce: &[u8], ct: &[u8], kid: &str) -> Option<Vec<u8>> {
    let k = key().ok()?;
    if key_id(k) != kid {
        return None;
    }
    decrypt(k, nonce, ct)
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 without padding, as authenticator apps expect.
pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in data {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Lenient decoder: case, spaces and padding are ignored.
pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.chars().filter(|c| !c.is_whitespace() && *c != '=') {
        let v = B32
            .iter()
            .position(|&b| b == c.to_ascii_uppercase() as u8)? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// The code for one time step.
pub fn code_at(secret: &[u8], step: u64) -> u32 {
    let mut mac = <Hmac<Sha1>>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(&step.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let o = (h[h.len() - 1] & 15) as usize;
    let bin = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    bin % 10u32.pow(DIGITS)
}

pub fn now_step() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / PERIOD)
        .unwrap_or_default()
}

/// The step `code` matches near `now`, newer than `last`, if any.
pub fn matching_step(secret: &[u8], code: &str, now: u64, last: Option<i64>) -> Option<u64> {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    (now.saturating_sub(WINDOW)..=now + WINDOW)
        .filter(|s| last.is_none_or(|l| (*s as i64) > l))
        .find(|s| {
            // Compare in constant time per candidate.
            subtle::ConstantTimeEq::ct_eq(
                &code_at(secret, *s).to_be_bytes()[..],
                &want.to_be_bytes()[..],
            )
            .into()
        })
}

fn hash_backup_code(code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!(
        "sha256:{}",
        hex::encode(Sha256::digest(normalized.as_bytes()))
    )
}

fn new_backup_code() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut raw = [0u8; 10];
    OsRng.fill_bytes(&mut raw);
    raw.iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect()
}

fn db(e: sqlx::Error) -> DomainError {
    DomainError::internal_error("TOTP", format!("database: {e}"))
}

#[derive(sqlx::FromRow)]
struct Row {
    secret_enc: Vec<u8>,
    nonce: Vec<u8>,
    key_id: String,
    enabled: bool,
    last_step: Option<i64>,
}

async fn row(pool: &PgPool, user: Uuid) -> Result<Option<Row>, DomainError> {
    sqlx::query_as::<_, Row>(
        "SELECT secret_enc, nonce, key_id, enabled, last_step FROM inplace.nc_totp WHERE user_id = $1",
    )
    .bind(user)
    .fetch_optional(pool)
    .await
    .or_else(|e| {
        // A database the layer's schema has not reached (upstream's own
        // integration tests apply only sqlx migrations) has no enrolment,
        // so nobody there has a second factor to ask for. Any other error
        // still fails the login closed.
        if is_undefined_table(&e) {
            Ok(None)
        } else {
            Err(db(e))
        }
    })
}

fn is_undefined_table(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "42P01")
}

fn secret_of(user: Uuid, r: &Row) -> Result<Vec<u8>, DomainError> {
    let key = key()?;
    if r.key_id != key_id(key) {
        tracing::error!(
            target: "audit",
            event = "totp.key_mismatch",
            reason = "key_changed",
            user_id = %user,
            "🔑 TOTP secret was encrypted under another key (ENOIKO_TOTP_KEY or the JWT secret changed)",
        );
        return Err(DomainError::internal_error("TOTP", "TOTP key changed"));
    }
    decrypt(key, &r.nonce, &r.secret_enc)
        .ok_or_else(|| DomainError::internal_error("TOTP", "TOTP secret unreadable"))
}

/// What the account page shows.
pub struct Status {
    pub enabled: bool,
    pub backup_codes_left: i64,
}

pub async fn status(pool: &PgPool, user: Uuid) -> Result<Status, DomainError> {
    let enabled = row(pool, user).await?.is_some_and(|r| r.enabled);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM inplace.nc_totp_backup_codes WHERE user_id = $1 AND used_at IS NULL",
    )
    .bind(user)
    .fetch_one(pool)
    .await
    .map_err(db)?;
    Ok(Status {
        enabled,
        backup_codes_left: if enabled { left } else { 0 },
    })
}

pub async fn is_enabled(pool: &PgPool, user: Uuid) -> Result<bool, DomainError> {
    Ok(row(pool, user).await?.is_some_and(|r| r.enabled))
}

/// Start enrolment: a new secret, not enforced until confirmed. Refused
/// while TOTP is enabled, so a stolen session cannot swap the secret.
pub async fn begin(pool: &PgPool, user: Uuid) -> Result<String, DomainError> {
    if is_enabled(pool, user).await? {
        return Err(DomainError::new(
            ErrorKind::AlreadyExists,
            "TOTP",
            "TOTP is already enabled",
        ));
    }
    let key = key()?;
    let mut secret = [0u8; SECRET_BYTES];
    OsRng.fill_bytes(&mut secret);
    let (nonce, ct) = encrypt(key, &secret)?;
    sqlx::query(
        "INSERT INTO inplace.nc_totp (user_id, secret_enc, nonce, key_id, enabled, last_step)
         VALUES ($1, $2, $3, $4, FALSE, NULL)
         ON CONFLICT (user_id) DO UPDATE
            SET secret_enc = EXCLUDED.secret_enc, nonce = EXCLUDED.nonce,
                key_id = EXCLUDED.key_id, last_step = NULL, created_at = now()
          WHERE NOT inplace.nc_totp.enabled",
    )
    .bind(user)
    .bind(ct)
    .bind(nonce)
    .bind(key_id(key))
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(base32_encode(&secret))
}

/// For the importer: store a secret taken over from Nextcloud (raw bytes,
/// already decrypted), enabled or not, replacing any existing one. The
/// encryption stays in this module.
pub async fn import_secret(
    pool: &PgPool,
    user: Uuid,
    secret: &[u8],
    enabled: bool,
) -> Result<(), DomainError> {
    let key = key()?;
    let (nonce, ct) = encrypt(key, secret)?;
    sqlx::query(
        "INSERT INTO inplace.nc_totp (user_id, secret_enc, nonce, key_id, enabled, last_step)
         VALUES ($1, $2, $3, $4, $5, NULL)
         ON CONFLICT (user_id) DO UPDATE
            SET secret_enc = EXCLUDED.secret_enc, nonce = EXCLUDED.nonce,
                key_id = EXCLUDED.key_id, enabled = EXCLUDED.enabled, last_step = NULL",
    )
    .bind(user)
    .bind(ct)
    .bind(nonce)
    .bind(key_id(key))
    .bind(enabled)
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(())
}

/// Use a code: true when it matched a step newer than the last one used,
/// which is then recorded. `enabled` selects the row state it may match.
async fn use_code(
    pool: &PgPool,
    user: Uuid,
    code: &str,
    enabled: bool,
) -> Result<bool, DomainError> {
    let Some(r) = row(pool, user).await? else {
        return Ok(false);
    };
    if r.enabled != enabled {
        return Ok(false);
    }
    let secret = secret_of(user, &r)?;
    let Some(step) = matching_step(&secret, code, now_step(), r.last_step) else {
        return Ok(false);
    };
    // Atomic: two requests with the same code cannot both win.
    let done = sqlx::query(
        "UPDATE inplace.nc_totp SET last_step = $2
          WHERE user_id = $1 AND enabled = $3 AND (last_step IS NULL OR last_step < $2)",
    )
    .bind(user)
    .bind(step as i64)
    .bind(enabled)
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(done.rows_affected() == 1)
}

async fn use_backup_code(pool: &PgPool, user: Uuid, code: &str) -> Result<bool, DomainError> {
    if spend(pool, user, &hash_backup_code(code)).await? {
        return Ok(true);
    }
    // Codes taken over from Nextcloud keep Nextcloud's hash: `3|` plus an
    // Argon2 PHC string, checked against the code exactly as typed. Each
    // check costs Argon2 time, so only for input shaped like such a code.
    let code = code.trim();
    if code.len() < 8 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(false);
    }
    let imported: Vec<String> = sqlx::query_scalar(
        "SELECT code_hash FROM inplace.nc_totp_backup_codes
          WHERE user_id = $1 AND used_at IS NULL AND code_hash NOT LIKE 'sha256:%'",
    )
    .bind(user)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    if imported.is_empty() {
        return Ok(false);
    }
    let typed = code.to_owned();
    let matched = tokio::task::spawn_blocking(move || {
        imported
            .into_iter()
            .find(|h| nextcloud_hash_matches(h, &typed))
    })
    .await
    .map_err(|e| DomainError::internal_error("TOTP", format!("backup code check: {e}")))?;
    match matched {
        Some(h) => spend(pool, user, &h).await,
        None => Ok(false),
    }
}

/// Spend one backup code by its stored hash; false if already spent.
async fn spend(pool: &PgPool, user: Uuid, code_hash: &str) -> Result<bool, DomainError> {
    let done = sqlx::query(
        "UPDATE inplace.nc_totp_backup_codes SET used_at = now()
          WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
    )
    .bind(user)
    .bind(code_hash)
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(done.rows_affected() == 1)
}

/// A Nextcloud password-style hash (`<version>|$argon2…`) against a code.
/// Other schemes (old bcrypt `1|$2y$…`) are not accepted.
fn nextcloud_hash_matches(stored: &str, code: &str) -> bool {
    use argon2::{Argon2, PasswordHash, PasswordVerifier};
    // `<version>|<PHC>`; the importer reads login passwords the same way.
    let Some(phc) = stored
        .split_once('|')
        .map(|(_, phc)| phc)
        .filter(|phc| phc.starts_with("$argon2"))
    else {
        return false;
    };
    PasswordHash::new(phc)
        .map(|h| {
            Argon2::default()
                .verify_password(code.as_bytes(), &h)
                .is_ok()
        })
        .unwrap_or(false)
}

async fn new_backup_codes(pool: &PgPool, user: Uuid) -> Result<Vec<String>, DomainError> {
    let codes: Vec<String> = (0..BACKUP_CODES).map(|_| new_backup_code()).collect();
    let hashes: Vec<String> = codes.iter().map(|c| hash_backup_code(c)).collect();
    let mut tx = pool.begin().await.map_err(db)?;
    sqlx::query("DELETE FROM inplace.nc_totp_backup_codes WHERE user_id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query(
        "INSERT INTO inplace.nc_totp_backup_codes (user_id, code_hash)
         SELECT $1, unnest($2::text[])",
    )
    .bind(user)
    .bind(&hashes)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(codes)
}

fn wrong_code(user: Uuid, action: &'static str) -> DomainError {
    tracing::info!(
        target: "audit",
        event = "totp.rejected",
        reason = "bad_totp",
        action,
        caller_id = %user,
        "👮🏻‍♂️ TOTP {action} refused: wrong code",
    );
    DomainError::new(ErrorKind::AccessDenied, "TOTP", INVALID)
}

/// Finish enrolment with a code from the app; returns the backup codes,
/// shown once.
pub async fn confirm(pool: &PgPool, user: Uuid, code: &str) -> Result<Vec<String>, DomainError> {
    if !use_code(pool, user, code, false).await? {
        return Err(wrong_code(user, "confirm"));
    }
    sqlx::query("UPDATE inplace.nc_totp SET enabled = TRUE WHERE user_id = $1")
        .bind(user)
        .execute(pool)
        .await
        .map_err(db)?;
    tracing::info!(target: "audit", event = "totp.enabled", user_id = %user, "🔐 TOTP enabled");
    new_backup_codes(pool, user).await
}

/// A current TOTP or backup code, for the account page's own actions.
async fn prove(
    pool: &PgPool,
    user: Uuid,
    code: &str,
    action: &'static str,
) -> Result<(), DomainError> {
    if use_code(pool, user, code, true).await? || use_backup_code(pool, user, code).await? {
        Ok(())
    } else {
        Err(wrong_code(user, action))
    }
}

pub async fn disable(pool: &PgPool, user: Uuid, code: &str) -> Result<(), DomainError> {
    prove(pool, user, code, "disable").await?;
    sqlx::query("DELETE FROM inplace.nc_totp WHERE user_id = $1")
        .bind(user)
        .execute(pool)
        .await
        .map_err(db)?;
    sqlx::query("DELETE FROM inplace.nc_totp_backup_codes WHERE user_id = $1")
        .bind(user)
        .execute(pool)
        .await
        .map_err(db)?;
    tracing::info!(target: "audit", event = "totp.disabled", user_id = %user, "🔐 TOTP disabled");
    Ok(())
}

pub async fn regenerate_backup_codes(
    pool: &PgPool,
    user: Uuid,
    code: &str,
) -> Result<Vec<String>, DomainError> {
    prove(pool, user, code, "backup_codes").await?;
    new_backup_codes(pool, user).await
}

/// Seam (login doors): the second factor of an enrolled account. `None`
/// when the request carried no code. Fails closed: a database error is a
/// refusal, never a login without the factor.
pub async fn second_factor(
    pool: &PgPool,
    user: Uuid,
    code: Option<&str>,
    door: &'static str,
) -> Result<(), DomainError> {
    if !is_enabled(pool, user).await? {
        return Ok(());
    }
    let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
        tracing::info!(
            target: "audit",
            event = "auth.login_rejected",
            reason = "totp_required",
            door,
            user_id = %user,
            "🔐 login needs the second factor",
        );
        return Err(DomainError::new(ErrorKind::AccessDenied, "Auth", REQUIRED));
    };
    if use_code(pool, user, code, true).await? || use_backup_code(pool, user, code).await? {
        return Ok(());
    }
    tracing::info!(
        target: "audit",
        event = "auth.login_rejected",
        reason = "bad_totp",
        door,
        user_id = %user,
        "🔐 login rejected: wrong second factor",
    );
    Err(DomainError::new(ErrorKind::AccessDenied, "Auth", INVALID))
}

/// Seam (magic link): an enrolled account cannot log in by link, which
/// carries no code.
pub async fn refuse_link(pool: &PgPool, user: Uuid) -> Result<(), DomainError> {
    if is_enabled(pool, user).await? {
        tracing::info!(
            target: "audit",
            event = "magic_link.redemption_rejected",
            reason = "totp_enrolled",
            user_id = %user,
            "🔗 magic link refused: account uses a second factor",
        );
        return Err(DomainError::new(
            ErrorKind::AccessDenied,
            "Auth",
            "This account signs in with a password and a second factor",
        ));
    }
    Ok(())
}

/// Seam (login handlers): the wire answer for a second-factor refusal, and
/// whether it counts as a failed attempt for the lockout. A missing code
/// after a correct password is a step of the dialogue, not a failure; a
/// wrong code is, so codes cannot be guessed faster than passwords.
pub fn wire_error(e: &DomainError) -> Option<(crate::interfaces::errors::AppError, bool)> {
    use crate::interfaces::errors::AppError;
    use axum::http::StatusCode;
    match e.message.as_str() {
        REQUIRED => Some((
            AppError::new(StatusCode::UNAUTHORIZED, REQUIRED, "TotpRequired"),
            false,
        )),
        INVALID => Some((
            AppError::new(StatusCode::UNAUTHORIZED, INVALID, "TotpInvalid"),
            true,
        )),
        _ => None,
    }
}

/// The `otpauth://` URI an authenticator app scans.
pub fn otpauth_uri(issuer: &str, account: &str, secret_b32: &str) -> String {
    let label = urlencoding::encode(&format!("{issuer}:{account}")).into_owned();
    format!(
        "otpauth://totp/{label}?secret={secret_b32}&issuer={}&algorithm=SHA1&digits={DIGITS}&period={PERIOD}",
        urlencoding::encode(issuer)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238 appendix B, SHA1 rows (8-digit values, last 6 digits).
    #[test]
    fn rfc6238_vectors() {
        let secret = b"12345678901234567890";
        for (t, want) in [
            (59u64, 94287082u32),
            (1111111109, 7081804),
            (1111111111, 14050471),
            (1234567890, 89005924),
            (2000000000, 69279037),
        ] {
            assert_eq!(code_at(secret, t / PERIOD), want % 1_000_000, "t={t}");
        }
    }

    #[test]
    fn base32_round_trips_and_reads_what_apps_show() {
        let data = b"12345678901234567890";
        let enc = base32_encode(data);
        assert_eq!(enc, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32_decode(&enc.to_lowercase()).unwrap(), data);
        assert_eq!(
            base32_decode("GEZD GNBV GY3T QOJQ GEZD GNBV GY3T QOJQ").unwrap(),
            data
        );
    }

    #[test]
    fn a_code_works_once_and_only_near_now() {
        let secret = b"12345678901234567890";
        let now = 1_000_000;
        let code = format!("{:06}", code_at(secret, now));
        assert_eq!(matching_step(secret, &code, now, None), Some(now));
        // Replay of the same step is refused.
        assert_eq!(matching_step(secret, &code, now, Some(now as i64)), None);
        // One step of drift either way is fine, two is not.
        let prev = format!("{:06}", code_at(secret, now - 1));
        assert_eq!(matching_step(secret, &prev, now, None), Some(now - 1));
        let old = format!("{:06}", code_at(secret, now - 2));
        assert_eq!(matching_step(secret, &old, now, None), None);
        assert_eq!(matching_step(secret, "12345", now, None), None);
        assert_eq!(matching_step(secret, "abcdef", now, None), None);
    }

    #[test]
    fn secrets_need_the_same_key() {
        let k1 = blake3::derive_key("t", b"one");
        let k2 = blake3::derive_key("t", b"two");
        let (n, ct) = encrypt(&k1, b"secret").unwrap();
        assert_eq!(decrypt(&k1, &n, &ct).unwrap(), b"secret");
        assert!(decrypt(&k2, &n, &ct).is_none());
        assert_ne!(key_id(&k1), key_id(&k2));
    }

    /// Nextcloud 35 stores backup codes like login passwords:
    /// `3|$argon2id$…` (measured by the importer thread).
    #[test]
    fn imported_nextcloud_backup_codes_verify_as_typed() {
        use argon2::password_hash::{PasswordHasher, SaltString};
        let salt = SaltString::encode_b64(b"0123456789abcdef").unwrap();
        let phc = argon2::Argon2::default()
            .hash_password(b"AbCdEfGh12345678", &salt)
            .unwrap()
            .to_string();
        let stored = format!("3|{phc}");
        assert!(nextcloud_hash_matches(&stored, "AbCdEfGh12345678"));
        assert!(!nextcloud_hash_matches(&stored, "abcdefgh12345678"));
        assert!(!nextcloud_hash_matches("1|$2y$10$abc", "AbCdEfGh12345678"));
    }

    #[test]
    fn backup_codes_ignore_case_and_separators() {
        assert_eq!(
            hash_backup_code("abcd-efgh-23"),
            hash_backup_code("ABCDEFGH23")
        );
        let c = new_backup_code();
        assert_eq!(c.len(), 10);
    }
}
