//! Encrypted independent ML-DSA seed. Fixed encoding and authenticated public metadata.
use crate::{error, wallet, Result};
use aes::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use qtsos_protocol::auth::{Mldsa65Secret, ML_DSA_65_PUBLIC_BYTES, ML_DSA_65_SUITE};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use zeroize::Zeroizing;

type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;
type Hmac384 = Hmac<sha2::Sha384>;
const ITERATIONS: u32 = 600_000;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    format: String,
    suite: u16,
    public_key: String,
    cipher: String,
    kdf: String,
    iterations: u32,
    salt: String,
    iv: String,
    ciphertext: String,
    mac: String,
}
fn bytes(text: &str, length: usize) -> Result<Vec<u8>> {
    let bytes = qtsos_protocol::decode_hex(text, length)?;
    if bytes.len() != length {
        return Err(error("invalid hybrid keystore field length"));
    }
    Ok(bytes)
}
fn tag(key: &[u8], store: &Store) -> Result<Hmac384> {
    let mut mac = <Hmac384 as Mac>::new_from_slice(key)
        .map_err(|_| error("invalid hybrid authentication key"))?;
    mac.update(b"QTSOS.PQ.KEYSTORE.V1\0");
    mac.update(&store.suite.to_be_bytes());
    mac.update(&bytes(&store.public_key, ML_DSA_65_PUBLIC_BYTES)?);
    mac.update(&store.iterations.to_be_bytes());
    mac.update(&bytes(&store.salt, 32)?);
    mac.update(&bytes(&store.iv, 16)?);
    mac.update(&bytes(&store.ciphertext, 32)?);
    Ok(mac)
}
pub fn create(path: &Path, password: &[u8]) -> Result<Value> {
    if password.is_empty() {
        return Err(error("empty passwords are not accepted"));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    let mut salt = [0u8; 32];
    let mut iv = [0u8; 16];
    let mut rng = rand::rngs::OsRng;
    rng.try_fill_bytes(&mut *seed)
        .map_err(|_| error("operating system randomness unavailable"))?;
    rng.try_fill_bytes(&mut salt)
        .map_err(|_| error("operating system randomness unavailable"))?;
    rng.try_fill_bytes(&mut iv)
        .map_err(|_| error("operating system randomness unavailable"))?;
    let secret = Mldsa65Secret::from_seed(&seed);
    let mut derived = Zeroizing::new([0u8; 64]);
    pbkdf2::pbkdf2_hmac::<sha2::Sha384>(password, &salt, ITERATIONS, &mut *derived);
    Aes256Ctr::new_from_slices(&derived[..32], &iv)
        .map_err(|_| error("invalid hybrid cipher parameters"))?
        .apply_keystream(&mut *seed);
    let mut store = Store {
        format: "QTSOS_PQ_KEYSTORE_V1".into(),
        suite: ML_DSA_65_SUITE,
        public_key: format!("0x{}", hex::encode(secret.public_key())),
        cipher: "aes-256-ctr".into(),
        kdf: "pbkdf2-hmac-sha384".into(),
        iterations: ITERATIONS,
        salt: format!("0x{}", hex::encode(salt)),
        iv: format!("0x{}", hex::encode(iv)),
        ciphertext: format!("0x{}", hex::encode(seed.as_slice())),
        mac: String::new(),
    };
    store.mac = format!(
        "0x{}",
        hex::encode(tag(&derived[32..], &store)?.finalize().into_bytes())
    );
    wallet::write_private(path, &serde_json::to_vec_pretty(&store)?)?;
    Ok(
        json!({"keystore":path,"algorithm":"ML-DSA-65","suite":ML_DSA_65_SUITE,"format":"QTSOS_PQ_KEYSTORE_V1","publicKeyBytes":ML_DSA_65_PUBLIC_BYTES,"privateKeyPrinted":false,"chainActivation":false}),
    )
}
pub fn load(path: &Path, password: &[u8]) -> Result<Mldsa65Secret> {
    if password.is_empty() {
        return Err(error("empty passwords are not accepted"));
    }
    let document = wallet::read_secret(path, 32 * 1024)?;
    let store: Store =
        serde_json::from_slice(&document).map_err(|_| error("invalid hybrid keystore JSON"))?;
    if store.format != "QTSOS_PQ_KEYSTORE_V1"
        || store.suite != ML_DSA_65_SUITE
        || store.cipher != "aes-256-ctr"
        || store.kdf != "pbkdf2-hmac-sha384"
        || !(ITERATIONS..=2_000_000).contains(&store.iterations)
    {
        return Err(error("unsupported hybrid keystore profile or KDF budget"));
    }
    let salt = bytes(&store.salt, 32)?;
    let iv = bytes(&store.iv, 16)?;
    let expected = bytes(&store.mac, 48)?;
    let mut derived = Zeroizing::new([0u8; 64]);
    pbkdf2::pbkdf2_hmac::<sha2::Sha384>(password, &salt, store.iterations, &mut *derived);
    tag(&derived[32..], &store)?
        .verify_slice(&expected)
        .map_err(|_| error("invalid password or hybrid keystore authentication"))?;
    let mut seed = Zeroizing::new(bytes(&store.ciphertext, 32)?);
    Aes256Ctr::new_from_slices(&derived[..32], &iv)
        .map_err(|_| error("invalid hybrid cipher parameters"))?
        .apply_keystream(&mut seed);
    let seed: &[u8; 32] = seed
        .as_slice()
        .try_into()
        .map_err(|_| error("invalid hybrid seed"))?;
    let secret = Mldsa65Secret::from_seed(seed);
    if secret.public_key() != bytes(&store.public_key, ML_DSA_65_PUBLIC_BYTES)? {
        return Err(error("hybrid public key does not match decrypted seed"));
    }
    Ok(secret)
}
