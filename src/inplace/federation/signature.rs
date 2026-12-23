//! The signatures servers put on federation requests (decision
//! `nc-federation.md`).
//!
//! Measured on the 35.0.4 reference: toward a server whose discovery does
//! not list the `http-sig` capability, Nextcloud signs with the
//! draft-cavage scheme:
//!
//! ```text
//! Digest: SHA-512=<base64 of the body's SHA-512>
//! Signature: keyId="https://<host>/ocm#signature",algorithm="rsa-sha512",
//!            headers="(request-target) content-length date digest host",
//!            signature="<base64 RSA PKCS#1 v1.5 over SHA-512>"
//! ```
//!
//! The signed string is one `name: value` line per listed header, joined by
//! `\n`, with `(request-target)` as `<method lowercase> <path>`. This layer
//! signs and verifies only that scheme and does not advertise `http-sig`,
//! so peers keep using it (RFC 9421 is what Nextcloud sends otherwise).
//! `captured_share.json` is a request the reference sent; the tests verify
//! it with the reference's published key.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::sha2::{Digest, Sha512};
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::{RsaPrivateKey, RsaPublicKey};

/// The headers this layer signs, in Nextcloud's order.
pub const SIGNED: &str = "(request-target) content-length date digest host";

/// How far a `Date` may be from now, in seconds, as Nextcloud allows.
pub const MAX_SKEW_SECS: i64 = 300;

/// `SHA-512=<base64>` of a body, the `Digest` header.
pub fn digest(body: &[u8]) -> String {
    format!("SHA-512={}", B64.encode(Sha512::digest(body)))
}

/// The `Signature` header's parameters.
#[derive(Debug, PartialEq, Eq)]
pub struct Params {
    pub key_id: String,
    pub algorithm: String,
    pub headers: Vec<String>,
    pub signature: Vec<u8>,
}

/// Parse `k="v",k="v"`. Unknown parameters are ignored; a missing one is
/// `None`.
pub fn parse(header: &str) -> Option<Params> {
    let mut key_id = None;
    let mut algorithm = None;
    let mut headers = None;
    let mut signature = None;
    let mut rest = header.trim();
    while !rest.is_empty() {
        let (name, after) = rest.split_once('=')?;
        let after = after.strip_prefix('"')?;
        let (value, after) = after.split_once('"')?;
        match name.trim() {
            "keyId" => key_id = Some(value.to_owned()),
            "algorithm" => algorithm = Some(value.to_owned()),
            "headers" => headers = Some(value.split(' ').map(str::to_owned).collect()),
            "signature" => signature = B64.decode(value).ok(),
            _ => {}
        }
        rest = after.trim_start_matches(',').trim_start();
    }
    Some(Params {
        key_id: key_id?,
        algorithm: algorithm.unwrap_or_else(|| "rsa-sha256".into()),
        headers: headers.unwrap_or_else(|| vec!["date".into()]),
        signature: signature?,
    })
}

/// The string that is signed. `header` looks a header up by its lowercase
/// name; a listed header that is missing makes the whole thing `None`.
pub fn signing_string(
    method: &str,
    path_and_query: &str,
    names: &[String],
    header: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut lines = Vec::with_capacity(names.len());
    for name in names {
        let name = name.to_ascii_lowercase();
        if name == "(request-target)" {
            lines.push(format!(
                "(request-target): {} {path_and_query}",
                method.to_ascii_lowercase()
            ));
        } else {
            lines.push(format!("{name}: {}", header(&name)?));
        }
    }
    Some(lines.join("\n"))
}

/// Sign `text` as `rsa-sha512`.
pub fn sign(key: &RsaPrivateKey, text: &str) -> String {
    let signer = SigningKey::<Sha512>::new(key.clone());
    B64.encode(signer.sign(text.as_bytes()).to_bytes())
}

/// Whether `signature` is `key`'s over `text`, for the algorithms Nextcloud
/// uses (`rsa-sha512`, and `rsa-sha256` from older servers).
pub fn verify(key: &RsaPublicKey, algorithm: &str, text: &str, signature: &[u8]) -> bool {
    let Ok(sig) = Signature::try_from(signature) else {
        return false;
    };
    match algorithm {
        "rsa-sha512" | "hs2019" => VerifyingKey::<Sha512>::new(key.clone())
            .verify(text.as_bytes(), &sig)
            .is_ok(),
        "rsa-sha256" => VerifyingKey::<rsa::sha2::Sha256>::new(key.clone())
            .verify(text.as_bytes(), &sig)
            .is_ok(),
        _ => false,
    }
}

/// The `Signature` header for a request this server sends.
pub fn header(key: &RsaPrivateKey, key_id: &str, text: &str) -> String {
    format!(
        "keyId=\"{key_id}\",algorithm=\"rsa-sha512\",headers=\"{SIGNED}\",signature=\"{}\"",
        sign(key, text)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs8::DecodePublicKey;
    use serde_json::Value;

    fn captured() -> Value {
        serde_json::from_str(include_str!("captured_share.json")).unwrap()
    }

    fn lookup(c: &Value) -> impl Fn(&str) -> Option<String> + '_ {
        move |name| c["headers"][name].as_str().map(str::to_owned)
    }

    /// A share the 35.0.4 reference sent, checked with its published key:
    /// the format here is the one Nextcloud speaks.
    #[test]
    fn the_reference_signature_verifies() {
        let c = captured();
        let body = c["body"].as_str().unwrap();
        assert_eq!(
            digest(body.as_bytes()),
            c["headers"]["digest"].as_str().unwrap()
        );
        let p = parse(c["headers"]["signature"].as_str().unwrap()).unwrap();
        assert_eq!(p.algorithm, "rsa-sha512");
        assert_eq!(p.headers.join(" "), SIGNED);
        let text = signing_string("POST", "/ocm/shares", &p.headers, lookup(&c)).unwrap();
        let key = RsaPublicKey::from_public_key_pem(c["pem"].as_str().unwrap()).unwrap();
        assert!(verify(&key, &p.algorithm, &text, &p.signature));
        // A changed path, header or body no longer verifies.
        let other = signing_string("POST", "/ocm/notifications", &p.headers, lookup(&c)).unwrap();
        assert!(!verify(&key, &p.algorithm, &other, &p.signature));
        assert_ne!(digest(b"{}"), c["headers"]["digest"].as_str().unwrap());
    }

    #[test]
    fn what_this_server_signs_verifies() {
        let key = RsaPrivateKey::new(&mut aes_gcm::aead::OsRng, 2048).unwrap();
        let text = "(request-target): post /ocm/shares\ndate: x";
        let h = header(&key, "https://a.example/ocm#signature", text);
        let p = parse(&h).unwrap();
        assert_eq!(p.key_id, "https://a.example/ocm#signature");
        assert!(verify(
            &key.to_public_key(),
            &p.algorithm,
            text,
            &p.signature
        ));
        assert!(!verify(
            &key.to_public_key(),
            "rsa-sha256",
            text,
            &p.signature
        ));
        assert!(!verify(
            &key.to_public_key(),
            "hmac-sha256",
            text,
            &p.signature
        ));
    }

    #[test]
    fn a_missing_signed_header_signs_nothing() {
        let names = vec!["date".to_owned(), "digest".to_owned()];
        assert!(
            signing_string("POST", "/", &names, |n| (n == "date").then(|| "d".into())).is_none()
        );
    }

    #[test]
    fn malformed_headers_are_refused() {
        assert!(parse("").is_none());
        assert!(parse("keyId=\"k\"").is_none());
        assert!(parse("keyId=k,signature=\"AA==\"").is_none());
    }
}
