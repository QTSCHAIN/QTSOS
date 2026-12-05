//! Build and validate proposals in a staged StateView; persistence requires a real commit quorum.
use crate::{execution, invalid, trie_state::StateView, Chain, Result};
use qtsos_protocol::{
    block::{ordered_root, EMPTY_OMMERS},
    safe_rlp as r,
    shieldbft::{ExtraData, Vote},
    Address, Block, Header,
};

fn assemble(header: Vec<u8>, transactions: &[Vec<u8>]) -> Result<Block> {
    let items = transactions
        .iter()
        .map(|tx| {
            if matches!(tx.first(), Some(1 | 2)) {
                r::bytes(tx)
            } else {
                tx.clone()
            }
        })
        .collect::<Vec<_>>();
    Ok(Block::decode(&r::list(&[
        header,
        r::list(&items),
        r::list(&[]),
    ]))?)
}
impl Chain {
    pub fn build_proposal(
        &self,
        proposer: Address,
        round: u64,
        timestamp: u64,
        vote: Option<Vote>,
        transactions: Vec<Vec<u8>>,
    ) -> Result<Block> {
        self.build_proposal_authenticated(
            proposer,
            round,
            timestamp,
            vote,
            transactions,
            Vec::new(),
        )
    }
    pub fn build_proposal_authenticated(
        &self,
        proposer: Address,
        round: u64,
        timestamp: u64,
        vote: Option<Vote>,
        transactions: Vec<Vec<u8>>,
        envelopes: Vec<qtsos_protocol::auth::HybridEnvelope>,
    ) -> Result<Block> {
        let parent = self.head();
        let next_height = parent
            .number
            .checked_add(1)
            .ok_or_else(|| invalid("height overflow"))?;
        let hybrid = if let Some(registry) = self.hybrid_registry() {
            if envelopes.len() > qtsos_protocol::auth::MAX_BLOCK_WITNESSES {
                return Err(invalid("block witness count exceeded"));
            }
            let mut witnesses = Vec::new();
            for e in &envelopes {
                let index = transactions
                    .iter()
                    .position(|raw| *raw == e.payload)
                    .ok_or_else(|| invalid("witness has no matching transaction"))?;
                qtsos_protocol::auth::verify_transaction_witness(registry, e, next_height)?;
                witnesses.push(qtsos_protocol::auth::CompactWitness::from_envelope(
                    index as u64,
                    e,
                )?);
            }
            witnesses.sort_by_key(|w| w.index);
            let next = crate::auth::transition(
                self.spec(),
                registry,
                next_height,
                &transactions,
                &witnesses,
            )?;
            Some(
                qtsos_protocol::auth::BlockAuthentication {
                    parent_root: registry.digest()?,
                    registry_root: next.digest()?,
                    witnesses,
                }
                .encode()?,
            )
        } else {
            if !envelopes.is_empty() {
                return Err(invalid("legacy proposal cannot carry hybrid witnesses"));
            }
            None
        };
        let extra = ExtraData {
            consensus_seals: self
                .spec()
                .hybrid
                .as_ref()
                .and_then(|p| p.consensus_activation_height)
                .map(|_| vec![]),
            hybrid,
            vanity: vec![0; 32],
            validators: self.pending_validators(),
            vote,
            round,
            seals: Vec::new(),
        };
        let mut fields = parent.fields.clone();
        fields[0] = r::bytes(parent.hash()?.as_slice());
        fields[1] = r::bytes(EMPTY_OMMERS.as_slice());
        fields[2] = r::bytes(proposer.as_slice());
        fields[4] = r::bytes(ordered_root(&transactions).as_slice());
        fields[5] = r::bytes(ordered_root(&[]).as_slice());
        fields[6] = r::bytes(&[0; 256]);
        fields[8] = r::number(
            parent
                .number
                .checked_add(1)
                .ok_or_else(|| invalid("height overflow"))?,
        );
        fields[10] = r::number(0);
        fields[11] = r::number(timestamp);
        fields[12] = r::bytes(&extra.encode());
        fields[15] = r::uint(parent.next_base_fee()?);
        let candidate = assemble(r::list(&fields), &transactions)?;
        self.verifier.verify_proposal(parent, &candidate)?;
        let mut view = StateView::new(&self.store, parent.state_root);
        let output = execution::execute(&mut view, &self.verifier.spec, &candidate)?;
        crate::auth::check_reserved_code(&mut view, &self.verifier.spec)?;
        fields[3] = r::bytes(view.finish()?.root.as_slice());
        fields[5] = r::bytes(output.receipts_root.as_slice());
        fields[6] = r::bytes(&output.logs_bloom);
        fields[10] = r::number(output.gas_used);
        assemble(r::list(&fields), &transactions)
    }
    pub fn validate_proposal(&self, block: &Block) -> Result<()> {
        self.verifier.verify_proposal(self.head(), block)?;
        if let Some(registry) = self.hybrid_registry() {
            crate::auth::verify_block(self.spec(), registry, block)?;
        }
        if block.header.base_fee != self.head().next_base_fee()? {
            return Err(invalid(
                "proposal base fee differs from parent-derived London base fee",
            ));
        }
        let mut view = StateView::new(&self.store, self.head().state_root);
        let output = execution::execute(&mut view, &self.verifier.spec, block)?;
        crate::auth::check_reserved_code(&mut view, &self.verifier.spec)?;
        if output.gas_used != block.header.gas_used
            || output.logs_bloom != block.header.logs_bloom
            || output.receipts_root != block.header.receipts_root
            || view.finish()?.root != block.header.state_root
        {
            return Err(invalid("proposal execution outputs differ from header"));
        }
        Ok(())
    }
}
pub fn replace_round(block: &Block, round: u64, seals: Vec<Vec<u8>>) -> Result<Block> {
    let mut extra = ExtraData::decode(&block.header.extra_data)?;
    extra.round = round;
    extra.seals = seals;
    if let Some(seals) = &mut extra.consensus_seals {
        seals.clear();
    }
    let header = Header::decode(&block.header.with_extra(&extra.encode()))?;
    assemble(header.raw, &block.transactions)
}

pub fn with_consensus_seals(
    block: &Block,
    seals: Vec<qtsos_protocol::auth::ConsensusSeal>,
) -> Result<Block> {
    let mut extra = ExtraData::decode(&block.header.extra_data)?;
    if extra.consensus_seals.is_none() {
        return Err(invalid(
            "consensus certificate requires the hybrid consensus profile",
        ));
    }
    extra.consensus_seals = Some(seals);
    assemble(
        block.header.with_extra(&extra.encode()),
        &block.transactions,
    )
}
