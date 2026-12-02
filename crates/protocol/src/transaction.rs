//! Signed London transactions. Consensus seals allow high-S; transactions do not (EIP-2).
use crate::{
    block::fixed, invalid, keccak256, safe_rlp as r, shieldbft::recover_address, Address, Error,
    Result, B256, U256,
};
use k256::ecdsa::Signature;

#[derive(Clone, Debug)]
pub struct SignedTransaction {
    pub hash: B256,
    /// 0 = legacy, 1 = EIP-2930, 2 = EIP-1559.
    pub kind: u8,
    pub signer: Address,
    pub chain_id: Option<u64>,
    pub nonce: u64,
    pub gas_limit: u64,
    /// Gas price for legacy/2930; max fee per gas for 1559.
    pub gas_price: U256,
    pub priority_fee: Option<U256>,
    pub to: Option<Address>,
    pub value: U256,
    pub input: Vec<u8>,
    pub access_list: Vec<(Address, Vec<B256>)>,
}

impl SignedTransaction {
    pub fn decode(raw: &[u8], expected_chain_id: u64) -> Result<Self> {
        let kind = match raw.first() {
            Some(1) => 1,
            Some(2) => 2,
            Some(0xc0..=0xff) => 0,
            _ => {
                return Err(Error::Unsupported(
                    "unsupported transaction envelope".into(),
                ))
            }
        };
        let root = r::decode(if kind == 0 { raw } else { &raw[1..] })?;
        let f = root.list()?;
        let required = match kind {
            0 => 9,
            1 => 11,
            _ => 12,
        };
        if f.len() != required {
            return Err(invalid("wrong signed transaction field count"));
        }
        let (chain_id, parity, signing, nonce_at, gas_at, to_at, signature_at) = if kind == 0 {
            let v = f[6].uint()?;
            let (chain, parity) = if v == U256::from(27) || v == U256::from(28) {
                (None, (v - U256::from(27)).to::<u8>())
            } else if v >= U256::from(35) {
                let adjusted = v - U256::from(35);
                let chain: u64 = (adjusted / U256::from(2))
                    .try_into()
                    .map_err(|_| invalid("transaction chain ID exceeds u64"))?;
                (Some(chain), (adjusted % U256::from(2)).to::<u8>())
            } else {
                return Err(invalid("invalid legacy signature v"));
            };
            let mut fields = f[..6].iter().map(|v| v.raw.to_vec()).collect::<Vec<_>>();
            if let Some(chain) = chain {
                fields.extend([r::number(chain), r::number(0), r::number(0)]);
            }
            (chain, parity, r::list(&fields), 0, 2, 3, 7)
        } else {
            let chain = f[0].u64()?;
            let sig = if kind == 1 { 8 } else { 9 };
            let parity = f[sig].u64()?;
            if parity > 1 {
                return Err(invalid("invalid typed signature parity"));
            }
            let fields = f[..sig].iter().map(|v| v.raw.to_vec()).collect::<Vec<_>>();
            let mut signing = vec![kind];
            signing.extend(r::list(&fields));
            (
                Some(chain),
                parity as u8,
                signing,
                1,
                sig - 5,
                sig - 4,
                sig + 1,
            )
        };
        if chain_id.is_some_and(|id| id != expected_chain_id) {
            return Err(invalid("transaction chain ID mismatch"));
        }
        let signature = Signature::from_scalars(
            f[signature_at].uint()?.to_be_bytes::<32>(),
            f[signature_at + 1].uint()?.to_be_bytes::<32>(),
        )
        .map_err(|_| invalid("invalid transaction signature scalar"))?;
        if signature.normalize_s().is_some() {
            return Err(invalid(
                "high-S transaction signature is invalid after Homestead",
            ));
        }
        let mut seal = signature.to_bytes().to_vec();
        seal.push(parity);
        let signer = recover_address(keccak256(signing), &seal)?;
        let to = match f[to_at].bytes()? {
            [] => None,
            bytes if bytes.len() == 20 => Some(Address::from_slice(bytes)),
            _ => return Err(invalid("transaction destination must be empty or 20 bytes")),
        };
        let mut access_list = Vec::new();
        if kind != 0 {
            for item in f[to_at + 3].list()? {
                let pair = item.list()?;
                if pair.len() != 2 {
                    return Err(invalid("invalid access list entry"));
                }
                let address = Address::from(fixed::<20>(&pair[0])?);
                let keys = pair[1]
                    .list()?
                    .iter()
                    .map(|v| fixed::<32>(v).map(B256::from))
                    .collect::<Result<Vec<_>>>()?;
                // EIP-2930 permits duplicates; they must still incur their intrinsic cost.
                access_list.push((address, keys));
            }
        }
        Ok(Self {
            hash: keccak256(raw),
            kind,
            signer,
            chain_id,
            nonce: f[nonce_at].u64()?,
            gas_limit: f[gas_at].u64()?,
            gas_price: f[gas_at - 1].uint()?,
            priority_fee: if kind == 2 {
                Some(f[gas_at - 2].uint()?)
            } else {
                None
            },
            to,
            value: f[to_at + 1].uint()?,
            input: f[to_at + 2].bytes()?.to_vec(),
            access_list,
        })
    }
}
