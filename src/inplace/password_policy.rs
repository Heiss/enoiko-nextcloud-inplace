//! Nextcloud's password_policy app: the capability block and its two
//! OCS calls, `generate` and `validate`.
//!
//! The apps ask `generate` for a link password when someone ticks
//! "password protect", and the web share sheet checks a typed password
//! with `validate`. Without the block the Android app falls back to its
//! own rules, and without `generate` the share sheet's "generate" button
//! fails. Decision: `inplace/docs/decisions/nc-password-policy.md`.
//!
//! Only the rule Enoiko enforces is advertised: the minimum length of
//! `OXICLOUD_AUTH_MIN_PASSWORD_LENGTH`. Nextcloud's common-password and
//! breach lists are not consulted, so they are advertised as off.

use std::sync::Arc;

use aes_gcm::aead::{OsRng, rand_core::RngCore};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};

use super::shares::{ocs, params};
use crate::application::ports::scope_ports::{Condition, Op};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const GENERATE_V1: &str = "/ocs/v1.php/apps/password_policy/api/v1/generate";
const GENERATE_V2: &str = "/ocs/v2.php/apps/password_policy/api/v1/generate";
const VALIDATE_V1: &str = "/ocs/v1.php/apps/password_policy/api/v1/validate";
const VALIDATE_V2: &str = "/ocs/v2.php/apps/password_policy/api/v1/validate";

const POLICIES: [(&str, &str); 4] = [
    ("GET", GENERATE_V1),
    ("GET", GENERATE_V2),
    ("POST", VALIDATE_V1),
    ("POST", VALIDATE_V2),
];

/// Nextcloud's `ISecureRandom::CHAR_HUMAN_READABLE`: no 0/O, 1/l/I, h/u/v.
const HUMAN_READABLE: &[u8] = b"abcdefgijkmnopqrstwxyzABCDEFGHJKLMNPQRSTWXYZ23456789";
/// Nextcloud generates at least this many characters.
const MIN_GENERATED: usize = 8;

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(GENERATE_V1, get(generate))
        .route(GENERATE_V2, get(generate))
        .route(VALIDATE_V1, post(validate))
        .route(VALIDATE_V2, post(validate))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Scopeless: neither call reads or changes anything of the account,
/// and every app password may make a link password.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scopeless()],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p)| Op::Rest(m, p)).collect()
}

/// The `password_policy` capability block, in Nextcloud 35's shape.
pub fn capability(base_url: &str, min_length: u8) -> Value {
    let base = base_url.trim_end_matches('/');
    let account = json!({
        "minLength": min_length,
        "enforceHaveIBeenPwned": false,
        "enforceNonCommonPassword": false,
        "enforceNumericCharacters": false,
        "enforceSpecialCharacters": false,
        "enforceUpperLowerCase": false,
    });
    json!({
        "api": {
            "generate": format!("{base}{GENERATE_V2}"),
            "validate": format!("{base}{VALIDATE_V2}"),
        },
        "policies": { "account": account },
        "minLength": min_length,
        "enforceNonCommonPassword": false,
        "enforceNumericCharacters": false,
        "enforceSpecialCharacters": false,
        "enforceUpperLowerCase": false,
    })
}

fn min_length(state: &AppState) -> usize {
    usize::from(state.core.config.auth.min_password_length)
}

/// A password of `len` human-readable characters.
fn generated(len: usize) -> String {
    // Keep only bytes below the largest multiple of the alphabet's size,
    // so every character is equally likely (no modulo bias).
    let n = HUMAN_READABLE.len();
    let limit = 256 - 256 % n;
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        OsRng.fill_bytes(&mut buf);
        for b in buf {
            if usize::from(b) < limit && out.len() < len {
                out.push(char::from(HUMAN_READABLE[usize::from(b) % n]));
            }
        }
    }
    out
}

/// Why a password fails the policy, in Nextcloud's words, or `None`.
fn refusal(password: &str, min: usize) -> Option<String> {
    (password.chars().count() < min)
        .then(|| format!("Password needs to be at least {min} characters long."))
}

async fn generate(State(state): State<Arc<AppState>>, _user: AuthUser, uri: Uri) -> Response {
    let password = generated(min_length(&state).max(MIN_GENERATED));
    ocs(&uri, StatusCode::OK, "OK", json!({ "password": password }))
}

async fn validate(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = params(&uri, &headers, &body);
    let password = p.get("password").map(String::as_str).unwrap_or("");
    let data = match refusal(password, min_length(&state)) {
        Some(reason) => json!({ "passed": false, "reason": reason }),
        None => json!({ "passed": true }),
    };
    ocs(&uri, StatusCode::OK, "OK", data)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A generated password the policy then refuses would leave the share
    // sheet with a link it cannot save.
    #[test]
    fn generated_passwords_pass_and_are_human_readable() {
        for len in [8, 10, 32] {
            let p = generated(len);
            assert_eq!(p.len(), len);
            assert!(p.bytes().all(|b| HUMAN_READABLE.contains(&b)), "{p}");
            assert_eq!(refusal(&p, len), None);
        }
        assert_ne!(generated(16), generated(16));
    }

    #[test]
    fn refusal_names_the_length_like_nextcloud() {
        assert_eq!(
            refusal("abc", 10).as_deref(),
            Some("Password needs to be at least 10 characters long.")
        );
        // Characters, not bytes: "ä" is one.
        assert_eq!(refusal("ääääääää", 8), None);
    }

    #[test]
    fn capability_has_nextcloud_shape() {
        let c = capability("https://cloud.example/", 8);
        assert_eq!(
            c["api"]["generate"],
            "https://cloud.example/ocs/v2.php/apps/password_policy/api/v1/generate"
        );
        assert_eq!(c["policies"]["account"]["minLength"], 8);
        assert_eq!(c["minLength"], 8);
        assert_eq!(c["enforceNonCommonPassword"], false);
    }
}
