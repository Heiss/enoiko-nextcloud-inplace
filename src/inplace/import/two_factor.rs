//! The account's second factor: its TOTP secret and backup codes, so the
//! authenticator app on the phone and the printed codes go on working
//! (decision `inplace/docs/decisions/nc-totp.md`).
//!
//! What would leave an account with less protection than it had is a
//! problem, not a note: the account then stays switched off.

use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source};
use super::target::Target;
use super::{account, icrypto};
use crate::inplace::totp;

/// `oc_twofactor_totp_secrets.state` once a code has confirmed the secret.
const ENABLED: i64 = 2;

pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    other_providers(src, uid, rep).await?;
    if !src.has_table("twofactor_totp_secrets").await? {
        return Ok(());
    }
    // Only newer versions of the app can use anything but SHA-1.
    let algorithm = if src
        .has_column("twofactor_totp_secrets", "algorithm")
        .await?
    {
        "algorithm"
    } else {
        "'sha1'"
    };
    let rows = src
        .rows(
            &format!(
                "SELECT secret, int(state) AS state, text({algorithm}) AS algorithm \
                 FROM {{twofactor_totp_secrets}} WHERE user_id = ?"
            ),
            &[Arg::S(uid)],
        )
        .await?;
    // A secret never confirmed protects nothing in Nextcloud either.
    let Some(row) = rows.iter().find(|r| r.int("state") == ENABLED) else {
        return Ok(());
    };
    if !row.text("algorithm").eq_ignore_ascii_case("sha1") {
        rep.problem(
            "the second factor (TOTP) uses another algorithm than SHA-1, which Enoiko cannot \
             check; set it up again in Nextcloud with SHA-1, or switch it off there",
        );
        return Ok(());
    }
    let secret = icrypto::decrypt(&row.text("secret"), &src.secret).and_then(|plain| {
        std::str::from_utf8(&plain)
            .ok()
            .and_then(totp::base32_decode)
            .filter(|s| !s.is_empty())
            .ok_or("not a TOTP secret")
    });
    match secret {
        Ok(s) => totp::import_secret(&dst.pool, user, &s, true)
            .await
            .map_err(|e| format!("second factor: {e}"))?,
        Err(why) => {
            rep.problem(format!("the second factor (TOTP) cannot be read: {why}"));
            return Ok(());
        }
    }
    rep.second_factor = true;
    backup_codes(src, dst, uid, user, rep).await
}

/// Nextcloud's hashes are taken over as they are; `totp` verifies them.
async fn backup_codes(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    if !src.has_table("twofactor_backupcodes").await? {
        return Ok(());
    }
    let mut unusable = 0;
    for r in src
        .rows(
            "SELECT code, int(used) AS used FROM {twofactor_backupcodes} WHERE user_id = ?",
            &[Arg::S(uid)],
        )
        .await?
    {
        let hash = r.text("code");
        let used = r.int("used") != 0;
        if account::argon2_phc(&hash).is_none() {
            unusable += i64::from(!used);
            continue;
        }
        sqlx::query(
            "INSERT INTO inplace.nc_totp_backup_codes (user_id, code_hash, used_at)
             VALUES ($1, $2, CASE WHEN $3 THEN now() END)",
        )
        .bind(user)
        .bind(&hash)
        .bind(used)
        .execute(dst.pool.as_ref())
        .await
        .map_err(|e| format!("Enoiko database: {e}"))?;
    }
    rep.left_behind(
        unusable,
        "two-factor backup codes have a hash too old to take over; make new ones",
    );
    Ok(())
}

/// Name every other second factor the account has switched on: Enoiko does
/// not know it, so it would no longer be asked for.
async fn other_providers(src: &Source, uid: &str, rep: &mut Report) -> Result<(), String> {
    if !src.has_table("twofactor_providers").await? {
        return Ok(());
    }
    for r in src
        .rows(
            "SELECT provider_id, int(enabled) AS enabled FROM {twofactor_providers} WHERE uid = ?",
            &[Arg::S(uid)],
        )
        .await?
    {
        let provider = r.text("provider_id");
        if r.int("enabled") != 0 && !matches!(provider.as_str(), "totp" | "backup_codes") {
            rep.note(format!(
                "Enoiko has no second factor '{provider}'; it is no longer asked for at sign-in"
            ));
        }
    }
    Ok(())
}
