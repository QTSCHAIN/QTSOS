use super::{address, arg, hash, number, numeric, RpcError, RpcResult};
use crate::rpc_types as model;
use qtsos_chain::Chain;
use qtsos_protocol::{safe_rlp as r, transaction::SignedTransaction, Address, B256, U256};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) struct LogFilter {
    addresses: BTreeSet<Address>,
    topics: Vec<Option<BTreeSet<B256>>>,
}
impl LogFilter {
    pub(super) fn parse(value: &Value) -> RpcResult<Self> {
        let filter = value.as_object().ok_or_else(RpcError::params)?;
        let mut addresses = BTreeSet::<Address>::new();
        if let Some(value) = filter.get("address") {
            if let Some(items) = value.as_array() {
                if items.len() > 1024 {
                    return Err(RpcError::params());
                }
                for item in items {
                    addresses.insert(address(item)?);
                }
            } else {
                addresses.insert(address(value)?);
            }
        }
        let mut topics = Vec::<Option<BTreeSet<B256>>>::new();
        if let Some(value) = filter.get("topics") {
            let items = value.as_array().ok_or_else(RpcError::params)?;
            if items.len() > 4 {
                return Err(RpcError::params());
            }
            for item in items {
                let choices = match item {
                    Value::Null => None,
                    Value::Array(items) => {
                        if items.len() > 1024 {
                            return Err(RpcError::params());
                        }
                        if items.is_empty() || items.iter().any(Value::is_null) {
                            None
                        } else {
                            Some(items.iter().map(hash).collect::<RpcResult<BTreeSet<_>>>()?)
                        }
                    }
                    _ => Some(BTreeSet::from([hash(item)?])),
                };
                topics.push(choices);
            }
        }
        Ok(Self { addresses, topics })
    }
    pub(super) fn matches(&self, log: &Value) -> RpcResult<bool> {
        if !self.addresses.is_empty() && !self.addresses.contains(&address(&log["address"])?) {
            return Ok(false);
        }
        let entries = log["topics"]
            .as_array()
            .ok_or_else(|| RpcError::new(-32603, "invalid stored log"))?;
        if entries.len() < self.topics.len() {
            return Ok(false);
        }
        for (index, choices) in self.topics.iter().enumerate() {
            if let Some(choices) = choices {
                if !choices.contains(&hash(&entries[index])?) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

pub(super) fn logs(chain: &Chain, filter: &Value) -> RpcResult<Value> {
    let matcher = LogFilter::parse(filter)?;
    let filter = filter.as_object().ok_or_else(RpcError::params)?;
    let blocks = if let Some(id) = filter.get("blockHash") {
        if filter.contains_key("fromBlock") || filter.contains_key("toBlock") {
            return Err(RpcError::params());
        }
        chain
            .block_by_hash(hash(id)?)?
            .map(|block| vec![block.header.number])
            .unwrap_or_default()
    } else {
        let first = filter
            .get("fromBlock")
            .map(|value| number(value, chain))
            .transpose()?
            .unwrap_or(chain.head().number);
        let last = filter
            .get("toBlock")
            .map(|value| number(value, chain))
            .transpose()?
            .unwrap_or(chain.head().number)
            .min(chain.head().number);
        if first > last {
            Vec::new()
        } else {
            if last - first >= 2048 {
                return Err(RpcError::new(-32005, "log query block range exceeds 2048"));
            }
            (first..=last).collect::<Vec<_>>()
        }
    };
    let mut output = Vec::new();
    for number in blocks {
        let block = chain.block(number)?;
        for receipt in model::receipts(chain, &block)? {
            if let Some(logs) = receipt["logs"].as_array() {
                for log in logs {
                    if matcher.matches(log)? {
                        output.push(log.clone());
                        if output.len() > 4096 {
                            return Err(RpcError::new(-32005, "log query exceeds 4096 results"));
                        }
                    }
                }
            }
        }
    }
    Ok(json!(output))
}

pub(super) fn fee_history(chain: &Chain, params: &[Value]) -> RpcResult<Value> {
    let count: u64 = numeric(arg(params, 0)?)?
        .try_into()
        .map_err(|_| RpcError::params())?;
    if count == 0 || count > 128 {
        return Err(RpcError::new(-32005, "fee history count must be 1..128"));
    }
    let newest = arg(params, 1)?;
    let last = if newest.as_str() == Some("pending") {
        chain.head().number
    } else {
        number(newest, chain)?
    };
    if last > chain.head().number {
        return Err(RpcError::new(-32001, "fee history block unavailable"));
    }
    let mut percentiles = Vec::new();
    if let Some(value) = params.get(2) {
        let values = value.as_array().ok_or_else(RpcError::params)?;
        if values.len() > 20 {
            return Err(RpcError::params());
        }
        for value in values {
            let percentile = value.as_f64().ok_or_else(RpcError::params)?;
            if !(0.0..=100.0).contains(&percentile)
                || percentiles
                    .last()
                    .is_some_and(|previous| *previous > percentile)
            {
                return Err(RpcError::params());
            }
            percentiles.push(percentile);
        }
    }
    let first = last.saturating_sub(count - 1);
    let mut fees = Vec::new();
    let mut ratios = Vec::new();
    let mut rewards = Vec::new();
    for number in first..=last {
        let block = chain.block(number)?;
        let header = &block.header;
        fees.push(model::quantity(header.base_fee));
        ratios.push(if header.gas_limit == 0 {
            0.0
        } else {
            header.gas_used as f64 / header.gas_limit as f64
        });
        if params.get(2).is_some() {
            let receipts = chain.receipts(number)?;
            let mut previous = 0u64;
            let mut transactions = Vec::new();
            for (raw, receipt) in block.transactions.iter().zip(receipts) {
                let tx = SignedTransaction::decode(raw, chain.chain_id())
                    .map_err(qtsos_chain::Error::from)?;
                let payload = if tx.kind == 0 {
                    receipt.as_slice()
                } else {
                    if receipt.first() != Some(&tx.kind) {
                        return Err(RpcError::new(-32603, "receipt type mismatch"));
                    }
                    &receipt[1..]
                };
                let root = r::decode(payload).map_err(qtsos_chain::Error::from)?;
                let fields = root.list().map_err(qtsos_chain::Error::from)?;
                if fields.len() != 4 {
                    return Err(RpcError::new(-32603, "invalid receipt"));
                }
                let cumulative = fields[1].u64().map_err(qtsos_chain::Error::from)?;
                let gas = cumulative
                    .checked_sub(previous)
                    .ok_or_else(|| RpcError::new(-32603, "invalid receipt gas"))?;
                previous = cumulative;
                let available = tx.gas_price.saturating_sub(header.base_fee);
                transactions.push((
                    tx.priority_fee
                        .map(|tip| tip.min(available))
                        .unwrap_or(available),
                    gas,
                ));
            }
            transactions.sort_by_key(|(tip, _)| *tip);
            let mut row = Vec::new();
            for percentile in &percentiles {
                let threshold = (header.gas_used as f64 * percentile / 100.0).ceil() as u64;
                let mut cumulative = 0;
                let mut selected = U256::ZERO;
                for (tip, gas) in &transactions {
                    selected = *tip;
                    cumulative += gas;
                    if cumulative >= threshold {
                        break;
                    }
                }
                row.push(model::quantity(selected));
            }
            rewards.push(row);
        }
        if number == last {
            let target = header.gas_limit / 2;
            let next = if target == 0 || header.gas_used == target {
                header.base_fee
            } else {
                let change = header
                    .base_fee
                    .checked_mul(U256::from(header.gas_used.abs_diff(target)))
                    .ok_or_else(|| RpcError::new(-32603, "base fee arithmetic overflow"))?
                    / U256::from(target)
                    / U256::from(8);
                if header.gas_used > target {
                    header.base_fee.saturating_add(change.max(U256::from(1)))
                } else {
                    header.base_fee.saturating_sub(change)
                }
            };
            fees.push(model::quantity(next));
        }
    }
    let mut result =
        json!({"oldestBlock":model::quantity(first),"baseFeePerGas":fees,"gasUsedRatio":ratios});
    if params.get(2).is_some() {
        result["reward"] = json!(rewards);
    }
    Ok(result)
}
