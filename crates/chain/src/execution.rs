use crate::{invalid, Error, Result};
use qtsos_protocol::{
    block::ordered_root, keccak256, safe_rlp as r, transaction::SignedTransaction, Block,
    ChainSpec, B256, U256,
};
use revm::{
    primitives::{AccessListItem, Log, SpecId, TxEnv, TxKind},
    Evm,
};

pub(crate) struct ExecutedBlock {
    /// Canonical consensus receipts (typed envelope included), never Besu disk receipts.
    pub receipts: Vec<Vec<u8>>,
    pub gas_used: u64,
    pub receipts_root: B256,
    pub logs_bloom: Vec<u8>,
}

pub(crate) trait ExecutionState: revm::Database<Error = Error> {
    fn apply_changes(&mut self, changes: revm::primitives::EvmState) -> Result<()>;
}
impl ExecutionState for crate::trie_state::StateView<'_> {
    fn apply_changes(&mut self, changes: revm::primitives::EvmState) -> Result<()> {
        self.apply(changes)
    }
}
#[cfg(test)]
impl ExecutionState for crate::state::WorldState {
    fn apply_changes(&mut self, changes: revm::primitives::EvmState) -> Result<()> {
        self.apply(changes);
        Ok(())
    }
}

pub(crate) fn execute(
    next: &mut impl ExecutionState,
    spec: &ChainSpec,
    block: &Block,
) -> Result<ExecutedBlock> {
    let header = &block.header;
    let mut receipts = Vec::new();
    let mut cumulative = 0u64;
    let mut block_bloom = vec![0u8; 256];
    for (index, raw) in block.transactions.iter().enumerate() {
        let transaction = SignedTransaction::decode(raw, spec.chain_id)?;
        let remaining = header
            .gas_limit
            .checked_sub(cumulative)
            .ok_or_else(|| invalid("block gas overflow"))?;
        if transaction.gas_limit > remaining {
            return Err(invalid(format!(
                "transaction {index} gas limit exceeds remaining block gas"
            )));
        }
        let tx = TxEnv {
            caller: transaction.signer,
            gas_limit: transaction.gas_limit,
            gas_price: transaction.gas_price,
            gas_priority_fee: transaction.priority_fee,
            transact_to: transaction.to.map(TxKind::Call).unwrap_or(TxKind::Create),
            value: transaction.value,
            data: transaction.input.into(),
            nonce: Some(transaction.nonce),
            chain_id: transaction.chain_id,
            access_list: transaction
                .access_list
                .into_iter()
                .map(|(address, storage_keys)| AccessListItem {
                    address,
                    storage_keys,
                })
                .collect(),
            ..Default::default()
        };
        let output = Evm::builder()
            .with_db(&mut *next)
            .with_spec_id(SpecId::LONDON)
            .modify_cfg_env(|cfg| {
                cfg.chain_id = spec.chain_id;
                cfg.limit_contract_code_size = Some(spec.contract_size_limit);
                // All authorization, balance, nonce, fee, and intrinsic gas checks remain enabled.
            })
            .modify_block_env(|env| {
                env.number = U256::from(header.number);
                env.coinbase = spec.mining_beneficiary.unwrap_or(header.beneficiary);
                env.timestamp = U256::from(header.timestamp);
                env.gas_limit = U256::from(header.gas_limit);
                env.basefee = header.base_fee;
                env.difficulty = header.difficulty;
                env.prevrandao = None;
            })
            .with_tx_env(tx)
            .build()
            .transact()
            .map_err(|error| invalid(format!("transaction {index} invalid: {error:?}")))?;
        cumulative = cumulative
            .checked_add(output.result.gas_used())
            .ok_or_else(|| invalid("cumulative gas overflow"))?;
        let bloom = logs_bloom(output.result.logs());
        for (dst, src) in block_bloom.iter_mut().zip(&bloom) {
            *dst |= src;
        }
        let logs = r::list(
            &output
                .result
                .logs()
                .iter()
                .map(|log| {
                    r::list(&[
                        r::bytes(log.address.as_slice()),
                        r::list(
                            &log.data
                                .topics()
                                .iter()
                                .map(|topic| r::bytes(topic.as_slice()))
                                .collect::<Vec<_>>(),
                        ),
                        r::bytes(&log.data.data),
                    ])
                })
                .collect::<Vec<_>>(),
        );
        let payload = r::list(&[
            r::number(u64::from(output.result.is_success())),
            r::number(cumulative),
            r::bytes(&bloom),
            logs,
        ]);
        let receipt = if transaction.kind == 0 {
            payload
        } else {
            let mut envelope = vec![transaction.kind];
            envelope.extend(payload);
            envelope
        };
        receipts.push(receipt);
        // Revert/halt is a valid receipt: REVM retains nonce/fees and reverts call-local changes.
        next.apply_changes(output.state)?;
    }
    Ok(ExecutedBlock {
        receipts_root: ordered_root(&receipts),
        receipts,
        gas_used: cumulative,
        logs_bloom: block_bloom,
    })
}

fn logs_bloom(logs: &[Log]) -> Vec<u8> {
    let mut bloom = vec![0u8; 256];
    for log in logs {
        for bytes in std::iter::once(log.address.as_slice())
            .chain(log.data.topics().iter().map(|topic| topic.as_slice()))
        {
            let hash = keccak256(bytes);
            for pair in hash[..6].chunks_exact(2) {
                let bit = (usize::from(pair[0]) << 8 | usize::from(pair[1])) & 2047;
                bloom[255 - bit / 8] |= 1 << (bit % 8);
            }
        }
    }
    bloom
}

#[cfg(test)]
mod reference_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::state::{state_root, WorldState};
    use qtsos_protocol::{
        decode_hex,
        spec::{quantity, GenesisAccount},
        Address,
    };
    use serde_json::Value;
    use std::collections::BTreeMap;

    fn accounts(value: &Value) -> BTreeMap<Address, GenesisAccount> {
        value
            .as_object()
            .unwrap()
            .iter()
            .map(|(address, account)| {
                let storage = account["storage"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| {
                        (
                            quantity(&Value::String(key.clone())).unwrap(),
                            quantity(value).unwrap(),
                        )
                    })
                    .filter(|(_, value)| *value != U256::ZERO)
                    .collect();
                (
                    address.parse().unwrap(),
                    GenesisAccount {
                        nonce: quantity(&account["nonce"]).unwrap().try_into().unwrap(),
                        balance: quantity(&account["balance"]).unwrap(),
                        code: decode_hex(account["code"].as_str().unwrap(), 1024 * 1024).unwrap(),
                        storage,
                    },
                )
            })
            .collect()
    }
    #[test]
    fn official_london_execution_vectors_match_independent_post_states_and_receipts() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/london-execution-reference.json"
        ))
        .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let block = Block::decode(
                &decode_hex(case["block_rlp"].as_str().unwrap(), 1024 * 1024).unwrap(),
            )
            .unwrap();
            block.verify_body().unwrap();
            let keys = crate::test_support::keys(1);
            let mut spec = crate::test_support::spec(&keys);
            spec.chain_id = 1;
            spec.contract_size_limit = 24576;
            spec.mining_beneficiary = None;
            let mut state = WorldState {
                accounts: accounts(&case["pre"]),
                ..Default::default()
            };
            let output = execute(&mut state, &spec, &block).unwrap();
            assert_eq!(output.gas_used, block.header.gas_used, "{name}: gas");
            assert_eq!(output.logs_bloom, block.header.logs_bloom, "{name}: bloom");
            assert_eq!(
                output.receipts_root, block.header.receipts_root,
                "{name}: receipts"
            );
            // Test-only reference PoW reward: QTSOS QBFT must never issue this reward.
            let miner = state
                .accounts
                .entry(block.header.beneficiary)
                .or_insert_with(|| GenesisAccount {
                    nonce: 0,
                    balance: U256::ZERO,
                    code: Vec::new(),
                    storage: BTreeMap::new(),
                });
            miner.balance += quantity(&case["block_reward"]).unwrap();
            assert_eq!(
                state.accounts,
                accounts(&case["post"]),
                "{name}: complete post state"
            );
            assert_eq!(
                state_root(&state.accounts),
                block.header.state_root,
                "{name}: official state root"
            );
        }
    }

    #[test]
    fn official_state_transitions_commit_and_recover_in_qtsos_qbft_database() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/london-execution-reference.json"
        ))
        .unwrap();
        let keys = crate::test_support::keys(5);
        for case in fixture["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let original = Block::decode(
                &decode_hex(case["block_rlp"].as_str().unwrap(), 1024 * 1024).unwrap(),
            )
            .unwrap();
            let raw = crate::test_support::genesis_json(&keys, case["pre"].clone(), 30000);
            let mut genesis: Value = serde_json::from_slice(&raw).unwrap();
            genesis["config"]["chainId"] = serde_json::json!(1);
            genesis["config"]["contractSizeLimit"] = serde_json::json!(24576);
            genesis["config"]["qbft"]["miningbeneficiary"] =
                serde_json::json!(original.header.beneficiary.to_string());
            genesis["gasLimit"] = serde_json::json!(original.header.gas_limit);
            // Choose the genesis fee whose empty-parent EIP-1559 update yields the
            // independent vector's unchanged block fee: floor(8*fee/7).
            genesis["baseFeePerGas"] = serde_json::json!((original.header.base_fee
                * U256::from(8)
                / U256::from(7))
            .to_string());
            let spec = ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap();
            let mut expected = accounts(&case["post"]);
            let miner = expected.get_mut(&original.header.beneficiary).unwrap();
            miner.balance -= quantity(&case["block_reward"]).unwrap();
            if miner.balance == U256::ZERO && miner.nonce == 0 && miner.code.is_empty() {
                expected.remove(&original.header.beneficiary);
            }
            // Adapt consensus-only fields and remove the reference PoW reward. Transactions,
            // gas, receipts, bloom, and all remaining expected state are independent literals.
            let skeleton = crate::test_support::block(
                &spec.genesis,
                &keys,
                &keys[..4],
                crate::test_support::address(&keys[0]),
                None,
                0,
            );
            let mut fields = original.header.fields.clone();
            fields[0] = r::bytes(spec.genesis.hash().unwrap().as_slice());
            fields[2] = r::bytes(crate::test_support::address(&keys[0]).as_slice());
            fields[3] = r::bytes(state_root(&expected).as_slice());
            fields[7] = r::number(1);
            fields[12] = r::bytes(&skeleton.header.extra_data);
            fields[13] = r::bytes(qtsos_protocol::spec::BFT_MIX.as_slice());
            let header = crate::test_support::sign(
                &qtsos_protocol::Header::decode(&r::list(&fields)).unwrap(),
                &keys[..4],
            );
            let raw = r::decode(&original.raw).unwrap();
            let parts = raw.list().unwrap();
            let block = Block::decode(&r::list(&[
                header.raw,
                parts[1].raw.to_vec(),
                parts[2].raw.to_vec(),
            ]))
            .unwrap();
            let directory = tempfile::tempdir().unwrap();
            let mut chain = crate::Chain::open(directory.path(), spec.clone()).unwrap();
            chain
                .import(&block)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                chain.store.export_state(chain.head.state_root).unwrap(),
                expected,
                "{name}: persisted state"
            );
            drop(chain);
            let recovered = crate::Chain::open(directory.path(), spec).unwrap();
            assert_eq!(
                recovered
                    .store
                    .export_state(recovered.head.state_root)
                    .unwrap(),
                expected,
                "{name}: recovered state"
            );
        }
    }
}
