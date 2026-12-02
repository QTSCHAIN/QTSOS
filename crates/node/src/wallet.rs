//! Local Ethereum V3 keystores and offline London transaction signing. No RPC key custody.
use crate::{error, Result};
use aes::cipher::{KeyIvInit, StreamCipher};
use qtsos_protocol::{
    keccak256, safe_rlp as r, transaction::SignedTransaction, Address, B256, U256,
};
use rand::RngCore;
use secp256k1::{Message, SecretKey, SECP256K1};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;
const ITERATIONS: u32 = 600_000;

pub fn address(key: &SecretKey) -> Address {
    let public = key.public_key(SECP256K1).serialize_uncompressed();
    Address::from_slice(&keccak256(&public[1..]).as_slice()[12..])
}
pub fn sign_digest(key: &SecretKey, hash: B256) -> Vec<u8> {
    let (id, signature) = SECP256K1
        .sign_ecdsa_recoverable(&Message::from_digest(hash.0), key)
        .serialize_compact();
    let mut bytes = signature.to_vec();
    bytes.push(i32::from(id) as u8);
    bytes
}
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    )?
    .sync_all()?;
    Ok(())
}
pub fn read_secret(path: &Path, max: usize) -> Result<Zeroizing<Vec<u8>>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(error("secret input must be a regular file, not a symlink"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(error(
                "secret input permissions must exclude group/other access (chmod 600)",
            ));
        }
    }
    Ok(Zeroizing::new(crate::read_bounded(path, max)?))
}
pub fn password(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = read_secret(path, 4096)?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    if bytes.is_empty() {
        return Err(error("empty passwords are not accepted"));
    }
    Ok(bytes)
}
pub fn raw_key(path: &Path) -> Result<SecretKey> {
    let bytes = read_secret(path, 256)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| error("invalid private key file"))?
        .trim();
    let raw = Zeroizing::new(
        hex::decode(text.strip_prefix("0x").unwrap_or(text))
            .map_err(|_| error("invalid private key file"))?,
    );
    SecretKey::from_slice(&raw).map_err(|_| error("invalid secp256k1 private key"))
}
pub fn create(path: &Path, password: &[u8], key: Option<SecretKey>) -> Result<Value> {
    if password.is_empty() {
        return Err(error("empty passwords are not accepted"));
    }
    let key = key.unwrap_or_else(|| SecretKey::new(&mut rand::thread_rng()));
    let mut rng = rand::thread_rng();
    let mut salt = [0; 32];
    let mut iv = [0; 16];
    let mut uuid = [0; 16];
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut iv);
    rng.fill_bytes(&mut uuid);
    uuid[6] = (uuid[6] & 0x0f) | 0x40;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    let id = hex::encode(uuid);
    let id = format!(
        "{}-{}-{}-{}-{}",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    );
    let mut derived = Zeroizing::new([0; 32]);
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, &salt, ITERATIONS, &mut *derived);
    let mut ciphertext = Zeroizing::new(key.secret_bytes());
    Aes128Ctr::new_from_slices(&derived[..16], &iv)
        .map_err(|_| error("invalid cipher parameters"))?
        .apply_keystream(&mut *ciphertext);
    let mut mac_input = Zeroizing::new(Vec::with_capacity(48));
    mac_input.extend(&derived[16..]);
    mac_input.extend(ciphertext.iter());
    let account = address(&key);
    let document = json!({"version":3,"id":id,"address":hex::encode(account),"crypto":{
        "cipher":"aes-128-ctr","cipherparams":{"iv":hex::encode(iv)},"ciphertext":hex::encode(ciphertext.as_slice()),
        "kdf":"pbkdf2","kdfparams":{"dklen":32,"c":ITERATIONS,"prf":"hmac-sha256","salt":hex::encode(salt)},
        "mac":hex::encode(keccak256(&*mac_input))}});
    write_private(path, &serde_json::to_vec_pretty(&document)?)?;
    Ok(
        json!({"address":account,"keystore":path,"format":"web3-secret-storage-v3","kdf":"pbkdf2-hmac-sha256","privateKeyPrinted":false}),
    )
}
fn field_hex(value: &Value, length: usize) -> Result<Vec<u8>> {
    let bytes = hex::decode(
        value
            .as_str()
            .ok_or_else(|| error("missing keystore hex field"))?,
    )
    .map_err(|_| error("invalid keystore hex"))?;
    if bytes.len() != length {
        return Err(error("invalid keystore field length"));
    }
    Ok(bytes)
}
pub fn decrypt(document: &Value, password: &[u8]) -> Result<SecretKey> {
    let crypto = document
        .get("crypto")
        .or_else(|| document.get("Crypto"))
        .ok_or_else(|| error("missing crypto object"))?;
    let params = &crypto["kdfparams"];
    if document["version"] != 3
        || crypto["cipher"] != "aes-128-ctr"
        || crypto["kdf"] != "pbkdf2"
        || params["dklen"] != 32
        || params["prf"] != "hmac-sha256"
    {
        return Err(error(
            "supported keystore: V3 AES-128-CTR / PBKDF2-HMAC-SHA256, dklen 32",
        ));
    }
    let iterations = params["c"]
        .as_u64()
        .filter(|c| (1..=2_000_000).contains(c))
        .ok_or_else(|| error("keystore iteration count outside resource limits"))?
        as u32;
    let salt = field_hex(&params["salt"], 32)?;
    let iv = field_hex(&crypto["cipherparams"]["iv"], 16)?;
    let mut secret = Zeroizing::new(field_hex(&crypto["ciphertext"], 32)?);
    let expected = field_hex(&crypto["mac"], 32)?;
    let mut derived = Zeroizing::new([0; 32]);
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, &salt, iterations, &mut *derived);
    let mut mac_input = Zeroizing::new(Vec::with_capacity(48));
    mac_input.extend(&derived[16..]);
    mac_input.extend(secret.iter());
    if !bool::from(keccak256(&*mac_input).as_slice().ct_eq(&expected)) {
        return Err(error("invalid password or keystore authentication"));
    }
    Aes128Ctr::new_from_slices(&derived[..16], &iv)
        .map_err(|_| error("invalid cipher parameters"))?
        .apply_keystream(&mut secret);
    let key = SecretKey::from_slice(&secret).map_err(|_| error("invalid keystore secret"))?;
    if let Some(stored) = document.get("address") {
        let stored = stored
            .as_str()
            .ok_or_else(|| error("invalid keystore address"))?;
        let stored = stored.strip_prefix("0x").unwrap_or(stored);
        if field_hex(&json!(stored), 20)? != address(&key).as_slice() {
            return Err(error("keystore address does not match decrypted key"));
        }
    }
    Ok(key)
}
pub fn load(path: &Path, password: &[u8]) -> Result<SecretKey> {
    let bytes = read_secret(path, 64 * 1024)?;
    decrypt(&serde_json::from_slice(&bytes)?, password)
}
fn quantity(tx: &Value, name: &str, default: Option<U256>) -> Result<U256> {
    tx.get(name)
        .map(|value| qtsos_protocol::spec::quantity(value).map_err(Into::into))
        .unwrap_or_else(|| {
            default.ok_or_else(|| error(format!("missing transaction field {name}")))
        })
}
pub fn sign_transaction(tx: &Value, key: &SecretKey) -> Result<Value> {
    let object = tx
        .as_object()
        .ok_or_else(|| error("transaction must be a JSON object"))?;
    for name in object.keys() {
        if ![
            "type",
            "chainId",
            "nonce",
            "gas",
            "gasPrice",
            "maxFeePerGas",
            "maxPriorityFeePerGas",
            "to",
            "value",
            "data",
            "input",
            "accessList",
            "from",
        ]
        .contains(&name.as_str())
        {
            return Err(error(format!("unsupported transaction field {name}")));
        }
    }
    let chain: u64 = quantity(tx, "chainId", None)?
        .try_into()
        .map_err(|_| error("chainId exceeds u64"))?;
    if chain == 0 || chain > (u64::MAX - 36) / 2 {
        return Err(error("chainId outside supported EIP-155 range"));
    }
    let kind: u8 = quantity(tx, "type", Some(U256::ZERO))?
        .try_into()
        .map_err(|_| error("invalid transaction type"))?;
    if kind > 2 {
        return Err(error("only legacy/type-1/type-2 transactions supported"));
    }
    let nonce = quantity(tx, "nonce", None)?;
    let gas = quantity(tx, "gas", None)?;
    let to = tx
        .get("to")
        .filter(|v| !v.is_null())
        .map(|value| -> Result<Address> {
            value
                .as_str()
                .ok_or_else(|| error("invalid to address"))?
                .parse::<Address>()
                .map_err(Into::into)
        })
        .transpose()?;
    if let Some(from) = tx.get("from") {
        let from: Address = from
            .as_str()
            .ok_or_else(|| error("invalid from address"))?
            .parse()?;
        if from != address(key) {
            return Err(error("transaction from does not match signing key"));
        }
    }
    if tx
        .get("data")
        .zip(tx.get("input"))
        .is_some_and(|(a, b)| a != b)
    {
        return Err(error("data and input disagree"));
    }
    let input = tx
        .get("input")
        .or_else(|| tx.get("data"))
        .map(|v| -> Result<Vec<u8>> {
            qtsos_protocol::decode_hex(
                v.as_str()
                    .ok_or_else(|| error("invalid transaction data"))?,
                8 * 1024 * 1024 - 4096,
            )
            .map_err(Into::into)
        })
        .transpose()?
        .unwrap_or_default();
    let access = tx
        .get("accessList")
        .map(|v| v.as_array().ok_or_else(|| error("invalid accessList")))
        .transpose()?;
    if kind == 0 && access.is_some_and(|v| !v.is_empty()) {
        return Err(error("legacy transactions do not have an access list"));
    }
    let mut list = Vec::new();
    if let Some(access) = access {
        if access.len() > 1024 {
            return Err(error("accessList limit"));
        }
        for entry in access {
            let who: Address = entry["address"]
                .as_str()
                .ok_or_else(|| error("invalid access list address"))?
                .parse()?;
            let keys = entry["storageKeys"]
                .as_array()
                .ok_or_else(|| error("invalid storageKeys"))?;
            if keys.len() > 1024 {
                return Err(error("storageKeys limit"));
            }
            let keys = keys
                .iter()
                .map(|v| {
                    let key: B256 = v
                        .as_str()
                        .ok_or_else(|| error("invalid storage key"))?
                        .parse()?;
                    Ok(r::bytes(key.as_slice()))
                })
                .collect::<Result<Vec<_>>>()?;
            list.push(r::list(&[r::bytes(who.as_slice()), r::list(&keys)]));
        }
    }
    let mut fields = if kind == 0 {
        vec![r::uint(nonce)]
    } else {
        vec![r::number(chain), r::uint(nonce)]
    };
    if kind == 2 {
        if tx.get("gasPrice").is_some() {
            return Err(error(
                "type-2 transactions use maxFeePerGas and maxPriorityFeePerGas",
            ));
        }
        let priority = quantity(tx, "maxPriorityFeePerGas", None)?;
        let cap = quantity(tx, "maxFeePerGas", None)?;
        if priority > cap {
            return Err(error("priority fee exceeds fee cap"));
        }
        fields.extend([r::uint(priority), r::uint(cap)]);
    } else {
        if tx.get("maxFeePerGas").is_some() || tx.get("maxPriorityFeePerGas").is_some() {
            return Err(error("legacy/type-1 transactions use gasPrice"));
        }
        fields.push(r::uint(quantity(tx, "gasPrice", None)?));
    }
    fields.extend([
        r::uint(gas),
        r::bytes(to.as_ref().map(|a| a.as_slice()).unwrap_or_default()),
        r::uint(quantity(tx, "value", Some(U256::ZERO))?),
        r::bytes(&input),
    ]);
    if kind != 0 {
        fields.push(r::list(&list));
    }
    let mut signing = fields.clone();
    if kind == 0 {
        signing.extend([r::number(chain), r::number(0), r::number(0)]);
    }
    let mut payload = if kind == 0 { Vec::new() } else { vec![kind] };
    payload.extend(r::list(&signing));
    let signature = sign_digest(key, keccak256(payload));
    let v = if kind == 0 {
        chain * 2 + 35 + u64::from(signature[64])
    } else {
        u64::from(signature[64])
    };
    fields.extend([
        r::number(v),
        r::uint(U256::from_be_slice(&signature[..32])),
        r::uint(U256::from_be_slice(&signature[32..64])),
    ]);
    let mut raw = if kind == 0 { Vec::new() } else { vec![kind] };
    raw.extend(r::list(&fields));
    if raw.len() > 8 * 1024 * 1024 {
        return Err(error(
            "signed transaction exceeds local 8 MiB resource budget",
        ));
    }
    let decoded = SignedTransaction::decode(&raw, chain)?;
    Ok(
        json!({"raw":format!("0x{}",hex::encode(&raw)),"hash":decoded.hash,"from":decoded.signer,"chainId":chain,"type":kind,"broadcast":false}),
    )
}
