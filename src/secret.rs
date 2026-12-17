//! AES-128-GCM voice packet encryption and HMAC-SHA256 address nonces, byte-compatible with
//! SVC's `Secret` (12-byte IV prefix, 128-bit tag) and `Server.createNonce`.

use crate::proto::{NONCE_SIZE_BYTES, SECRET_SIZE_BYTES};
// RustCrypto, not ring: Horizon's prebuilt game already links ring's C code, and a mod may not
// bring a second copy of a native library.
use aes_gcm::aead::{Aead, KeyInit};
use aes::cipher::{BlockDecrypt, BlockEncrypt};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::net::SocketAddr;
use uuid::Uuid;

const IV_SIZE_BYTES: usize = 12;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("system random source failed");
    b
}

pub fn random_uuid() -> Uuid {
    Uuid::from_bytes(random_bytes())
}

/// UUID.randomUUID: random with version 4 and variant bits.
pub fn random_v4() -> Uuid {
    uuid::Builder::from_random_bytes(random_bytes()).into_uuid()
}

pub struct Secret {
    pub bytes: [u8; SECRET_SIZE_BYTES],
    key: Aes128Gcm,
}

impl Secret {
    pub fn new(bytes: [u8; SECRET_SIZE_BYTES]) -> Self {
        Self { bytes, key: Aes128Gcm::new(&bytes.into()) }
    }
    pub fn random() -> Self {
        Self::new(random_bytes())
    }
    pub fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        let iv: [u8; IV_SIZE_BYTES] = random_bytes();
        let mut out = iv.to_vec();
        out.extend(self.key.encrypt(Nonce::from_slice(&iv), data).expect("AES-GCM encrypt"));
        out
    }
    pub fn decrypt(&self, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.len() < IV_SIZE_BYTES {
            return None;
        }
        let (iv, data) = payload.split_at(IV_SIZE_BYTES);
        self.key.decrypt(Nonce::from_slice(iv), data).ok()
    }
}

impl Secret {
    /// Protocol 18's AES/CBC/PKCS5Padding with a 16-byte IV prefix (SVC's `LegacyProtocolV18`).
    pub fn encrypt_cbc(&self, data: &[u8]) -> Vec<u8> {
        cbc_encrypt(&self.bytes, &random_bytes(), data)
    }
    pub fn decrypt_cbc(&self, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.len() < 32 || payload.len() % 16 != 0 {
            return None;
        }
        let (iv, data) = payload.split_at(16);
        let cipher = aes::Aes128::new(&self.bytes.into());
        let mut prev: [u8; 16] = iv.try_into().ok()?;
        let mut out = Vec::with_capacity(data.len());
        for block in data.chunks(16) {
            let mut b = aes::Block::clone_from_slice(block);
            cipher.decrypt_block(&mut b);
            out.extend(b.iter().zip(prev).map(|(x, p)| x ^ p));
            prev = block.try_into().ok()?;
        }
        let pad = *out.last()? as usize;
        if !(1..=16).contains(&pad) || out[out.len() - pad..].iter().any(|b| *b as usize != pad) {
            return None;
        }
        out.truncate(out.len() - pad);
        Some(out)
    }
}

fn cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let cipher = aes::Aes128::new(&(*key).into());
    let pad = 16 - data.len() % 16;
    let mut plain = data.to_vec();
    plain.extend(std::iter::repeat_n(pad as u8, pad));
    let mut out = iv.to_vec();
    let mut prev = *iv;
    for block in plain.chunks(16) {
        let mut b = aes::Block::default();
        for (i, x) in block.iter().enumerate() {
            b[i] = x ^ prev[i];
        }
        cipher.encrypt_block(&mut b);
        prev.copy_from_slice(&b);
        out.extend_from_slice(&b);
    }
    out
}

/// HMAC key for connection-check nonces, fresh per server start.
pub struct NonceKey([u8; 32]);

impl NonceKey {
    pub fn random() -> Self {
        Self(random_bytes())
    }
    pub fn create(&self, connection_id: &Uuid, address: &SocketAddr) -> [u8; NONCE_SIZE_BYTES] {
        let mut ctx = <Hmac<Sha256> as Mac>::new_from_slice(&self.0).expect("HMAC takes any key length");
        ctx.update(connection_id.as_bytes());
        // Java: InetAddress.getAddress() (4 or 16 bytes) then the port as a big-endian int.
        match address {
            SocketAddr::V4(a) => ctx.update(&a.ip().octets()),
            SocketAddr::V6(a) => match a.ip().to_ipv4_mapped() {
                // Java's dual-stack socket reports IPv4-mapped peers as Inet4Address.
                Some(v4) => ctx.update(&v4.octets()),
                None => ctx.update(&a.ip().octets()),
            },
        }
        ctx.update(&(address.port() as i32).to_be_bytes());
        ctx.finalize().into_bytes()[..NONCE_SIZE_BYTES].try_into().unwrap()
    }
}

/// Constant-time compare, like MessageDigest.isEqual.
pub fn nonce_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_round_trips_and_rejects_tampering() {
        let s = Secret::random();
        let mut c = s.encrypt(b"hello voice");
        assert_eq!(c.len(), 12 + 11 + 16);
        assert_eq!(s.decrypt(&c).as_deref(), Some(&b"hello voice"[..]));
        c[14] ^= 1;
        assert!(s.decrypt(&c).is_none());
        assert!(Secret::random().decrypt(&s.encrypt(b"x")).is_none());
    }

    #[test]
    fn known_aes_gcm_vector() {
        // NIST GCM test case 2: key 0^16, IV 0^12, plaintext 0^16.
        let s = Secret::new([0; 16]);
        let mut payload = vec![0u8; 12];
        payload.extend(hex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf"));
        assert_eq!(s.decrypt(&payload), Some(vec![0u8; 16]));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn nonce_depends_on_address() {
        let k = NonceKey::random();
        let id = Uuid::from_u128(5);
        let a = k.create(&id, &"1.2.3.4:5000".parse().unwrap());
        assert!(nonce_eq(&a, &k.create(&id, &"[::ffff:1.2.3.4]:5000".parse().unwrap())));
        assert!(!nonce_eq(&a, &k.create(&id, &"1.2.3.4:5001".parse().unwrap())));
    }
}

#[cfg(test)]
mod cbc_tests {
    use super::*;

    #[test]
    fn cbc_matches_nist_and_round_trips() {
        // NIST SP 800-38A F.2.1, first block (then PKCS5 adds a full padding block).
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let out = cbc_encrypt(&key, &iv, &hex("6bc1bee22e409f96e93d7e117393172a"));
        assert_eq!(&out[16..32], &hex("7649abac8119b246cee98e9b12e9197d")[..]);
        let s = Secret::new(key);
        assert_eq!(s.decrypt_cbc(&out).as_deref(), Some(&hex("6bc1bee22e409f96e93d7e117393172a")[..]));
        assert_eq!(s.decrypt_cbc(&s.encrypt_cbc(b"hi")).as_deref(), Some(&b"hi"[..]));
        assert!(s.decrypt_cbc(&out[..31]).is_none());
    }
}
