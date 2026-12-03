use crate::{invalid, trie_state::StateView, Chain, Result};
use qtsos_protocol::{transaction::SignedTransaction, Address, U256};
use revm::{
    primitives::{AccessListItem, SpecId, TxEnv, TxKind},
    Evm,
};

#[derive(Clone)]
pub struct CallRequest {
    pub from: Address,
    pub to: Option<Address>,
    pub value: U256,
    pub input: Vec<u8>,
    pub gas: u64,
    pub gas_price: Option<U256>,
    pub priority_fee: Option<U256>,
    pub access_list: Vec<(Address, Vec<qtsos_protocol::B256>)>,
}
#[derive(Debug)]
pub struct CallResult {
    pub success: bool,
    pub gas_used: u64,
    pub output: Vec<u8>,
    pub out_of_gas: bool,
    pub error: Option<String>,
}

impl Chain {
    pub fn validate_pool_transaction(&self, tx: &SignedTransaction) -> Result<()> {
        if tx.nonce == u64::MAX
            || tx.nonce < self.account_info(tx.signer)?.map(|a| a.nonce).unwrap_or(0)
        {
            return Err(invalid(
                "transaction nonce is stale or cannot be incremented",
            ));
        }
        if tx.gas_limit > self.head.gas_limit {
            return Err(invalid("transaction gas exceeds block gas limit"));
        }
        let request = TxEnv {
            caller: tx.signer,
            gas_limit: tx.gas_limit,
            gas_price: tx.gas_price,
            gas_priority_fee: tx.priority_fee,
            transact_to: tx.to.map(TxKind::Call).unwrap_or(TxKind::Create),
            value: tx.value,
            data: tx.input.clone().into(),
            nonce: None,
            chain_id: tx.chain_id,
            access_list: tx
                .access_list
                .iter()
                .map(|(address, keys)| AccessListItem {
                    address: *address,
                    storage_keys: keys.clone(),
                })
                .collect(),
            ..Default::default()
        };
        let mut evm = Evm::builder()
            .with_db(StateView::new(&self.store, self.head.state_root))
            .with_spec_id(SpecId::LONDON)
            .modify_cfg_env(|cfg| {
                cfg.chain_id = self.chain_id();
                cfg.limit_contract_code_size = Some(self.verifier.spec.contract_size_limit);
            })
            .modify_block_env(|env| {
                env.number = U256::from(self.head.number);
                env.gas_limit = U256::from(self.head.gas_limit);
                // Below-basefee transactions may be parked in the local pool, never imported this way.
                env.basefee = U256::ZERO;
                env.prevrandao = None;
            })
            .with_tx_env(request)
            .build();
        evm.preverify_transaction()
            .map_err(|e| invalid(format!("pool transaction validation: {e:?}")))
    }

    pub fn call(&self, request: &CallRequest) -> Result<CallResult> {
        self.state_at(self.head.number)?.call(request)
    }
}
impl crate::StateAt<'_> {
    pub fn call(&self, request: &CallRequest) -> Result<CallResult> {
        self.inspect_call(request, None, revm::inspectors::NoOpInspector)
            .map(|(result, _)| result)
    }

    pub(crate) fn inspect_call<I>(
        &self,
        request: &CallRequest,
        nonce: Option<u64>,
        inspector: I,
    ) -> Result<(CallResult, I)>
    where
        I: for<'db> revm::Inspector<StateView<'db>>,
    {
        if request.gas == 0 || request.gas > self.header.gas_limit {
            return Err(invalid("call gas outside block limit"));
        }
        let tx = TxEnv {
            caller: request.from,
            gas_limit: request.gas,
            gas_price: request.gas_price.unwrap_or(self.header.base_fee),
            gas_priority_fee: request.priority_fee,
            transact_to: request.to.map(TxKind::Call).unwrap_or(TxKind::Create),
            value: request.value,
            data: request.input.clone().into(),
            nonce: None,
            chain_id: Some(self.chain.chain_id()),
            access_list: request
                .access_list
                .iter()
                .map(|(address, keys)| AccessListItem {
                    address: *address,
                    storage_keys: keys.clone(),
                })
                .collect(),
            ..Default::default()
        };
        let mut view = StateView::new(&self.chain.store, self.header.state_root);
        if let Some(nonce) = nonce {
            view.simulation_nonce(request.from, nonce)?;
        }
        let mut evm = Evm::builder()
            .with_db(view)
            .with_external_context(inspector)
            .with_spec_id(SpecId::LONDON)
            .modify_cfg_env(|cfg| {
                cfg.chain_id = self.chain.chain_id();
                cfg.limit_contract_code_size = Some(self.chain.verifier.spec.contract_size_limit);
                cfg.disable_balance_check = true;
                cfg.disable_eip3607 = true;
                cfg.disable_base_fee = true;
            })
            .modify_block_env(|env| {
                env.number = U256::from(self.header.number);
                env.timestamp = U256::from(self.header.timestamp);
                env.gas_limit = U256::from(self.header.gas_limit);
                env.basefee = self.header.base_fee;
                env.coinbase = self
                    .chain
                    .verifier
                    .spec
                    .mining_beneficiary
                    .unwrap_or(self.header.beneficiary);
                env.difficulty = self.header.difficulty;
                env.prevrandao = None;
            })
            .with_tx_env(tx)
            .append_handler_register(revm::inspector_handle_register)
            .build();
        let result = evm
            .transact()
            .map_err(|e| invalid(format!("call validation: {e:?}")))?
            .result;
        let inspector = evm.context.external;
        let error = match &result {
            revm::primitives::ExecutionResult::Success { .. } => None,
            revm::primitives::ExecutionResult::Revert { .. } => {
                Some("execution reverted".to_owned())
            }
            revm::primitives::ExecutionResult::Halt { reason, .. } => {
                Some(format!("execution halted: {reason:?}"))
            }
        };
        let out_of_gas = matches!(
            &result,
            revm::primitives::ExecutionResult::Halt {
                reason: revm::primitives::HaltReason::OutOfGas(_),
                ..
            }
        );
        Ok((
            CallResult {
                success: result.is_success(),
                gas_used: result.gas_used(),
                output: result
                    .output()
                    .map(|bytes| bytes.to_vec())
                    .unwrap_or_default(),
                out_of_gas,
                error,
            },
            inspector,
        ))
    }
}
