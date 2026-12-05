use super::{
    AuthenticationContext, KeyRegistry, Mldsa65Secret, Mldsa65Verifier, PostQuantumVerifier,
    ML_DSA_65_SUITE,
};
use crate::{
    invalid, keccak256, shieldbft::recover_address, transaction::SignedTransaction, Address, Error,
    Result, B256,
};
use serde::{Deserialize, Serialize};

pub const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
pub const MAX_ENVELOPE_BYTES: usize = MAX_PAYLOAD_BYTES + 4096;
const MAGIC: &[u8; 8] = b"QTSHA001";
const MAX_TRANSACTION_WINDOW: u64 = 10000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Transaction,
    Proposal,
    Prepare,
    Commit,
    RoundChange,
    CommitSeal,
}
impl Purpose {
    pub fn id(self) -> u8 {
        match self {
            Self::Transaction => 1,
            Self::Proposal => 2,
            Self::Prepare => 3,
            Self::Commit => 4,
            Self::RoundChange => 5,
            Self::CommitSeal => 6,
        }
    }
    pub fn from_id(id: u8) -> Result<Self> {
        match id {
            1 => Ok(Self::Transaction),
            2 => Ok(Self::Proposal),
            3 => Ok(Self::Prepare),
            4 => Ok(Self::Commit),
            5 => Ok(Self::RoundChange),
            6 => Ok(Self::CommitSeal),
            _ => Err(Error::Unsupported(
                "unknown hybrid authentication purpose".into(),
            )),
        }
    }
}

/// A detached witness; the original EVM transaction or consensus payload/signature is preserved.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HybridEnvelope {
    pub version: u16,
    pub suite: u16,
    pub context: AuthenticationContext,
    pub valid_until: u64,
    #[serde(with = "super::hex_bytes")]
    pub payload: Vec<u8>,
    #[serde(with = "super::hex_bytes")]
    pub classical_signature: Vec<u8>,
    #[serde(with = "super::hex_bytes")]
    pub pq_signature: Vec<u8>,
}
#[derive(Clone, Copy, Debug)]
pub struct HybridPolicy {
    pub activation_height: u64,
    pub suite_id: u16,
}
#[derive(Debug, Serialize)]
pub struct VerifiedAuthorization {
    pub signer: Address,
    pub purpose: Purpose,
    pub key_epoch: u64,
    pub evaluated_height: u64,
    pub payload_hash: B256,
    pub transaction_hash: Option<B256>,
}
impl HybridEnvelope {
    pub fn sign(
        context: AuthenticationContext,
        valid_until: u64,
        payload: Vec<u8>,
        classical_signature: Vec<u8>,
        key: &Mldsa65Secret,
    ) -> Result<Self> {
        let mut value = Self {
            version: 1,
            suite: ML_DSA_65_SUITE,
            context,
            valid_until,
            payload,
            classical_signature,
            pq_signature: Vec::new(),
        };
        value.validate_classical()?;
        value.pq_signature =
            key.sign(&value.context, &value.message(), &value.classical_signature)?;
        Ok(value)
    }
    fn message(&self) -> Vec<u8> {
        let mut out = self.valid_until.to_be_bytes().to_vec();
        out.extend(&self.payload);
        out
    }
    fn validate_classical(&self) -> Result<Purpose> {
        let c = &self.context;
        if self.version != 1 || self.suite != ML_DSA_65_SUITE || c.protocol_version != 1 {
            return Err(Error::Unsupported(
                "hybrid version or algorithm suite is not implemented".into(),
            ));
        }
        if c.chain_id == 0
            || c.genesis_hash == B256::ZERO
            || c.key_epoch == 0
            || self.payload.len() > MAX_PAYLOAD_BYTES
            || self.valid_until < c.height
        {
            return Err(invalid(
                "invalid hybrid context, validity interval or payload budget",
            ));
        }
        let purpose = Purpose::from_id(c.purpose)?;
        if purpose == Purpose::Transaction {
            if c.round != 0
                || self.valid_until - c.height > MAX_TRANSACTION_WINDOW
                || !self.classical_signature.is_empty()
            {
                return Err(invalid("transaction witness requires round zero, bounded validity and an embedded original signature"));
            }
            let tx = SignedTransaction::decode(&self.payload, c.chain_id)?;
            if tx.chain_id != Some(c.chain_id) || tx.signer != c.signer {
                return Err(invalid("hybrid transaction requires chain-protected authorization by the bound address"));
            }
        } else {
            if self.valid_until != c.height
                || c.round > i32::MAX as u64
                || self.classical_signature.len() != 65
            {
                return Err(invalid("consensus witness requires an exact height/round and original 65-byte signature"));
            }
            if recover_address(keccak256(&self.payload), &self.classical_signature)? != c.signer {
                return Err(invalid(
                    "classical consensus signature does not authorize the context signer",
                ));
            }
        }
        Ok(purpose)
    }
    /// The caller supplies trusted chain/key state, activation policy, height, phase and round.
    /// This verifies a witness; validator membership and transaction nonce/state validity remain caller responsibilities.
    pub fn verify_at(
        &self,
        registry: &KeyRegistry,
        policy: HybridPolicy,
        at: u64,
        purpose: Purpose,
        round: u64,
    ) -> Result<VerifiedAuthorization> {
        if policy.suite_id != ML_DSA_65_SUITE || at < policy.activation_height {
            return Err(Error::Unsupported(
                "hybrid policy suite is unsupported or not active at evaluation height".into(),
            ));
        }
        let (epoch, public) = registry.key_at(self.context.signer, at)?;
        self.verify_selected_key(registry.identity(), at, purpose, round, epoch, public)
    }
    pub(crate) fn verify_selected_key(
        &self,
        identity: &super::ChainIdentity,
        at: u64,
        purpose: Purpose,
        round: u64,
        epoch: u64,
        public: &[u8],
    ) -> Result<VerifiedAuthorization> {
        let actual = self.validate_classical()?;
        let c = &self.context;
        if actual != purpose
            || c.round != round
            || c.chain_id != identity.chain_id
            || c.genesis_hash != identity.genesis_hash
            || at < c.height
            || at > self.valid_until
        {
            return Err(invalid(
                "hybrid chain, purpose, round or evaluation height mismatch",
            ));
        }
        if epoch != c.key_epoch {
            return Err(invalid(
                "hybrid key epoch is not active at evaluation height",
            ));
        }
        Mldsa65Verifier::from_bytes(public)?.verify(
            c,
            &self.message(),
            &self.classical_signature,
            &self.pq_signature,
        )?;
        let hash = keccak256(&self.payload);
        Ok(VerifiedAuthorization {
            signer: c.signer,
            purpose: actual,
            key_epoch: epoch,
            evaluated_height: at,
            payload_hash: hash,
            transaction_hash: (actual == Purpose::Transaction).then_some(hash),
        })
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate_classical()?;
        if self.pq_signature.len() != super::ML_DSA_65_SIGNATURE_BYTES {
            return Err(invalid(
                "hybrid witness requires a complete ML-DSA-65 signature",
            ));
        }
        let c = &self.context;
        let mut out = MAGIC.to_vec();
        out.extend(self.version.to_be_bytes());
        out.extend(self.suite.to_be_bytes());
        out.extend(c.genesis_hash.as_slice());
        out.extend(c.chain_id.to_be_bytes());
        out.extend(c.protocol_version.to_be_bytes());
        out.extend(c.height.to_be_bytes());
        out.extend(c.round.to_be_bytes());
        out.push(c.purpose);
        out.extend(c.signer.as_slice());
        out.extend(c.key_epoch.to_be_bytes());
        out.extend(self.valid_until.to_be_bytes());
        out.extend((self.payload.len() as u32).to_be_bytes());
        out.extend(&self.payload);
        out.push(self.classical_signature.len() as u8);
        out.extend(&self.classical_signature);
        out.extend(&self.pq_signature);
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(invalid("hybrid envelope byte budget exceeded"));
        }
        let mut cur = Cursor(bytes);
        if cur.take::<8>()? != *MAGIC {
            return Err(invalid("unknown hybrid envelope magic"));
        }
        let version = u16::from_be_bytes(cur.take()?);
        let suite = u16::from_be_bytes(cur.take()?);
        let genesis_hash = B256::from(cur.take::<32>()?);
        let chain_id = u64::from_be_bytes(cur.take()?);
        let protocol_version = u32::from_be_bytes(cur.take()?);
        let height = u64::from_be_bytes(cur.take()?);
        let round = u64::from_be_bytes(cur.take()?);
        let purpose = cur.take::<1>()?[0];
        let signer = Address::from(cur.take::<20>()?);
        let key_epoch = u64::from_be_bytes(cur.take()?);
        let valid_until = u64::from_be_bytes(cur.take()?);
        let length = u32::from_be_bytes(cur.take()?) as usize;
        if length > MAX_PAYLOAD_BYTES {
            return Err(invalid("hybrid payload byte budget exceeded"));
        }
        let payload = cur.bytes(length)?.to_vec();
        let length = cur.take::<1>()?[0] as usize;
        if length != 0 && length != 65 {
            return Err(invalid("invalid classical witness length"));
        }
        let classical_signature = cur.bytes(length)?.to_vec();
        let pq_signature = cur.bytes(super::ML_DSA_65_SIGNATURE_BYTES)?.to_vec();
        if !cur.0.is_empty() {
            return Err(invalid("trailing hybrid envelope bytes"));
        }
        let value = Self {
            version,
            suite,
            context: AuthenticationContext {
                genesis_hash,
                chain_id,
                protocol_version,
                height,
                round,
                purpose,
                signer,
                key_epoch,
            },
            valid_until,
            payload,
            classical_signature,
            pq_signature,
        };
        value.validate_classical()?;
        Ok(value)
    }
}
struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(invalid("truncated hybrid envelope"));
        }
        let (value, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(value)
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.bytes(N)?
            .try_into()
            .map_err(|_| invalid("truncated hybrid field"))
    }
}
