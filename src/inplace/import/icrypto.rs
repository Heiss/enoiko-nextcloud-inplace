//! Read what Nextcloud encrypted with its instance secret (`ICrypto`).
//!
//! A value is `ciphertext|iv|hmac[|version]`, AES-128-CBC with an
//! HMAC-SHA512 over the first two fields as they are written:
//!
//! * no version: the IV is raw text; both keys come from the secret itself
//! * `2`: the same with the IV in hex
//! * `3`: the secret is first stretched with HKDF-SHA512 to 64 bytes, the
//!   first half for the cipher and the second for the HMAC
//!
//! All three were checked against the reference: version 3 is what it
//! writes, and it reads the other two (see the test vectors).

use aes_gcm::aes::Aes128;
use aes_gcm::aes::cipher::{BlockDecrypt, KeyInit as _, generic_array::GenericArray};
use hmac::{Hmac, KeyInit as _, Mac};
use sha1::Sha1;
use sha2::Sha512;
use subtle::ConstantTimeEq;

use crate::inplace::oauth2::nc_hmac_hex;

const BLOCK: usize = 16;

/// The plaintext, or why there is none.
pub fn decrypt(value: &str, secret: &str) -> Result<Vec<u8>, &'static str> {
    const FORMAT: &str = "not in a format Nextcloud writes";
    let fields: Vec<&str> = value.split('|').collect();
    let (ct_hex, iv_field, mac, version) = match fields[..] {
        [c, i, m] => (c, i, m, 1),
        [c, i, m, "2"] => (c, i, m, 2),
        [c, i, m, "3"] => (c, i, m, 3),
        _ => return Err(FORMAT),
    };
    let secret = secret.as_bytes();
    let stretched = hkdf_sha512(secret);
    let (cipher_secret, mac_secret) = match version {
        3 => stretched.split_at(32),
        _ => (secret, secret),
    };
    let expected = nc_hmac_hex(&format!("{ct_hex}{iv_field}"), mac_secret);
    if !bool::from(
        expected
            .as_bytes()
            .ct_eq(mac.to_ascii_lowercase().as_bytes()),
    ) {
        return Err("encrypted with another secret than the one in config.php");
    }
    let iv = match version {
        1 => iv_field.as_bytes().to_vec(),
        _ => hex::decode(iv_field).map_err(|_| FORMAT)?,
    };
    let ct = hex::decode(ct_hex).map_err(|_| FORMAT)?;
    if iv.len() != BLOCK || ct.is_empty() || ct.len() % BLOCK != 0 {
        return Err(FORMAT);
    }
    cbc_decrypt(&cipher_key(cipher_secret), &iv, &ct).ok_or(FORMAT)
}

/// CBC with PKCS#7 padding. The HMAC has been checked before, so a padding
/// error tells nobody anything.
fn cbc_decrypt(key: &[u8; BLOCK], iv: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    let aes = Aes128::new(GenericArray::from_slice(key));
    let mut out = Vec::with_capacity(ct.len());
    let mut previous = iv;
    for block in ct.as_chunks::<BLOCK>().0 {
        let mut b = GenericArray::clone_from_slice(block);
        aes.decrypt_block(&mut b);
        out.extend(b.iter().zip(previous).map(|(x, p)| x ^ p));
        previous = block;
    }
    let pad = usize::from(*out.last()?);
    let end = out.len().checked_sub(pad)?;
    if !(1..=BLOCK).contains(&pad) || out[end..].iter().any(|b| usize::from(*b) != pad) {
        return None;
    }
    out.truncate(end);
    Some(out)
}

/// PBKDF2-HMAC-SHA1, 1000 rounds, salt `phpseclib` (that library's
/// default). One block of output is enough for the key.
fn cipher_key(secret: &[u8]) -> [u8; BLOCK] {
    let prf = <Hmac<Sha1>>::new_from_slice(secret).expect("HMAC takes any key");
    let round = |data: &[u8]| {
        let mut mac = prf.clone();
        mac.update(data);
        mac.finalize().into_bytes()
    };
    let mut u = round(b"phpseclib\x00\x00\x00\x01");
    let mut sum = u;
    for _ in 1..1000 {
        u = round(&u);
        sum.iter_mut().zip(u.iter()).for_each(|(s, x)| *s ^= x);
    }
    let mut key = [0; BLOCK];
    key.copy_from_slice(&sum[..BLOCK]);
    key
}

/// HKDF-SHA512 without salt and info; 64 bytes, which is one block.
fn hkdf_sha512(secret: &[u8]) -> Vec<u8> {
    let hmac = |key: &[u8], data: &[u8]| {
        let mut mac = <Hmac<Sha512>>::new_from_slice(key).expect("HMAC takes any key");
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    };
    hmac(&hmac(&[0; 64], secret), &[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Secret of a throwaway reference container.
    const SECRET: &str = "BS8bwfVy/d54gNqFICEia39HnjcclhN+4zCu6QrOqWihiChO";
    /// Written by Nextcloud 35.0.4 itself.
    const V3: &str = "22f4caa7200737fe29bf76a6bbb743894d812c60eee930c38460d35056832496|35e8e7f33bee8a158bdf254de057ae06|16ac1f62d24394d0a29f934da51b83de37e75c765cda4bca18ff4fab9594d51ff41d26aa7f7143169dc554affa781b1fdd9f6a9c623e92b65c499971a33a0115|3";
    /// Older formats, made outside and read back by Nextcloud 35.0.4.
    const V1: &str = "507f01b070fe65e02e4d3d3aafeb5e29023568a417695ab031e507cb19ec029e|abcdefghijklmnop|97da02f2e8619232292442bb0b140fb82352ffa3ceea3a471d3c2669dffb131af0bd8dd0dfa663e9bbdbe359fa6bbf1fb7bfd2a9c4c4551c5e1bae9c8b79c186";
    const V2: &str = "507f01b070fe65e02e4d3d3aafeb5e29023568a417695ab031e507cb19ec029e|6162636465666768696a6b6c6d6e6f70|4d35e7f614021a344d9a64e098699e44f74516b9c8b0f3e453c14eabd48f99d1e587956a245ea7d6f119469ebc2d4c9e55b9ff082fc56f512d2117f4fb089a1a|2";

    #[test]
    fn reads_every_format_nextcloud_reads() {
        for value in [V1, V2, V3] {
            assert_eq!(decrypt(value, SECRET).unwrap(), b"JBSWY3DPEHPK3PXP");
        }
    }

    #[test]
    fn refuses_a_wrong_secret_and_changed_values() {
        assert!(decrypt(V3, "another secret").is_err());
        assert!(decrypt(&V3.replacen("22f4", "22f5", 1), SECRET).is_err());
        // The version is not covered by the HMAC, but selects its key.
        assert!(decrypt(&format!("{}2", &V3[..V3.len() - 1]), SECRET).is_err());
        for junk in ["", "|||3", "a|b", "JBSWY3DPEHPK3PXP", "a|b|c|4"] {
            assert!(decrypt(junk, SECRET).is_err(), "{junk}");
        }
    }
}
