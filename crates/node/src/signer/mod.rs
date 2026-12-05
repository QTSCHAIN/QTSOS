//! Process-isolated QBFT signing authority with durable fencing and an independent rollback anchor.
mod hybrid;
mod store;
mod transport;
mod validation;
use crate::{consensus::journal::State, error, wallet, Result};
use clap::{Args, Subcommand};
use qtsos_protocol::{keccak256, ChainSpec, ValidatorSnapshot, B256};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
pub use transport::Client;
const MAX_STATE: usize = crate::resources::SIGNING_STATE_MAX;
const MAX_IPC: usize = MAX_STATE + 2 * crate::consensus::codec::MAX_MESSAGE + 1024 * 1024;

impl qtsos_rlpx::StaticSecret for Client {
    fn public_key(&self) -> secp256k1::PublicKey {
        self.transport_public_key()
    }
    fn ecdh_x(&self, point: &secp256k1::PublicKey) -> std::io::Result<B256> {
        self.ecdh(point).map_err(std::io::Error::other)
    }
}

#[derive(Args, Clone)]
pub struct Paths {
    #[arg(long)]
    pub signer_dir: PathBuf,
    #[arg(long)]
    pub anchor_dir: PathBuf,
    #[arg(long)]
    pub genesis: PathBuf,
}
#[derive(Args)]
pub struct PqKeyArgs {
    #[arg(long, requires = "pq_password_file")]
    pub pq_keystore: Option<PathBuf>,
    #[arg(long, requires = "pq_keystore")]
    pub pq_password_file: Option<PathBuf>,
}
#[derive(Subcommand)]
pub enum Command {
    /// Initialize a NEW authority and a separately retained rollback anchor.
    Init {
        #[command(flatten)]
        paths: Paths,
        #[arg(long)]
        keystore: PathBuf,
        #[arg(long)]
        password_file: PathBuf,
        #[command(flatten)]
        pq: PqKeyArgs,
        #[arg(long)]
        admin_token_out: PathBuf,
    },
    /// Serve a private Unix-domain socket. The validator key stays in this process.
    Serve {
        #[command(flatten)]
        paths: Paths,
        #[arg(long)]
        keystore: PathBuf,
        #[arg(long)]
        password_file: PathBuf,
        #[command(flatten)]
        pq: PqKeyArgs,
    },
    /// Inspect the authority's durable epoch and high-water mark.
    Status {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        admin_token_file: PathBuf,
    },
    /// Fence the previous instance and grant a NEW epoch to one named instance.
    Handover {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        admin_token_file: PathBuf,
        #[arg(long)]
        expected_epoch: u64,
        #[arg(long)]
        instance_id: String,
        #[arg(long)]
        credentials_out: PathBuf,
    },
    /// Export a consistent signature/progress backup. Keys and plaintext credentials are excluded.
    Backup {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        admin_token_file: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Offline restore; an older backup can never replace the retained anchor.
    Restore {
        #[command(flatten)]
        paths: Paths,
        #[arg(long)]
        backup: PathBuf,
    },
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Identity {
    genesis: B256,
    chain_id: u64,
    profile: B256,
    public_key: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Owner {
    instance: String,
    epoch: u64,
    token_hash: B256,
    session_hash: Option<B256>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct AuthorityState {
    format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hybrid_registry: Option<String>,
    authority: B256,
    identity: Identity,
    revision: u64,
    admin_hash: B256,
    epoch: u64,
    owner: Option<Owner>,
    head: String,
    validators: ValidatorSnapshot,
    journal: State,
    approved: Option<(u32, B256)>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    format: String,
    authority: B256,
    identity: Identity,
    instance: String,
    epoch: u64,
    token: String,
}
fn identity(spec: &ChainSpec, public_key: String) -> Result<Identity> {
    Ok(Identity {
        genesis: spec.genesis.hash()?,
        chain_id: spec.chain_id,
        public_key,
        profile: keccak256(serde_json::to_vec(&json!([
            spec.block_period,
            spec.request_timeout,
            spec.epoch_length,
            spec.contract_size_limit,
            spec.mining_beneficiary
        ]))?),
    })
}
fn random() -> B256 {
    B256::random()
}
fn spec(paths: &Paths) -> Result<ChainSpec> {
    Ok(ChainSpec::from_json(&crate::read_bounded(
        &paths.genesis,
        16 * 1024 * 1024,
    )?)?)
}
fn status(state: &AuthorityState) -> Value {
    json!({"format":state.format,"authority":state.authority,"address":state.journal.signer,
        "epoch":state.epoch,"revision":state.revision,"instance":state.owner.as_ref().map(|o|&o.instance),
        "sessionAttached":state.owner.as_ref().is_some_and(|o|o.session_hash.is_some()),
        "height":state.journal.height,"round":state.journal.round,"preparedRound":state.journal.prepared.as_ref().map(|p|p.round),
        "chainId":state.identity.chain_id,"genesisHash":state.identity.genesis,"privateKeyExported":false,"hybridConsensus":state.hybrid_registry.is_some(),"pqKeyEpoch":hybrid::public_epoch(state)})
}
pub fn execute(command: Command) -> Result<Value> {
    match command {
        Command::Init {
            paths,
            keystore,
            password_file,
            pq,
            admin_token_out,
        } => {
            let spec = spec(&paths)?;
            let key = wallet::load(&keystore, &wallet::password(&password_file)?)?;
            for p in [&paths.signer_dir, &paths.anchor_dir] {
                if p.exists() && std::fs::read_dir(p)?.next().is_some() {
                    return Err(error("refusing to initialize an existing authority"));
                }
            }
            let token = hex::encode(random());
            let state = AuthorityState {
                format: if hybrid::enabled(&spec) {
                    "QTSOS_SIGNER_V2"
                } else {
                    "QTSOS_SIGNER_V1"
                }
                .into(),
                hybrid_registry: hybrid::initial_registry(&spec)?,
                authority: random(),
                identity: identity(
                    &spec,
                    hex::encode(
                        key.public_key(secp256k1::SECP256K1)
                            .serialize_uncompressed(),
                    ),
                )?,
                revision: 0,
                admin_hash: keccak256(token.as_bytes()),
                epoch: 0,
                owner: None,
                head: hex::encode(&spec.genesis.raw),
                validators: ValidatorSnapshot::genesis(&spec.genesis)?,
                approved: None,
                journal: State {
                    format: if hybrid::enabled(&spec) {
                        "QTSOS_SHIELDBFT_HYBRID_SIGNER_V1"
                    } else {
                        "QTSOS_QBFT_SIGNER_V1"
                    }
                    .into(),
                    genesis: spec.genesis.hash()?,
                    chain_id: spec.chain_id,
                    signer: wallet::address(&key),
                    height: 1,
                    parent: spec.genesis.hash()?,
                    round: 0,
                    prepared: None,
                    records: Default::default(),
                    votes: Default::default(),
                },
            };
            let pq_key = hybrid::load_key(&spec, &pq)?;
            hybrid::check_key(&state, &spec, pq_key.as_ref())?;
            wallet::write_private(&admin_token_out, token.as_bytes())?;
            let store = store::Store::create(&paths, state)?;
            Ok(status(&store.state))
        }
        Command::Serve {
            paths,
            keystore,
            password_file,
            pq,
        } => transport::serve_command(paths, keystore, password_file, pq),
        Command::Status {
            socket,
            admin_token_file,
        } => transport::admin(&socket, &admin_token_file, json!({"op":"status"})),
        Command::Handover {
            socket,
            admin_token_file,
            expected_epoch,
            instance_id,
            credentials_out,
        } => {
            if credentials_out.exists() {
                return Err(error("credentials output already exists"));
            }
            let lease = transport::admin(
                &socket,
                &admin_token_file,
                json!({"op":"handover","expectedEpoch":expected_epoch,"instance":instance_id}),
            )?;
            wallet::write_private(&credentials_out, &serde_json::to_vec_pretty(&lease)?)?;
            Ok(
                json!({"epoch":lease["epoch"],"instance":lease["instance"],"credentials":credentials_out,"previousInstanceFenced":true}),
            )
        }
        Command::Backup {
            socket,
            admin_token_file,
            out,
        } => {
            if out.exists() {
                return Err(error("backup output already exists"));
            }
            let backup = transport::admin(&socket, &admin_token_file, json!({"op":"backup"}))?;
            wallet::write_private(&out, &serde_json::to_vec(&backup)?)?;
            Ok(json!({"backup":out,"revision":backup["state"]["revision"],"keysIncluded":false}))
        }
        Command::Restore { paths, backup } => {
            let mut store = store::Store::open(&paths, &spec(&paths)?)?;
            store.restore(&backup)?;
            Ok(json!({"restored":true,"status":status(&store.state),"anchorRewound":false}))
        }
    }
}
