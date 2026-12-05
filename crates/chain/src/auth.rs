//! Deterministic header-committed registry transitions and transaction witness admission.
use crate::{invalid, trie_state::StateView, Chain, Result};
use qtsos_protocol::{
    auth::*, shieldbft::ExtraData, transaction::SignedTransaction, Address, Block, ChainSpec,
};
use revm::Database;

pub(crate) fn genesis_registry(spec: &ChainSpec) -> Result<Option<KeyRegistry>> {
    spec.hybrid
        .as_ref()
        .map(|p| {
            Ok(KeyRegistry::from_genesis(
                ChainIdentity {
                    chain_id: spec.chain_id,
                    genesis_hash: spec.genesis.hash()?,
                },
                p.genesis_keys.clone(),
            )?)
        })
        .transpose()
}
pub(crate) fn checkpoint(spec: &ChainSpec, json: &Option<String>) -> Result<Option<KeyRegistry>> {
    match (&spec.hybrid, json) {
        (None, None) => Ok(None),
        (Some(p), Some(json)) => {
            let r = KeyRegistry::from_json(json.as_bytes())?;
            if r.identity().chain_id != spec.chain_id
                || r.identity().genesis_hash != spec.genesis.hash()?
                || r.genesis_keys() != p.genesis_keys
            {
                return Err(invalid(
                    "registry checkpoint differs from genesis trust anchors",
                ));
            }
            Ok(Some(r))
        }
        _ => Err(invalid("registry checkpoint does not match chain profile")),
    }
}
pub(crate) fn transition(
    spec: &ChainSpec,
    parent: &KeyRegistry,
    number: u64,
    transactions: &[Vec<u8>],
    witnesses: &[CompactWitness],
) -> Result<KeyRegistry> {
    let profile = spec
        .hybrid
        .as_ref()
        .ok_or_else(|| invalid("hybrid profile is not configured"))?;
    if transactions.len() > MAX_HYBRID_TRANSACTIONS
        || transactions.iter().any(|raw| raw.len() > MAX_PAYLOAD_BYTES)
        || witnesses.len() > MAX_BLOCK_WITNESSES
        || witnesses.windows(2).any(|p| p[0].index >= p[1].index)
        || witnesses
            .iter()
            .any(|w| w.index >= transactions.len() as u64)
    {
        return Err(invalid(
            "hybrid block transaction/witness budget or ordering violation",
        ));
    }
    let mut next = parent.clone();
    let mut registrations = 0;
    let mut index = 0;
    for (n, raw) in transactions.iter().enumerate() {
        let tx = SignedTransaction::decode(raw, spec.chain_id)?;
        if tx.chain_id != Some(spec.chain_id) {
            return Err(invalid(
                "hybrid profile requires chain-protected transactions",
            ));
        }
        let witness = witnesses.get(index).filter(|w| w.index == n as u64);
        if witness.is_some() {
            index += 1;
        }
        if let Some(w) = witness {
            verify_transaction_witness(
                parent,
                &w.envelope(raw.clone(), parent.identity().clone())?,
                number,
            )?;
        }
        if let Some(binding) = registration_binding(&tx)? {
            registrations += 1;
            if registrations > MAX_REGISTRATIONS_PER_BLOCK
                || witness.is_none()
                || binding.effective_height <= number
            {
                return Err(invalid("registration requires a future effective height, a complete transaction witness and a bounded count"));
            }
            next.apply(binding, number)?;
        } else if number >= profile.activation_height && witness.is_none() {
            return Err(invalid("mandatory hybrid transaction witness missing"));
        }
    }
    Ok(next)
}
pub(crate) fn verify_block(
    spec: &ChainSpec,
    parent: &KeyRegistry,
    block: &Block,
) -> Result<KeyRegistry> {
    let extra = ExtraData::decode(&block.header.extra_data)?;
    let auth = BlockAuthentication::decode(
        extra
            .hybrid
            .as_deref()
            .ok_or_else(|| invalid("hybrid header extension missing"))?,
    )?;
    if auth.parent_root != parent.digest()? {
        return Err(invalid("parent registry root mismatch"));
    }
    let next = transition(
        spec,
        parent,
        block.header.number,
        &block.transactions,
        &auth.witnesses,
    )?;
    if auth.registry_root != next.digest()? {
        return Err(invalid("post-block registry root mismatch"));
    }
    Ok(next)
}
pub(crate) fn check_reserved_code(view: &mut StateView<'_>, spec: &ChainSpec) -> Result<()> {
    if spec.hybrid.is_some()
        && view.basic(REGISTRY_ADDRESS)?.is_some_and(|a| {
            a.code_hash != qtsos_protocol::keccak256([])
                && a.code_hash != qtsos_protocol::B256::ZERO
        })
    {
        return Err(invalid("hybrid registry address cannot contain EVM code"));
    }
    Ok(())
}
impl Chain {
    pub fn hybrid_registry(&self) -> Option<&KeyRegistry> {
        self.hybrid_registry.as_ref()
    }
    pub fn validate_pool_auth(&self, raw: &[u8], envelope: Option<&HybridEnvelope>) -> Result<()> {
        let Some(registry) = self.hybrid_registry.as_ref() else {
            if envelope.is_some() {
                return Err(invalid(
                    "hybrid submission requires a hybrid genesis profile",
                ));
            }
            return Ok(());
        };
        let number = self
            .head()
            .number
            .checked_add(1)
            .ok_or_else(|| invalid("height overflow"))?;
        let witnesses = if let Some(e) = envelope {
            if e.payload != raw {
                return Err(invalid(
                    "hybrid witness payload differs from submitted transaction",
                ));
            }
            // Validate the supplied full context too, not just the reconstructed compact context.
            verify_transaction_witness(registry, e, number)?;
            vec![CompactWitness::from_envelope(0, e)?]
        } else {
            vec![]
        };
        transition(self.spec(), registry, number, &[raw.to_vec()], &witnesses)?;
        Ok(())
    }
    pub fn hybrid_summary(&self, signer: Option<Address>) -> Result<serde_json::Value> {
        let registry = self
            .hybrid_registry
            .as_ref()
            .ok_or_else(|| invalid("hybrid profile is not configured"))?;
        let profile = self
            .spec()
            .hybrid
            .as_ref()
            .ok_or_else(|| invalid("hybrid profile is not configured"))?;
        let next = self
            .head()
            .number
            .checked_add(1)
            .ok_or_else(|| invalid("height overflow"))?;
        let key=signer.map(|s|registry.key_at(s,next).map(|(epoch,public)|serde_json::json!({"signer":s,"epoch":epoch,"publicKey":format!("0x{}",hex::encode(public)),"atBlock":next}))).transpose()?;
        Ok(
            serde_json::json!({"profile":"QTS Hybrid Transactions v1","chainId":self.chain_id(),"genesisHash":self.genesis_hash()?,"blockNumber":self.head().number,"blockHash":self.head().hash()?,"registryRoot":format!("0x{}",hex::encode(registry.digest()?)),"activationHeight":profile.activation_height,"transactionsRequiredNextBlock":next>=profile.activation_height,"registryAddress":REGISTRY_ADDRESS,"key":key,"consensusPostQuantum":false,"contractAuthorizationPostQuantum":false}),
        )
    }
}
