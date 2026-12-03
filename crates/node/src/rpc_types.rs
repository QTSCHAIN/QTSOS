use crate::{error, Result};
use qtsos_chain::Chain;
use qtsos_protocol::{
    safe_rlp as r, transaction::SignedTransaction, Address, Block, Header, B256, U256,
};
use serde_json::{json, Value};

pub(crate) fn quantity(value: impl std::fmt::LowerHex) -> Value {
    json!(format!("0x{value:x}"))
}
pub(crate) fn data(bytes: &[u8]) -> Value {
    json!(format!("0x{}", hex::encode(bytes)))
}
pub(crate) fn transaction(
    raw: &[u8],
    chain_id: u64,
    block: Option<&Block>,
    index: usize,
) -> Result<Value> {
    let tx = SignedTransaction::decode(raw, chain_id)?;
    let root = r::decode(if tx.kind == 0 { raw } else { &raw[1..] })?;
    let f = root.list()?;
    let v = match tx.kind {
        0 => 6,
        1 => 8,
        _ => 9,
    };
    let price = if let Some(block) = block {
        if let Some(priority) = tx.priority_fee {
            tx.gas_price
                .min(block.header.base_fee.saturating_add(priority))
        } else {
            tx.gas_price
        }
    } else {
        tx.gas_price
    };
    let mut out = json!({"hash":tx.hash,"nonce":quantity(tx.nonce),"from":tx.signer,"to":tx.to,
        "value":quantity(tx.value),"gas":quantity(tx.gas_limit),"gasPrice":quantity(price),"input":data(&tx.input),
        "type":quantity(tx.kind),"v":quantity(f[v].uint()?),"r":quantity(f[v+1].uint()?),"s":quantity(f[v+2].uint()?),
        "blockHash":block.map(|b|b.header.hash()).transpose()?,"blockNumber":block.map(|b|quantity(b.header.number)),
        "transactionIndex":block.map(|_|quantity(index as u64))});
    if let Some(block) = block {
        out["blockTimestamp"] = quantity(block.header.timestamp);
    }
    if let Some(id) = tx.chain_id {
        out["chainId"] = quantity(id);
    }
    if tx.kind != 0 {
        out["yParity"] = quantity(f[v].uint()?);
        out["accessList"] = json!(tx
            .access_list
            .iter()
            .map(|(address, keys)| json!({"address":address,"storageKeys":keys}))
            .collect::<Vec<_>>());
    }
    if let Some(priority) = tx.priority_fee {
        out["maxFeePerGas"] = quantity(tx.gas_price);
        out["maxPriorityFeePerGas"] = quantity(priority);
    }
    Ok(out)
}
pub(crate) fn block(block: &Block, chain_id: u64, full: bool) -> Result<Value> {
    let transactions = block
        .transactions
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            if full {
                transaction(raw, chain_id, Some(block), index)
            } else {
                Ok(json!(qtsos_protocol::keccak256(raw)))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let mut out = header(&block.header)?;
    out["transactions"] = json!(transactions);
    out["uncles"] = json!([]);
    out["totalDifficulty"] = quantity(U256::from(block.header.number) + U256::from(1));
    out["size"] = quantity(block.raw.len() as u64);
    Ok(out)
}
pub(crate) fn header(h: &Header) -> Result<Value> {
    Ok(
        json!({"number":quantity(h.number),"hash":h.hash()?,"parentHash":h.parent_hash,"nonce":data(&h.nonce),
        "sha3Uncles":h.ommers_hash,"logsBloom":data(&h.logs_bloom),"transactionsRoot":h.transactions_root,
        "stateRoot":h.state_root,"receiptsRoot":h.receipts_root,"miner":h.beneficiary,"difficulty":quantity(h.difficulty),
        "extraData":data(&h.extra_data),"gasLimit":quantity(h.gas_limit),"gasUsed":quantity(h.gas_used),
        "timestamp":quantity(h.timestamp),"mixHash":h.mix_hash,"baseFeePerGas":quantity(h.base_fee)}),
    )
}

pub(crate) fn receipts(chain: &Chain, block: &Block) -> Result<Vec<Value>> {
    limited_receipts(chain, block, usize::MAX, usize::MAX)
}
pub(crate) fn subscription_logs(chain: &Chain, block: &Block) -> Result<Vec<Value>> {
    bounded_logs(chain, block, 8 * 1024 * 1024, 4096)
}
pub(crate) fn bounded_logs(
    chain: &Chain,
    block: &Block,
    max_bytes: usize,
    max_logs: usize,
) -> Result<Vec<Value>> {
    let receipts = limited_receipts(chain, block, max_bytes, max_logs)?;
    Ok(receipts
        .into_iter()
        .flat_map(|mut r| r["logs"].take().as_array().cloned().unwrap_or_default())
        .collect())
}
fn limited_receipts(
    chain: &Chain,
    block: &Block,
    max_bytes: usize,
    max_logs: usize,
) -> Result<Vec<Value>> {
    let raw = chain.receipts(block.header.number)?;
    if raw.iter().map(Vec::len).sum::<usize>() > max_bytes {
        return Err(qtsos_chain::Error::LimitExceeded(
            "receipt byte budget exceeded; recover with bounded eth_getLogs queries".into(),
        )
        .into());
    }
    if raw.len() != block.transactions.len() {
        return Err(error("receipt count mismatch"));
    }
    let mut previous = 0u64;
    let mut log_index = 0u64;
    let mut results = Vec::new();
    for (index, (receipt, tx)) in raw.iter().zip(&block.transactions).enumerate() {
        let transaction = SignedTransaction::decode(tx, chain.chain_id())?;
        let payload = if transaction.kind == 0 {
            receipt.as_slice()
        } else {
            if receipt.first() != Some(&transaction.kind) {
                return Err(error("receipt type mismatch"));
            }
            &receipt[1..]
        };
        let root = r::decode(payload)?;
        let fields = root.list()?;
        if fields.len() != 4 {
            return Err(error("unsupported receipt payload"));
        }
        let cumulative = fields[1].u64()?;
        let gas = cumulative
            .checked_sub(previous)
            .ok_or_else(|| error("receipt cumulative gas decreased"))?;
        previous = cumulative;
        let status = fields[0].u64()?;
        if status > 1 {
            return Err(error("invalid receipt status"));
        }
        let mut logs = Vec::new();
        for entry in fields[3].list()? {
            if log_index >= max_logs as u64 {
                return Err(qtsos_chain::Error::LimitExceeded(
                    "block log budget exceeded; recover with bounded eth_getLogs queries".into(),
                )
                .into());
            }
            let f = entry.list()?;
            if f.len() != 3 {
                return Err(error("invalid log payload"));
            }
            let address = Address::from(qtsos_protocol::block::fixed::<20>(&f[0])?);
            let topics = f[1]
                .list()?
                .iter()
                .map(|v| qtsos_protocol::block::fixed::<32>(v).map(B256::from))
                .collect::<qtsos_protocol::Result<Vec<_>>>()?;
            logs.push(json!({"address":address,"topics":topics,"data":data(f[2].bytes()?),"blockNumber":quantity(block.header.number),
                "transactionHash":transaction.hash,"transactionIndex":quantity(index as u64),"blockHash":block.header.hash()?,
                "blockTimestamp":quantity(block.header.timestamp),"logIndex":quantity(log_index),"removed":false}));
            log_index += 1;
        }
        // Besu exposes the attempted CREATE address even when execution fails.
        // The receipt status and deployed code determine whether creation succeeded.
        let contract = if transaction.to.is_none() {
            let hash = qtsos_protocol::keccak256(r::list(&[
                r::bytes(transaction.signer.as_slice()),
                r::number(transaction.nonce),
            ]));
            Some(Address::from_slice(&hash.as_slice()[12..]))
        } else {
            None
        };
        let price = transaction
            .priority_fee
            .map(|p| {
                transaction
                    .gas_price
                    .min(block.header.base_fee.saturating_add(p))
            })
            .unwrap_or(transaction.gas_price);
        results.push(json!({"transactionHash":transaction.hash,"transactionIndex":quantity(index as u64),"blockHash":block.header.hash()?,
            "blockNumber":quantity(block.header.number),"from":transaction.signer,"to":transaction.to,"cumulativeGasUsed":quantity(cumulative),
            "gasUsed":quantity(gas),"contractAddress":contract,"logs":logs,"logsBloom":data(fields[2].bytes()?),
            "status":quantity(status),"type":quantity(transaction.kind),"effectiveGasPrice":quantity(price)}));
    }
    Ok(results)
}

/// Wire formatting stays here: trie code exposes typed values and raw RLP nodes.
pub(crate) fn proof(value: qtsos_chain::AccountProof) -> Value {
    let nodes = |proof: &[Vec<u8>]| proof.iter().map(|node| data(node)).collect::<Vec<_>>();
    json!({"address":value.address,"balance":quantity(value.account.balance),"nonce":quantity(value.account.nonce),
        "codeHash":value.account.code_hash,"storageHash":value.account.storage_root,
        "accountProof":nodes(&value.account_proof),
        "storageProof":value.storage_proof.iter().map(|slot|json!({"key":data(&slot.key.to_be_bytes::<32>()),"value":quantity(slot.value),"proof":nodes(&slot.proof)})).collect::<Vec<_>>()})
}

pub(crate) fn access_list(result: qtsos_chain::AccessListResult) -> Value {
    let mut output = json!({"accessList":result.access_list.iter().map(|(address,keys)|json!({"address":address,"storageKeys":keys})).collect::<Vec<_>>(),"gasUsed":quantity(result.gas_used)});
    if let Some(error) = result.error {
        output["error"] = json!(error);
    }
    output
}
