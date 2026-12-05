//! Offline hybrid witnesses and authenticated registry snapshots. No node activation or RPC custody.
pub mod keystore;
use crate::{error, wallet, Result};
use clap::{Args, Subcommand, ValueEnum};
use qtsos_protocol::{
    auth::{
        AuthenticationContext, ChainIdentity, HybridEnvelope, HybridPolicy, KeyBinding,
        KeyRegistry, Purpose, MAX_ENVELOPE_BYTES, MAX_PAYLOAD_BYTES, MAX_REGISTRY_BYTES,
        ML_DSA_65_SUITE,
    },
    keccak256,
    shieldbft::recover_address,
    transaction::SignedTransaction,
    ChainSpec,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn capabilities() -> Value {
    json!({"protocol":"QTS Hybrid Authentication v1","scope":"offline witnesses and opt-in loopback transaction/consensus profiles","algorithm":"ML-DSA-65","suite":ML_DSA_65_SUITE,"algorithm_implemented":true,"hybrid_verification":true,"encrypted_key_generation":true,"key_binding_and_rotation":true,"registry_digest":"SHA3-384","transaction_types":[0,1,2],"consensus_purposes":["proposal","prepare","commit","round_change","commit_seal"],"max_payload_bytes":MAX_PAYLOAD_BYTES,"max_registry_bytes":MAX_REGISTRY_BYTES,"chain_registry_anchored":true,"consensus_enforcement":true,"transaction_enforcement":true,"p2p_sidecars":false,"block_header_witness_transport":true,"transaction_witness_gossip":false,"independent_signer_integration":true,"network_activation":false,"default_profile":"legacy","consensus_profile":{"name":"QTS Hybrid Consensus v1","genesis_version":2,"activation_supported":true,"loopback_only":true,"requires_independent_signer":true,"database_versions":[6,7],"max_transaction_bytes_per_block":qtsos_protocol::auth::MAX_CONSENSUS_TRANSACTION_BYTES},"local_profile":{"name":"QTS Hybrid Transactions v1","activation_supported":true,"loopback_only":true,"database_versions":[4,5],"max_block_witnesses":qtsos_protocol::auth::MAX_BLOCK_WITNESSES,"max_block_auth_bytes":qtsos_protocol::auth::MAX_BLOCK_AUTH_BYTES,"max_registrations_per_block":qtsos_protocol::auth::MAX_REGISTRATIONS_PER_BLOCK,"max_transactions_per_block":qtsos_protocol::auth::MAX_HYBRID_TRANSACTIONS}})
}

#[derive(Args)]
pub struct KeyArgs {
    #[arg(long)]
    pub pq_keystore: PathBuf,
    #[arg(long)]
    pub pq_password_file: PathBuf,
}
#[derive(Args)]
pub struct RegistryArgs {
    #[arg(long)]
    pub registry: PathBuf,
    /// Expected SHA3-384 digest from a separately trusted source; never take it from the envelope.
    #[arg(long)]
    pub registry_hash: String,
}
#[derive(Args)]
pub struct BindArgs {
    #[command(flatten)]
    registry: RegistryArgs,
    #[command(flatten)]
    key: KeyArgs,
    #[arg(long)]
    wallet_keystore: PathBuf,
    #[arg(long)]
    wallet_password_file: PathBuf,
    #[arg(long)]
    epoch: u64,
    #[arg(long)]
    effective_height: u64,
    #[arg(long, requires = "previous_password_file")]
    previous_keystore: Option<PathBuf>,
    #[arg(long, requires = "previous_keystore")]
    previous_password_file: Option<PathBuf>,
    #[arg(long)]
    out: PathBuf,
}
#[derive(Clone, Copy, ValueEnum)]
pub enum Phase {
    Transaction,
    Proposal,
    Prepare,
    Commit,
    RoundChange,
    CommitSeal,
}
impl From<Phase> for Purpose {
    fn from(p: Phase) -> Self {
        match p {
            Phase::Transaction => Self::Transaction,
            Phase::Proposal => Self::Proposal,
            Phase::Prepare => Self::Prepare,
            Phase::Commit => Self::Commit,
            Phase::RoundChange => Self::RoundChange,
            Phase::CommitSeal => Self::CommitSeal,
        }
    }
}
#[derive(Args)]
pub struct SignArgs {
    #[command(flatten)]
    registry: RegistryArgs,
    #[command(flatten)]
    key: KeyArgs,
    #[arg(long, value_enum)]
    purpose: Phase,
    /// Exact original signed transaction bytes, or the original consensus signing preimage.
    #[arg(long)]
    payload: PathBuf,
    /// Decode the payload file as 0x-prefixed hex instead of binary.
    #[arg(long)]
    hex_payload: bool,
    /// Original 65-byte classical consensus signature as 0x hex. Never created by this command.
    #[arg(long)]
    classical_signature: Option<PathBuf>,
    #[arg(long)]
    from_height: u64,
    #[arg(long)]
    valid_until: Option<u64>,
    #[arg(long, default_value_t = 0)]
    round: u64,
    #[arg(long)]
    out: PathBuf,
}
#[derive(Args)]
pub struct VerifyArgs {
    #[command(flatten)]
    registry: RegistryArgs,
    #[arg(long)]
    envelope: PathBuf,
    #[arg(long)]
    at_height: u64,
    #[arg(long, value_enum)]
    purpose: Phase,
    #[arg(long, default_value_t = 0)]
    round: u64,
    #[arg(long, default_value_t = 0)]
    activation_height: u64,
}
#[derive(Subcommand)]
pub enum Command {
    /// Create a distinct loopback-only experimental genesis with committed bootstrap PQ keys.
    LocalGenesis {
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        genesis_keys: PathBuf,
        #[arg(long)]
        activation_height: u64,
        #[arg(long)]
        consensus_activation_height: Option<u64>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Export the chain-committed registry from a stopped local database.
    ExportRegistry {
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        chain_dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Encode a paid registry transaction's canonical calldata; still needs transaction signing and a PQ witness.
    RegistrationData {
        #[arg(long)]
        binding: PathBuf,
    },
    /// Create an encrypted independent ML-DSA-65 seed; never prints secret material.
    Keygen {
        #[command(flatten)]
        key: KeyArgs,
    },
    /// Create a NEW empty local registry for the exact genesis identity; does not modify the chain.
    InitRegistry {
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Produce an ECDSA + new-key PoP certificate; rotations additionally require the prior PQ key.
    Bind {
        #[command(flatten)]
        args: Box<BindArgs>,
    },
    /// Validate and append a binding to a NEW snapshot, preserving the input file and digest.
    ApplyBinding {
        #[command(flatten)]
        registry: RegistryArgs,
        #[arg(long)]
        binding: PathBuf,
        #[arg(long)]
        registered_at: u64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Attach a detached hybrid witness to already signed classical operation bytes.
    Sign {
        #[command(flatten)]
        args: Box<SignArgs>,
    },
    /// Require both classical authorization and ML-DSA under a caller-pinned registry and context.
    Verify {
        #[command(flatten)]
        args: Box<VerifyArgs>,
    },
    /// Decode public witness metadata. Inspection alone does not verify the PQ signature.
    Inspect {
        #[arg(long)]
        envelope: PathBuf,
    },
}
pub fn load_registry(args: &RegistryArgs) -> Result<KeyRegistry> {
    let bytes = crate::read_bounded(&args.registry, MAX_REGISTRY_BYTES)?;
    let registry = KeyRegistry::from_json(&bytes)?;
    let expected = qtsos_protocol::decode_hex(&args.registry_hash, 48)?;
    if expected.as_slice() != registry.digest()?.as_slice() {
        return Err(error(
            "registry digest mismatch; a trusted snapshot digest is required",
        ));
    }
    Ok(registry)
}
fn output_registry(registry: &KeyRegistry, path: &Path) -> Result<Value> {
    wallet::write_private(path, &registry.to_json()?)?;
    Ok(
        json!({"registry":path,"registryHash":format!("0x{}",hex::encode(registry.digest()?)),"digestAlgorithm":"SHA3-384","bindings":registry.len(),"chain":registry.identity(),"chainAnchored":false}),
    )
}
fn read_envelope(path: &Path) -> Result<HybridEnvelope> {
    Ok(HybridEnvelope::decode(&crate::read_bounded(
        path,
        MAX_ENVELOPE_BYTES,
    )?)?)
}
pub fn run(command: Command) -> Result<Value> {
    match command {
        Command::LocalGenesis {
            genesis,
            genesis_keys,
            activation_height,
            consensus_activation_height,
            out,
        } => {
            let mut value: Value =
                serde_json::from_slice(&crate::read_bounded(&genesis, 16 * 1024 * 1024)?)?;
            let mut keys: Vec<qtsos_protocol::auth::GenesisKey> =
                serde_json::from_slice(&crate::read_bounded(&genesis_keys, 128 * 1024)?)?;
            keys.sort_by_key(|k| k.signer);
            let profile = qtsos_protocol::auth::HybridConfig {
                version: if consensus_activation_height.is_some() {
                    2
                } else {
                    1
                },
                suite: 1,
                activation_height,
                consensus_activation_height,
                genesis_keys: keys,
            };
            let extra = value["extraData"]
                .as_str()
                .ok_or_else(|| error("genesis extraData missing"))?;
            let mut extra = qtsos_protocol::shieldbft::ExtraData::decode(
                &qtsos_protocol::decode_hex(extra, 1024 * 1024)?,
            )?;
            extra.hybrid = Some(profile.genesis_extension()?);
            extra.consensus_seals = consensus_activation_height.map(|_| vec![]);
            value["extraData"] = json!(format!("0x{}", hex::encode(extra.encode())));
            value["config"]["qtsHybrid"] = serde_json::to_value(profile)?;
            let bytes = serde_json::to_vec_pretty(&value)?;
            let spec = ChainSpec::from_json(&bytes)?;
            wallet::write_private(&out, &bytes)?;
            Ok(
                json!({"genesis":out,"chainId":spec.chain_id,"genesisHash":spec.genesis.hash()?,"profile":if consensus_activation_height.is_some() {"QTS Hybrid Consensus v1"} else {"QTS Hybrid Transactions v1"},"consensusActivationHeight":consensus_activation_height,"loopbackOnly":true,"activationHeight":activation_height,"existingChainModified":false}),
            )
        }
        Command::ExportRegistry {
            genesis,
            chain_dir,
            out,
        } => {
            if !chain_dir.join("chain.db/CURRENT").is_file() {
                return Err(error("chain database missing"));
            }
            let spec = ChainSpec::from_json(&crate::read_bounded(&genesis, 16 * 1024 * 1024)?)?;
            let chain = qtsos_chain::Chain::open(&chain_dir, spec)?;
            let mut output = output_registry(
                chain
                    .hybrid_registry()
                    .ok_or_else(|| error("hybrid chain profile is not configured"))?,
                &out,
            )?;
            output["chainAnchored"] = json!(true);
            output["blockNumber"] = json!(chain.head().number);
            output["blockHash"] = json!(chain.head().hash()?);
            Ok(output)
        }
        Command::RegistrationData { binding } => {
            let binding: KeyBinding =
                serde_json::from_slice(&crate::read_bounded(&binding, 32 * 1024)?)?;
            Ok(
                json!({"to":qtsos_protocol::auth::REGISTRY_ADDRESS,"value":"0x0","input":format!("0x{}",hex::encode(qtsos_protocol::auth::registration_input(&binding)?)),"requiresFullTransactionWitness":true,"broadcast":false}),
            )
        }
        Command::Keygen { key } => {
            keystore::create(&key.pq_keystore, &wallet::password(&key.pq_password_file)?)
        }
        Command::InitRegistry { genesis, out } => {
            let spec = ChainSpec::from_json(&crate::read_bounded(&genesis, 16 * 1024 * 1024)?)?;
            output_registry(
                &KeyRegistry::new(ChainIdentity {
                    genesis_hash: spec.genesis.hash()?,
                    chain_id: spec.chain_id,
                })?,
                &out,
            )
        }
        Command::Bind { args } => {
            let mut registry = load_registry(&args.registry)?;
            let key = keystore::load(
                &args.key.pq_keystore,
                &wallet::password(&args.key.pq_password_file)?,
            )?;
            let classical = wallet::load(
                &args.wallet_keystore,
                &wallet::password(&args.wallet_password_file)?,
            )?;
            let previous = match (&args.previous_keystore, &args.previous_password_file) {
                (Some(path), Some(pass)) => Some(keystore::load(path, &wallet::password(pass)?)?),
                (None, None) => None,
                _ => {
                    return Err(error(
                        "prior PQ key and password file must be supplied together",
                    ))
                }
            };
            let binding = KeyBinding::request(
                registry.identity().clone(),
                wallet::address(&classical),
                args.epoch,
                args.effective_height,
                key.public_key(),
            );
            let signature = wallet::sign_digest(&classical, binding.signing_hash()?);
            let binding = binding.authorize(signature, &key, previous.as_ref())?;
            // Validate a prospective append without writing or replacing any registry state.
            registry.apply(binding.clone(), args.effective_height)?;
            wallet::write_private(&args.out, &serde_json::to_vec_pretty(&binding)?)?;
            Ok(
                json!({"binding":args.out,"signer":binding.signer,"keyEpoch":binding.epoch,"effectiveHeight":binding.effective_height,"certificateOnly":true,"chainActivation":false}),
            )
        }
        Command::ApplyBinding {
            registry,
            binding,
            registered_at,
            out,
        } => {
            let mut registry = load_registry(&registry)?;
            let binding: KeyBinding =
                serde_json::from_slice(&crate::read_bounded(&binding, 32 * 1024)?)?;
            registry.apply(binding, registered_at)?;
            output_registry(&registry, &out)
        }
        Command::Sign { args } => {
            let registry = load_registry(&args.registry)?;
            let purpose: Purpose = args.purpose.into();
            let payload = if args.hex_payload {
                let raw = crate::read_bounded(&args.payload, 2 * MAX_PAYLOAD_BYTES + 16)?;
                qtsos_protocol::decode_hex(std::str::from_utf8(&raw)?.trim(), MAX_PAYLOAD_BYTES)?
            } else {
                crate::read_bounded(&args.payload, MAX_PAYLOAD_BYTES)?
            };
            let (signer, classical) = if purpose == Purpose::Transaction {
                if args.classical_signature.is_some() {
                    return Err(error("transaction signatures must remain embedded in the original raw transaction"));
                }
                (
                    SignedTransaction::decode(&payload, registry.identity().chain_id)?.signer,
                    vec![],
                )
            } else {
                let path = args.classical_signature.as_ref().ok_or_else(|| {
                    error("an existing classical consensus signature is required")
                })?;
                let bytes = crate::read_bounded(path, 256)?;
                let signature =
                    qtsos_protocol::decode_hex(std::str::from_utf8(&bytes)?.trim(), 65)?;
                (recover_address(keccak256(&payload), &signature)?, signature)
            };
            let (epoch, public) = if purpose == Purpose::Transaction {
                qtsos_protocol::auth::transaction_key(&registry, &payload, args.from_height)?
            } else {
                registry
                    .key_at(signer, args.from_height)
                    .map(|(e, p)| (e, p.to_vec()))?
            };
            let secret = keystore::load(
                &args.key.pq_keystore,
                &wallet::password(&args.key.pq_password_file)?,
            )?;
            if secret.public_key() != public {
                return Err(error(
                    "PQ key does not match the bound key at the requested height",
                ));
            }
            let context = AuthenticationContext {
                genesis_hash: registry.identity().genesis_hash,
                chain_id: registry.identity().chain_id,
                protocol_version: 1,
                height: args.from_height,
                round: args.round,
                purpose: purpose.id(),
                signer,
                key_epoch: epoch,
            };
            let envelope = HybridEnvelope::sign(
                context,
                args.valid_until.unwrap_or(args.from_height),
                payload,
                classical,
                &secret,
            )?;
            let verified = if purpose == Purpose::Transaction {
                qtsos_protocol::auth::verify_transaction_witness(
                    &registry,
                    &envelope,
                    args.from_height,
                )?
            } else {
                envelope.verify_at(
                    &registry,
                    HybridPolicy {
                        activation_height: 0,
                        suite_id: ML_DSA_65_SUITE,
                    },
                    args.from_height,
                    purpose,
                    args.round,
                )?
            };
            let bytes = envelope.encode()?;
            wallet::write_private(&args.out, &bytes)?;
            Ok(
                json!({"envelope":args.out,"format":"QTSHA001","bytes":bytes.len(),"authorization":verified,"validUntil":envelope.valid_until,"originalPayloadPreserved":true,"chainEnforced":false,"privateKeyPrinted":false}),
            )
        }
        Command::Verify { args } => {
            let registry = load_registry(&args.registry)?;
            let envelope = read_envelope(&args.envelope)?;
            let purpose: Purpose = args.purpose.into();
            let authorization =
                if purpose == Purpose::Transaction && !registry.genesis_keys().is_empty() {
                    if args.round != 0 || args.at_height < args.activation_height {
                        return Err(error("transaction policy round or activation mismatch"));
                    }
                    qtsos_protocol::auth::verify_transaction_witness(
                        &registry,
                        &envelope,
                        args.at_height,
                    )?
                } else {
                    envelope.verify_at(
                        &registry,
                        HybridPolicy {
                            activation_height: args.activation_height,
                            suite_id: ML_DSA_65_SUITE,
                        },
                        args.at_height,
                        purpose,
                        args.round,
                    )?
                };
            Ok(
                json!({"verified":true,"authorization":authorization,"registryHash":format!("0x{}",hex::encode(registry.digest()?)),"chainEnforced":false,"transactionStateValidated":false,"validatorMembershipValidated":false}),
            )
        }
        Command::Inspect { envelope } => {
            let e = read_envelope(&envelope)?;
            Ok(
                json!({"version":e.version,"suite":e.suite,"context":e.context,"validUntil":e.valid_until,"payloadBytes":e.payload.len(),"payloadHash":keccak256(&e.payload),"classicalSignatureBytes":e.classical_signature.len(),"pqSignatureBytes":e.pq_signature.len(),"pqVerified":false}),
            )
        }
    }
}
