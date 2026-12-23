//! Checks the Ed25519 signature of an MCUboot image, the way the bootloader
//! on a moto-monitor board does. The board has the last word; checking here
//! as well keeps an image signed with the wrong key (a plain build uses
//! MCUboot's public development key) from being offered to every user.

use base64::Engine;
use ring::signature::{UnparsedPublicKey, ED25519};
use sha2::{Digest, Sha256, Sha512};

/// A raw Ed25519 public key.
pub type PublicKey = [u8; 32];

/// What precedes the raw key in its DER form (SubjectPublicKeyInfo).
const SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

const TLV_INFO_MAGIC: u16 = 0x6907;
const TLV_SHA256: u16 = 0x10;
const TLV_SHA512: u16 = 0x12;
const TLV_ED25519: u16 = 0x24;
/// Present and 1 when the signature covers the image itself, not its hash.
const TLV_SIG_PURE: u16 = 0x25;

/// Reads `FIRMWARE_PUBLIC_KEY`: the base64 line of the public key's PEM file.
/// Several keys, separated by commas, allow for a key change.
pub fn parse_public_keys(value: &str) -> anyhow::Result<Vec<PublicKey>> {
    value
        .split(',')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(|key| {
            base64::engine::general_purpose::STANDARD
                .decode(key)
                .ok()
                .and_then(|der| der.strip_prefix(&SPKI_PREFIX)?.try_into().ok())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "FIRMWARE_PUBLIC_KEY must be the base64 line of an Ed25519 public key in PEM format"
                    )
                })
        })
        .collect()
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// Whether one of `keys` signed this image. Anything malformed counts as
/// not signed.
pub fn is_signed_by(image: &[u8], keys: &[PublicKey]) -> bool {
    check(image, keys).unwrap_or(false)
}

fn check(image: &[u8], keys: &[PublicKey]) -> Option<bool> {
    // The signature covers header, payload and the protected trailer.
    let signed_len = (u16_at(image, 8)? as usize)
        .checked_add(u32_at(image, 12)? as usize)?
        .checked_add(u16_at(image, 10)? as usize)?;
    let signed = image.get(..signed_len)?;

    let trailer = image.get(signed_len..)?;
    if u16_at(trailer, 0)? != TLV_INFO_MAGIC {
        return None;
    }
    let trailer = trailer.get(..u16_at(trailer, 2)? as usize)?;

    let (mut signature, mut hash, mut pure) = (None, None, false);
    let mut at = 4;
    while at < trailer.len() {
        let kind = u16_at(trailer, at)?;
        let start = at + 4;
        let end = start + u16_at(trailer, at + 2)? as usize;
        let value = trailer.get(start..end)?;
        match kind {
            TLV_ED25519 => signature = Some(value),
            TLV_SHA256 | TLV_SHA512 => hash = Some((kind, value)),
            TLV_SIG_PURE => pure = value == [1],
            _ => {}
        }
        at = end;
    }

    // The board also compares the hash, so a wrong one is a damaged image.
    let (hash_kind, stored) = hash?;
    let digest = match hash_kind {
        TLV_SHA256 => Sha256::digest(signed).to_vec(),
        _ => Sha512::digest(signed).to_vec(),
    };
    if digest != stored {
        return Some(false);
    }
    let message = if pure { signed } else { &digest };
    let signature = signature?;
    Some(keys.iter().any(|key| {
        UnparsedPublicKey::new(&ED25519, key)
            .verify(message, signature)
            .is_ok()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_keys_are_read_from_the_pem_line() {
        let der = [&SPKI_PREFIX[..], &[7u8; 32]].concat();
        let line = base64::engine::general_purpose::STANDARD.encode(der);
        assert_eq!(parse_public_keys(&line).unwrap(), [[7u8; 32]]);
        assert_eq!(
            parse_public_keys(&format!("{line}, {line}")).unwrap().len(),
            2
        );
        assert!(parse_public_keys("").unwrap().is_empty());
        assert!(parse_public_keys("nonsense").is_err());
    }

    #[test]
    fn malformed_images_are_not_signed() {
        assert!(!is_signed_by(&[], &[[0; 32]]));
        assert!(!is_signed_by(&[0xFF; 64], &[[0; 32]]));
    }
}
