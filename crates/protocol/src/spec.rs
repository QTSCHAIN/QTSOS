use crate::{
    block::{ordered_root, trie_root, Header, EMPTY_OMMERS},
    decode_hex, invalid, keccak256, safe_rlp as r, Address, Error, Result, B256, U256,
};
use serde_json::Value;
use std::collections::BTreeMap;

pub const BFT_MIX: B256 =
    alloy_primitives::b256!("63746963616c2062797a616e74696e65206661756c7420746f6c6572616e6365");

#[derive(Clone, Debug)]
pub struct ChainSpec {
    pub hybrid: Option<crate::auth::HybridConfig>,
    pub chain_id: u64,
    pub block_period: u64,
    pub request_timeout: u64,
    pub epoch_length: u64,
    pub contract_size_limit: usize,
    pub mining_beneficiary: Option<Address>,
    pub genesis: Header,
    pub alloc: BTreeMap<Address, GenesisAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenesisAccount {
    pub nonce: u64,
    pub balance: U256,
    pub code: Vec<u8>,
    pub storage: BTreeMap<U256, U256>,
}

pub fn quantity(v: &Value) -> Result<U256> {
    if let Some(n) = v.as_u64() {
        return Ok(U256::from(n));
    }
    let s = v
        .as_str()
        .ok_or_else(|| invalid("quantity must be a string or nonnegative integer"))?;
    let (digits, radix) = s.strip_prefix("0x").map(|s| (s, 16)).unwrap_or((s, 10));
    if digits.is_empty() {
        return Err(invalid("empty numeric quantity"));
    }
    U256::from_str_radix(digits, radix).map_err(|_| invalid("invalid or overflowing quantity"))
}
fn u64q(v: &Value) -> Result<u64> {
    quantity(v)?
        .try_into()
        .map_err(|_| invalid("quantity exceeds u64"))
}
fn bytes_field(v: &Value, n: usize) -> Result<Vec<u8>> {
    let b = decode_hex(v.as_str().ok_or_else(|| invalid("hex string expected"))?, n)?;
    if b.len() != n {
        return Err(invalid(format!("expected {n} bytes")));
    }
    Ok(b)
}

impl ChainSpec {
    pub fn from_json(raw: &[u8]) -> Result<Self> {
        if raw.len() > 16 * 1024 * 1024 {
            return Err(invalid("genesis file exceeds 16 MiB limit"));
        }
        let root: Value = serde_json::from_slice(raw)
            .map_err(|e| invalid(format!("invalid genesis JSON: {e}")))?;
        let obj = root
            .as_object()
            .ok_or_else(|| invalid("genesis must be an object"))?;
        let lower: BTreeMap<String, Value> = obj
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();
        let config = lower
            .get("config")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("missing genesis config"))?;
        let c: BTreeMap<String, Value> = config
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();
        for key in c.keys() {
            if ![
                "chainid",
                "berlinblock",
                "londonblock",
                "zerobasefee",
                "basefeepergas",
                "contractsizelimit",
                "qbft",
                "qtshybrid",
            ]
            .contains(&key.as_str())
            {
                return Err(Error::Unsupported(format!(
                    "genesis config option {key} is outside the supported London/ShieldBFT profile"
                )));
            }
        }
        for field in ["berlinblock", "londonblock"] {
            if c.get(field).map(u64q).transpose()? != Some(0) {
                return Err(Error::Unsupported(
                    "first version requires Berlin and London at genesis".into(),
                ));
            }
        }
        for key in [
            "shanghaitime",
            "cancuntime",
            "praguetime",
            "osakatime",
            "amsterdamtime",
            "terminaltotaldifficulty",
            "ibft2",
            "clique",
            "transitions",
        ] {
            if c.contains_key(key) {
                return Err(Error::Unsupported(format!(
                    "genesis option {key} requires a separate protocol profile"
                )));
            }
        }
        if c.get("zerobasefee").and_then(Value::as_bool) == Some(true)
            || c.contains_key("fixedbasefee")
        {
            return Err(Error::Unsupported(
                "free/fixed fee mode is not implemented".into(),
            ));
        }
        let qbft = c
            .get("qbft")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("ShieldBFT requires config.qbft in genesis"))?;
        let q: BTreeMap<String, Value> = qbft
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();
        for key in q.keys() {
            if ![
                "blockperiodseconds",
                "epochlength",
                "requesttimeoutseconds",
                "miningbeneficiary",
            ]
            .contains(&key.as_str())
            {
                return Err(Error::Unsupported(format!(
                    "ShieldBFT option {key} is outside the supported block-header validator profile"
                )));
            }
        }
        for key in [
            "validatorcontractaddress",
            "blockreward",
            "startblock",
            "emptyblockperiodseconds",
        ] {
            if q.contains_key(key) {
                return Err(Error::Unsupported(format!(
                    "ShieldBFT option {key} is not implemented"
                )));
            }
        }
        let chain_id = u64q(
            c.get("chainid")
                .ok_or_else(|| invalid("chainId required"))?,
        )?;
        let hybrid = c
            .get("qtshybrid")
            .map(|v| {
                serde_json::from_value::<crate::auth::HybridConfig>(v.clone())
                    .map_err(|_| invalid("invalid qtsHybrid genesis profile"))
            })
            .transpose()?;
        if let Some(profile) = &hybrid {
            profile.validate()?;
        }
        let block_period = q
            .get("blockperiodseconds")
            .map(u64q)
            .transpose()?
            .unwrap_or(1);
        let epoch_length = q.get("epochlength").map(u64q).transpose()?.unwrap_or(30000);
        let request_timeout = q
            .get("requesttimeoutseconds")
            .map(u64q)
            .transpose()?
            .unwrap_or(10);
        if request_timeout == 0 || request_timeout > 3600 {
            return Err(invalid("requesttimeoutseconds must be 1..3600"));
        }
        if epoch_length == 0 {
            return Err(invalid("epochlength must be nonzero"));
        }
        let contract_size_limit = c
            .get("contractsizelimit")
            .map(u64q)
            .transpose()?
            .unwrap_or(24576)
            .try_into()
            .map_err(|_| invalid("contract size exceeds usize"))?;
        let mining_beneficiary = match q.get("miningbeneficiary") {
            None => None,
            Some(v) => {
                let value = v
                    .as_str()
                    .ok_or_else(|| invalid("miningbeneficiary must be a string"))?;
                if value.is_empty() {
                    None
                } else {
                    Some(
                        value
                            .parse()
                            .map_err(|_| invalid("invalid miningbeneficiary address"))?,
                    )
                }
            }
        };
        let alloc = lower
            .get("alloc")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("alloc object required"))?;
        let mut accounts = Vec::new();
        let mut genesis_alloc = BTreeMap::new();
        for (address, value) in alloc {
            let address: Address = address
                .parse()
                .map_err(|_| invalid("invalid alloc address"))?;
            let a = value
                .as_object()
                .ok_or_else(|| invalid("alloc account must be object"))?;
            let balance = a
                .get("balance")
                .map(quantity)
                .transpose()?
                .unwrap_or(U256::ZERO);
            let nonce = a.get("nonce").map(u64q).transpose()?.unwrap_or(0);
            let code = a
                .get("code")
                .map(|v| {
                    decode_hex(
                        v.as_str().ok_or_else(|| invalid("code must be hex"))?,
                        16 * 1024 * 1024,
                    )
                })
                .transpose()?
                .unwrap_or_default();
            let mut slots = Vec::new();
            let mut account_storage = BTreeMap::new();
            if let Some(storage) = a.get("storage") {
                for (k, v) in storage
                    .as_object()
                    .ok_or_else(|| invalid("storage must be object"))?
                {
                    let key = quantity(&Value::String(k.clone()))?;
                    let val = quantity(v)?;
                    if account_storage.insert(key, val).is_some() {
                        return Err(invalid("duplicate normalized genesis storage key"));
                    }
                    if val != U256::ZERO {
                        slots.push((keccak256(key.to_be_bytes::<32>()).to_vec(), r::uint(val)));
                    }
                }
            }
            let account = r::list(&[
                r::number(nonce),
                r::uint(balance),
                r::bytes(trie_root(slots).as_slice()),
                r::bytes(keccak256(&code).as_slice()),
            ]);
            accounts.push((keccak256(address).to_vec(), account));
            account_storage.retain(|_, value| *value != U256::ZERO);
            if genesis_alloc
                .insert(
                    address,
                    GenesisAccount {
                        nonce,
                        balance,
                        code,
                        storage: account_storage,
                    },
                )
                .is_some()
            {
                return Err(invalid("duplicate normalized genesis address"));
            }
        }
        let state_root = trie_root(accounts);
        let gas_limit = u64q(
            lower
                .get("gaslimit")
                .ok_or_else(|| invalid("genesis gasLimit required"))?,
        )?;
        let nonce = lower
            .get("nonce")
            .map(quantity)
            .transpose()?
            .unwrap_or(U256::ZERO);
        let nonce: u64 = nonce
            .try_into()
            .map_err(|_| invalid("genesis nonce exceeds u64"))?;
        let extra = decode_hex(
            lower
                .get("extradata")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("genesis extraData required"))?,
            1024 * 1024,
        )?;
        let mix = bytes_field(
            lower
                .get("mixhash")
                .ok_or_else(|| invalid("genesis mixHash required"))?,
            32,
        )?;
        let beneficiary = lower
            .get("coinbase")
            .map(|v| bytes_field(v, 20))
            .transpose()?
            .unwrap_or(vec![0; 20]);
        let parent = lower
            .get("parenthash")
            .map(|v| bytes_field(v, 32))
            .transpose()?
            .unwrap_or(vec![0; 32]);
        let fields = vec![
            r::bytes(&parent),
            r::bytes(EMPTY_OMMERS.as_slice()),
            r::bytes(&beneficiary),
            r::bytes(state_root.as_slice()),
            r::bytes(ordered_root(&[]).as_slice()),
            r::bytes(ordered_root(&[]).as_slice()),
            r::bytes(&[0; 256]),
            r::uint(
                lower
                    .get("difficulty")
                    .map(quantity)
                    .transpose()?
                    .unwrap_or(U256::from(1)),
            ),
            r::number(0),
            r::number(gas_limit),
            r::number(0),
            r::number(lower.get("timestamp").map(u64q).transpose()?.unwrap_or(0)),
            r::bytes(&extra),
            r::bytes(&mix),
            r::bytes(&nonce.to_be_bytes()),
            r::uint(
                lower
                    .get("basefeepergas")
                    .map(quantity)
                    .transpose()?
                    .unwrap_or(U256::from(1_000_000_000u64)),
            ),
        ];
        let genesis = Header::decode(&r::list(&fields))?;
        let genesis_extra = crate::shieldbft::ExtraData::decode(&genesis.extra_data)?;
        match (&hybrid, genesis_extra.hybrid) {
            (None, None) => {}
            (Some(profile), Some(bytes)) if bytes == profile.genesis_extension()? => {}
            _ => {
                return Err(invalid(
                    "genesis header does not commit the exact hybrid profile",
                ))
            }
        }
        if genesis_extra.consensus_seals.as_ref().map(|v| v.len())
            != hybrid
                .as_ref()
                .and_then(|p| p.consensus_activation_height)
                .map(|_| 0)
        {
            return Err(invalid("genesis consensus extension profile mismatch"));
        }
        if hybrid.is_some()
            && genesis_alloc
                .get(&crate::auth::REGISTRY_ADDRESS)
                .is_some_and(|a| !a.code.is_empty())
        {
            return Err(invalid("hybrid registry address must have no EVM code"));
        }
        if genesis.difficulty != U256::from(1) || genesis.mix_hash != BFT_MIX {
            return Err(invalid(
                "unexpected ShieldBFT genesis difficulty or mixHash",
            ));
        }
        Ok(Self {
            hybrid,
            chain_id,
            block_period,
            request_timeout,
            epoch_length,
            contract_size_limit,
            mining_beneficiary,
            genesis,
            alloc: genesis_alloc,
        })
    }
}
