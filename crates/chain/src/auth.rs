//! Deterministic header-committed registry transitions and transaction witness admission.
use crate::{invalid, trie_state::StateView, Chain, Result};
use qtsos_protocol::{auth::*, Address, ChainSpec};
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
pub(crate) use qtsos_protocol::auth::{
    transition_registry as transition, verify_registry_block as verify_block,
};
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
            serde_json::json!({"profile":if profile.consensus_activation_height.is_some() {"QTS Hybrid Consensus v1"} else {"QTS Hybrid Transactions v1"},"chainId":self.chain_id(),"genesisHash":self.genesis_hash()?,"blockNumber":self.head().number,"blockHash":self.head().hash()?,"registryRoot":format!("0x{}",hex::encode(registry.digest()?)),"activationHeight":profile.activation_height,"transactionsRequiredNextBlock":next>=profile.activation_height,"registryAddress":REGISTRY_ADDRESS,"key":key,"consensusPostQuantum":profile.consensus_activation_height.is_some_and(|h|self.head().number>=h),"consensusActivationHeight":profile.consensus_activation_height,"consensusRequiredNextBlock":profile.consensus_activation_height.is_some_and(|h|next>=h),"contractAuthorizationPostQuantum":false}),
        )
    }
}
