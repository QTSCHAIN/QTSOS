use crate::{invalid, keccak256, safe_rlp as r, Address, Result, B256, U256};
use serde::Serialize;

pub const EMPTY_OMMERS: B256 =
    alloy_primitives::b256!("1dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347");

#[derive(Clone, Debug)]
pub struct Header {
    pub raw: Vec<u8>,
    pub fields: Vec<Vec<u8>>,
    pub parent_hash: B256,
    pub ommers_hash: B256,
    pub beneficiary: Address,
    pub state_root: B256,
    pub transactions_root: B256,
    pub receipts_root: B256,
    pub logs_bloom: Vec<u8>,
    pub difficulty: U256,
    pub number: u64,
    pub gas_limit: u64,
    pub gas_used: u64,
    pub timestamp: u64,
    pub extra_data: Vec<u8>,
    pub mix_hash: B256,
    pub nonce: [u8; 8],
    pub base_fee: U256,
}

pub fn fixed<const N: usize>(item: &r::Item<'_>) -> Result<[u8; N]> {
    item.bytes()?
        .try_into()
        .map_err(|_| invalid(format!("expected {N} bytes")))
}

impl Header {
    pub fn next_base_fee(&self) -> Result<U256> {
        let target = self.gas_limit / 2;
        if target == 0 {
            return Err(invalid("invalid base fee gas target"));
        }
        let change = self
            .base_fee
            .checked_mul(U256::from(self.gas_used.abs_diff(target)))
            .ok_or_else(|| invalid("base fee arithmetic overflow"))?
            / U256::from(target)
            / U256::from(8);
        Ok(if self.gas_used > target {
            self.base_fee.saturating_add(change.max(U256::from(1)))
        } else {
            self.base_fee.saturating_sub(change)
        })
    }
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let root = r::decode(raw)?;
        let f = root.list()?;
        if f.len() != 16 {
            return Err(crate::Error::Unsupported(
                "only London headers (16 fields) are implemented".into(),
            ));
        }
        let mut nonce = [0u8; 8];
        nonce.copy_from_slice(&fixed::<8>(&f[14])?);
        Ok(Self {
            raw: raw.to_vec(),
            fields: f.iter().map(|v| v.raw.to_vec()).collect(),
            parent_hash: fixed::<32>(&f[0])?.into(),
            ommers_hash: fixed::<32>(&f[1])?.into(),
            beneficiary: fixed::<20>(&f[2])?.into(),
            state_root: fixed::<32>(&f[3])?.into(),
            transactions_root: fixed::<32>(&f[4])?.into(),
            receipts_root: fixed::<32>(&f[5])?.into(),
            logs_bloom: fixed::<256>(&f[6])?.to_vec(),
            difficulty: f[7].uint()?,
            number: f[8].u64()?,
            gas_limit: f[9].u64()?,
            gas_used: f[10].u64()?,
            timestamp: f[11].u64()?,
            extra_data: f[12].bytes()?.to_vec(),
            mix_hash: fixed::<32>(&f[13])?.into(),
            nonce,
            base_fee: f[15].uint()?,
        })
    }
    pub fn with_extra(&self, extra: &[u8]) -> Vec<u8> {
        let mut fields = self.fields.clone();
        fields[12] = r::bytes(extra);
        r::list(&fields)
    }
    pub fn hash(&self) -> Result<B256> {
        if self.number == 0 {
            return Ok(keccak256(&self.raw));
        }
        let mut extra = crate::shieldbft::ExtraData::decode(&self.extra_data)?;
        extra.seals.clear();
        if let Some(seals) = &mut extra.consensus_seals {
            seals.clear();
        }
        extra.round = 0;
        Ok(keccak256(self.with_extra(&extra.encode())))
    }
    pub fn commit_preimage(&self) -> Result<Vec<u8>> {
        if self.number == 0 {
            return Ok(self.raw.clone());
        }
        let mut extra = crate::shieldbft::ExtraData::decode(&self.extra_data)?;
        extra.seals.clear();
        if let Some(seals) = &mut extra.consensus_seals {
            seals.clear();
        }
        Ok(self.with_extra(&extra.encode()))
    }
    pub fn commit_digest(&self) -> Result<B256> {
        Ok(keccak256(self.commit_preimage()?))
    }
    pub fn summary(&self) -> Result<HeaderSummary> {
        Ok(HeaderSummary {
            number: self.number,
            hash: self.hash()?,
            parent_hash: self.parent_hash,
            state_root: self.state_root,
            transactions_root: self.transactions_root,
            receipts_root: self.receipts_root,
            gas_used: self.gas_used,
            timestamp: self.timestamp,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct HeaderSummary {
    pub number: u64,
    pub hash: B256,
    pub parent_hash: B256,
    pub state_root: B256,
    pub transactions_root: B256,
    pub receipts_root: B256,
    pub gas_used: u64,
    pub timestamp: u64,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub raw: Vec<u8>,
    pub header: Header,
    pub transactions: Vec<Vec<u8>>,
    pub ommers_raw: Vec<u8>,
}

impl Block {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let root = r::decode(raw)?;
        let parts = root.list()?;
        if parts.len() != 3 {
            return Err(crate::Error::Unsupported(
                "only pre-Shanghai block bodies are implemented".into(),
            ));
        }
        let header = Header::decode(parts[0].raw)?;
        let mut transactions = Vec::new();
        for tx in parts[1].list()? {
            let bytes = if tx.is_list() {
                tx.raw
            } else {
                let b = tx.bytes()?;
                if !matches!(b.first(), Some(1 | 2)) {
                    return Err(crate::Error::Unsupported(
                        "only legacy/type-1/type-2 transactions are supported".into(),
                    ));
                }
                r::decode(
                    b.get(1..)
                        .ok_or_else(|| invalid("truncated typed transaction"))?,
                )?
                .list()?;
                b
            };
            transactions.push(bytes.to_vec());
        }
        parts[2].list()?;
        Ok(Self {
            raw: raw.to_vec(),
            header,
            transactions,
            ommers_raw: parts[2].raw.to_vec(),
        })
    }
    pub fn from_storage(header: &[u8], body: &[u8]) -> Result<Self> {
        let b = r::decode(body)?;
        let fields = b.list()?;
        if fields.len() != 2 {
            return Err(crate::Error::Unsupported(
                "only two-field wrapped block bodies are supported".into(),
            ));
        }
        Self::decode(&r::list(&[
            header.to_vec(),
            fields[0].raw.to_vec(),
            fields[1].raw.to_vec(),
        ]))
    }
    pub fn verify_body(&self) -> Result<()> {
        if !r::decode(&self.ommers_raw)?.list()?.is_empty() {
            return Err(crate::Error::Unsupported(
                "nonempty ommers are not supported by this execution profile".into(),
            ));
        }
        if self.header.ommers_hash != EMPTY_OMMERS {
            return Err(invalid("ommer root does not match empty body"));
        }
        let root = ordered_root(&self.transactions);
        if root != self.header.transactions_root {
            return Err(invalid("transaction trie root mismatch"));
        }
        Ok(())
    }
}

pub fn ordered_root(values: &[Vec<u8>]) -> B256 {
    triehash::ordered_trie_root::<keccak_hasher::KeccakHasher, _>(values.iter().map(Vec::as_slice))
        .into()
}
pub fn trie_root(values: Vec<(Vec<u8>, Vec<u8>)>) -> B256 {
    triehash::trie_root::<keccak_hasher::KeccakHasher, _, _, _>(values).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_of_empty_trie_is_keccak_rlp_empty_string() {
        assert_eq!(ordered_root(&[]), keccak256([0x80]));
    }
}
