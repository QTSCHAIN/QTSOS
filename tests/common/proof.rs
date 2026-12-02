//! Test-only verifier independent of eth_trie's proof generator and verifier.
#![allow(dead_code, clippy::unwrap_used)]
use qtsos_protocol::{keccak256, safe_rlp as r, Address, B256, U256};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn verify(root: B256, key: &[u8], proof: &[Vec<u8>]) -> Result<Option<Vec<u8>>, String> {
    if root == keccak256([0x80]) && proof.is_empty() {
        return Ok(None);
    }
    let nodes: BTreeMap<_, _> = proof
        .iter()
        .map(|node| (keccak256(node), node.clone()))
        .collect();
    let mut encoded = nodes.get(&root).ok_or("missing root")?.clone();
    let path: Vec<u8> = key.iter().flat_map(|b| [b >> 4, b & 15]).collect();
    let mut offset = 0;
    let child = |item: &r::Item<'_>| -> Result<Option<Vec<u8>>, String> {
        if item.is_list() {
            if item.raw.len() >= 32 {
                return Err("oversized inline child".into());
            }
            return Ok(Some(item.raw.to_vec()));
        }
        let bytes = item.bytes().map_err(|e| e.to_string())?;
        match bytes.len() {
            0 => Ok(None),
            32 => nodes
                .get(&B256::from_slice(bytes))
                .cloned()
                .map(Some)
                .ok_or("missing child".into()),
            _ => Err("invalid child reference".into()),
        }
    };
    for _ in 0..=path.len() + 1 {
        let node = r::decode(&encoded).map_err(|e| e.to_string())?;
        if !node.is_list() && node.bytes().map_err(|e| e.to_string())?.is_empty() {
            return Ok(None);
        }
        let fields = node.list().map_err(|e| e.to_string())?;
        let next = match fields.len() {
            17 => {
                if offset == path.len() {
                    let value = fields[16].bytes().map_err(|e| e.to_string())?;
                    return Ok((!value.is_empty()).then(|| value.to_vec()));
                }
                let entry = &fields[path[offset] as usize];
                offset += 1;
                child(entry)?
            }
            2 => {
                let compact = fields[0].bytes().map_err(|e| e.to_string())?;
                let flag = compact.first().ok_or("empty path")? >> 4;
                if flag > 3 || (flag & 1 == 0 && compact[0] & 15 != 0) {
                    return Err("invalid compact path".into());
                }
                let mut segment = Vec::new();
                if flag & 1 != 0 {
                    segment.push(compact[0] & 15);
                }
                segment.extend(compact[1..].iter().flat_map(|b| [b >> 4, b & 15]));
                if !path[offset..].starts_with(&segment) {
                    return Ok(None);
                }
                offset += segment.len();
                if flag & 2 != 0 {
                    return if offset == path.len() {
                        Ok(Some(fields[1].bytes().map_err(|e| e.to_string())?.to_vec()))
                    } else {
                        Ok(None)
                    };
                }
                if segment.is_empty() {
                    return Err("empty extension".into());
                }
                child(&fields[1])?
            }
            _ => return Err("invalid node arity".into()),
        };
        match next {
            Some(next) => encoded = next,
            None => return Ok(None),
        }
    }
    Err("proof path exceeded budget".into())
}

pub fn data(value: &Value) -> Vec<u8> {
    hex::decode(value.as_str().unwrap().strip_prefix("0x").unwrap()).unwrap()
}
pub fn nodes(value: &Value) -> Vec<Vec<u8>> {
    value.as_array().unwrap().iter().map(data).collect()
}
fn quantity(value: &Value) -> U256 {
    U256::from_str_radix(value.as_str().unwrap().strip_prefix("0x").unwrap(), 16).unwrap()
}

pub fn assert_rpc_proof(root: B256, address: Address, result: &Value) {
    assert_eq!(result["address"], serde_json::json!(address));
    let storage_root = B256::from_slice(&data(&result["storageHash"]));
    match verify(
        root,
        keccak256(address).as_slice(),
        &nodes(&result["accountProof"]),
    )
    .unwrap()
    {
        Some(raw) => {
            let leaf = r::decode(&raw).unwrap();
            let fields = leaf.list().unwrap();
            assert_eq!(fields.len(), 4);
            assert_eq!(fields[0].uint().unwrap(), quantity(&result["nonce"]));
            assert_eq!(fields[1].uint().unwrap(), quantity(&result["balance"]));
            assert_eq!(fields[2].bytes().unwrap(), storage_root.as_slice());
            assert_eq!(fields[3].bytes().unwrap(), data(&result["codeHash"]));
        }
        None => {
            assert_eq!(quantity(&result["nonce"]), U256::ZERO);
            assert_eq!(quantity(&result["balance"]), U256::ZERO);
            assert_eq!(storage_root, keccak256([0x80]));
            assert_eq!(data(&result["codeHash"]), keccak256([]).as_slice());
        }
    }
    for entry in result["storageProof"].as_array().unwrap() {
        let key = data(&entry["key"]);
        assert_eq!(key.len(), 32);
        let raw = verify(
            storage_root,
            keccak256(key).as_slice(),
            &nodes(&entry["proof"]),
        )
        .unwrap();
        let value = raw
            .map(|raw| r::decode(&raw).unwrap().uint().unwrap())
            .unwrap_or_default();
        assert_eq!(value, quantity(&entry["value"]));
    }
}
