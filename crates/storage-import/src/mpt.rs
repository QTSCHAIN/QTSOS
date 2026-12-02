//! Hash-checked Merkle Patricia lookups using Besu's raw-nibble location keys.
use crate::{BonsaiDb, Error, Result, TRIE};
use qtsos_protocol::{keccak256, safe_rlp as r, B256};

enum Reference {
    Hash(B256),
    Inline(Vec<u8>),
}
fn child(item: &r::Item<'_>) -> Result<Option<Reference>> {
    if item.is_list() {
        if item.raw.len() >= 32 {
            return Err(Error::Corrupt("oversized inline trie child".into()));
        }
        return Ok(Some(Reference::Inline(item.raw.to_vec())));
    }
    let b = item.bytes()?;
    match b.len() {
        0 => Ok(None),
        32 => Ok(Some(Reference::Hash(B256::from_slice(b)))),
        _ => Err(Error::Corrupt("invalid trie child reference".into())),
    }
}
fn compact(encoded: &[u8]) -> Result<(Vec<u8>, bool)> {
    let first = *encoded
        .first()
        .ok_or_else(|| Error::Corrupt("empty compact path".into()))?;
    let flags = first >> 4;
    if flags > 3 || flags & 1 == 0 && first & 15 != 0 {
        return Err(Error::Corrupt("invalid compact trie path".into()));
    }
    let mut path = Vec::new();
    if flags & 1 != 0 {
        path.push(first & 15);
    }
    for b in &encoded[1..] {
        path.push(b >> 4);
        path.push(b & 15);
    }
    Ok((path, flags & 2 != 0))
}

pub fn lookup(db: &BonsaiDb, prefix: &[u8], root: B256, key: B256) -> Result<Option<Vec<u8>>> {
    if root == keccak256([0x80]) {
        return Ok(None);
    }
    let nibbles: Vec<u8> = key.iter().flat_map(|b| [b >> 4, b & 15]).collect();
    let mut location = Vec::new();
    let mut reference = Reference::Hash(root);
    for _ in 0..130 {
        let bytes = match reference {
            Reference::Hash(hash) => {
                let key = [prefix, location.as_slice()].concat();
                let value = db.get(TRIE, &key)?.ok_or_else(|| {
                    Error::Unavailable(format!(
                        "trie node missing at nibble depth {}",
                        location.len()
                    ))
                })?;
                if keccak256(&value) != hash {
                    return Err(Error::Corrupt("trie node hash mismatch".into()));
                }
                value
            }
            Reference::Inline(bytes) => bytes,
        };
        let node = r::decode(&bytes)?;
        let fields = node.list()?;
        match fields.len() {
            17 => {
                if location.len() == nibbles.len() {
                    let value = fields[16].bytes()?;
                    return Ok(if value.is_empty() {
                        None
                    } else {
                        Some(value.to_vec())
                    });
                }
                let index = nibbles[location.len()] as usize;
                location.push(index as u8);
                let Some(next) = child(&fields[index])? else {
                    return Ok(None);
                };
                reference = next;
            }
            2 => {
                let (path, leaf) = compact(fields[0].bytes()?)?;
                let remaining = nibbles
                    .get(location.len()..)
                    .ok_or_else(|| Error::Corrupt("trie path exceeds key length".into()))?;
                if !remaining.starts_with(&path) {
                    return Ok(None);
                }
                location.extend_from_slice(&path);
                if leaf {
                    return Ok(if location.len() == nibbles.len() {
                        Some(fields[1].bytes()?.to_vec())
                    } else {
                        None
                    });
                }
                if path.is_empty() {
                    return Err(Error::Corrupt("empty extension path".into()));
                }
                reference = child(&fields[1])?
                    .ok_or_else(|| Error::Corrupt("null extension child".into()))?;
            }
            _ => return Err(Error::Corrupt("invalid trie node arity".into())),
        }
    }
    Err(Error::Corrupt("trie traversal step limit exceeded".into()))
}
