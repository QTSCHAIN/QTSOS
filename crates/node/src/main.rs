use alloy_primitives::Address;
use clap::{Args, Parser, Subcommand};
use qtsos_chain::Chain;
use qtsos_node::{
    archive::Archive,
    error,
    rpc::{BlockSource, RpcSource},
    Result,
};
use qtsos_protocol::{Block, ChainSpec, ConsensusVerifier, Header, QbftVerifier};
#[cfg(feature = "storage-import")]
use qtsos_storage_import::BonsaiDb;
use serde_json::json;
use std::{path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(
    name = "qtsos",
    version,
    about = "QTSOS: Rust EVM client for QTS Chain with ShieldBFT consensus"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Args)]
struct ChainArgs {
    #[arg(long)]
    chain_dir: PathBuf,
    #[arg(long)]
    genesis: PathBuf,
}
impl ChainArgs {
    fn open(&self) -> Result<Chain> {
        Ok(Chain::open(&self.chain_dir, spec(&self.genesis)?)?)
    }
    fn existing(&self) -> Result<Chain> {
        if !self.chain_dir.join("chain.db/CURRENT").is_file() {
            return Err(error("QTSOS database missing; use init or sync first"));
        }
        self.open()
    }
}
#[derive(Args)]
struct WebSocketArgs {
    /// Maximum simultaneous WebSocket connections on the RPC listener.
    #[arg(long, default_value_t = 32)]
    ws_max_connections: usize,
    /// Maximum active subscriptions per WebSocket connection.
    #[arg(long, default_value_t = 64)]
    ws_max_subscriptions: usize,
    /// Maximum active subscriptions across the RPC listener.
    #[arg(long, default_value_t = 1024)]
    ws_max_total_subscriptions: usize,
    /// Maximum queued outbound messages per WebSocket connection.
    #[arg(long, default_value_t = 128)]
    ws_queue_messages: usize,
    /// Outbound byte budget per WebSocket connection, including in-flight writes.
    #[arg(long, default_value_t = 4194304)]
    ws_queue_bytes: usize,
    /// Deadline for queue admission and each socket write.
    #[arg(long, default_value_t = 5)]
    ws_send_timeout_seconds: u64,
}
impl From<WebSocketArgs> for qtsos_node::runtime::WebSocketConfig {
    fn from(args: WebSocketArgs) -> Self {
        Self {
            max_connections: args.ws_max_connections,
            max_subscriptions_per_connection: args.ws_max_subscriptions,
            max_subscriptions: args.ws_max_total_subscriptions,
            outbound_messages: args.ws_queue_messages,
            outbound_bytes: args.ws_queue_bytes,
            send_timeout: Duration::from_secs(args.ws_send_timeout_seconds),
            ..Self::default()
        }
    }
}
#[derive(Args)]
struct FilterArgs {
    /// Maximum active node-scoped polling filters.
    #[arg(long, default_value_t = 1024)]
    rpc_max_filters: usize,
    /// Idle lifetime of a polling filter; successful ID lookup refreshes it.
    #[arg(long, default_value_t = 300)]
    rpc_filter_timeout_seconds: u64,
    /// Maximum retained pool-admission hashes shared by pending filters.
    #[arg(long, default_value_t = 8192)]
    rpc_filter_pending_events: usize,
    /// Maximum encoded result bytes and raw receipt bytes per scanned block.
    #[arg(long, default_value_t = 4194304)]
    rpc_filter_result_bytes: usize,
}
impl From<FilterArgs> for qtsos_node::runtime::FilterConfig {
    fn from(args: FilterArgs) -> Self {
        Self {
            max_filters: args.rpc_max_filters,
            idle_timeout: Duration::from_secs(args.rpc_filter_timeout_seconds),
            pending_events: args.rpc_filter_pending_events,
            max_result_bytes: args.rpc_filter_result_bytes,
        }
    }
}
#[cfg(feature = "storage-import")]
#[derive(Args)]
struct Data {
    #[arg(long)]
    data: PathBuf,
    #[arg(long)]
    database: Option<PathBuf>,
}
#[cfg(feature = "storage-import")]
impl Data {
    fn open(&self) -> Result<BonsaiDb> {
        Ok(BonsaiDb::open(&self.data, self.database.as_deref())?)
    }
}
#[derive(Args)]
struct DoctorArgs {
    #[arg(long)]
    rpc: String,
    #[arg(long)]
    reference_rpc: String,
    #[arg(long)]
    genesis: PathBuf,
    #[arg(long)]
    network_id: u64,
    #[arg(long)]
    validator: Address,
    #[arg(long,value_parser=["warmup","validator"],default_value="warmup")]
    phase: String,
    /// Fixed reference height; defaults to the reference's latest block.
    #[arg(long)]
    checkpoint: Option<u64>,
    /// Validator phase only: require an independent signer and a valid current lease.
    #[arg(long)]
    require_independent_signer: bool,
}
fn doctor(args: DoctorArgs) -> Result<()> {
    use qtsos_protocol::spec::quantity;
    let spec = spec(&args.genesis)?;
    if args.phase == "warmup" && args.require_independent_signer {
        return Err(error(
            "independent signer requirement applies only to validator phase",
        ));
    }
    let chain_id = quantity(&rpc_call(&args.reference_rpc, "eth_chainId", json!([]))?)?;
    let network = rpc_call(&args.reference_rpc, "net_version", json!([]))?;
    let network_id = network
        .as_str()
        .ok_or_else(|| error("invalid reference network ID"))?
        .parse::<u64>()?;
    let genesis = rpc_call(
        &args.reference_rpc,
        "eth_getBlockByNumber",
        json!(["0x0", false]),
    )?;
    if chain_id != qtsos_protocol::U256::from(spec.chain_id)
        || network_id != args.network_id
        || genesis["hash"] != json!(spec.genesis.hash()?)
    {
        print(
            json!({"format":"QTSOS_PREFLIGHT_V1","eligible":false,"reasons":["reference_identity_mismatch"]}),
        )?;
        return Err(error(
            "preflight reference identity differs from the expected chain",
        ));
    }
    let height = if let Some(number) = args.checkpoint {
        number
    } else {
        quantity(&rpc_call(
            &args.reference_rpc,
            "eth_blockNumber",
            json!([]),
        )?)?
        .try_into()
        .map_err(|_| error("reference height exceeds u64"))?
    };
    let block = rpc_call(
        &args.reference_rpc,
        "eth_getBlockByNumber",
        json!([format!("0x{height:x}"), false]),
    )?;
    if quantity(&block["number"])? != qtsos_protocol::U256::from(height) {
        return Err(error("reference checkpoint height mismatch"));
    }
    let request = json!({"chainId":spec.chain_id,"networkId":args.network_id,"genesisHash":spec.genesis.hash()?,"validator":args.validator,
        "phase":args.phase,"rules":qtsos_node::diagnostics::RulesProfile::from(&spec),"requireIndependentSigner":args.require_independent_signer,
        "checkpoint":{"number":height,"hash":block["hash"],"stateRoot":block["stateRoot"]}});
    // Parse our request before sending, including both checkpoint hashes.
    let _: qtsos_node::diagnostics::PreflightRequest = serde_json::from_value(request.clone())?;
    let report = rpc_call(&args.rpc, "qtsos_preflight", json!([request]))?;
    let eligible = report["eligible"] == true;
    print(report)?;
    if eligible {
        Ok(())
    } else {
        Err(error("takeover preflight failed; see JSON reasons"))
    }
}
#[derive(Subcommand)]
enum Command {
    /// Offline hybrid ML-DSA authentication, encrypted PQ keys and authenticated key history.
    Auth {
        #[command(subcommand)]
        command: qtsos_node::auth::Command,
    },
    /// Check local takeover eligibility against a trusted reference; never grants signing authority.
    Doctor {
        #[command(flatten)]
        args: Box<DoctorArgs>,
    },
    /// Manage an independent signer, fencing epochs and rollback-protected backups.
    Signer {
        #[command(subcommand)]
        command: qtsos_node::signer::Command,
    },
    /// Create, import and inspect encrypted local Ethereum V3 keystores.
    Wallet {
        #[command(subcommand)]
        command: WalletCommand,
    },
    /// Sign transactions offline, or explicitly submit a signed transaction.
    Tx {
        #[command(subcommand)]
        command: TxCommand,
    },
    /// Query ShieldBFT validators and manage the running validator's local vote proposals.
    #[command(name = "shieldbft", alias = "qbft")]
    Qbft {
        #[command(subcommand)]
        command: QbftCommand,
    },
    /// Read a header from a static peer without opening local state; does not certify the header.
    PeerHeader {
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        peer: qtsos_node::network::PeerAddress,
        #[arg(long)]
        network_id: Option<u64>,
        #[arg(long)]
        number: u64,
    },
    /// Run native RLPx/eth-68 networking, transaction pool and HTTP/WebSocket JSON-RPC.
    Run {
        #[command(flatten)]
        chain: Box<ChainArgs>,
        #[arg(long, default_value = ".local/qtsos-network")]
        node_dir: PathBuf,
        #[arg(long)]
        network_id: Option<u64>,
        #[arg(long = "peer")]
        peers: Vec<qtsos_node::network::PeerAddress>,
        #[arg(long, default_value = "127.0.0.1:30303")]
        p2p_listen: std::net::SocketAddr,
        #[arg(long, default_value = "127.0.0.1:8545")]
        http_listen: std::net::SocketAddr,
        #[arg(long, default_value_t = 8)]
        max_peers: usize,
        #[arg(long = "http-cors-origin")]
        cors_origins: Vec<String>,
        #[command(flatten)]
        websocket: Box<WebSocketArgs>,
        #[command(flatten)]
        filters: Box<FilterArgs>,
        #[command(flatten)]
        resources: Box<qtsos_node::resources::ResourceLimits>,
        /// Maximum finalized-head age accepted by readiness checks.
        #[arg(long, default_value_t = 30)]
        health_max_head_age_seconds: u64,
        #[arg(long)]
        max_sync_blocks: Option<u64>,
        #[arg(long)]
        run_seconds: Option<u64>,
        /// Retain N post-block states including the head; omitted preserves the stored policy.
        #[arg(long)]
        history_state_window: Option<u64>,
        /// Periodically prune nodes outside the retained state window; retain blocks/receipts.
        #[arg(long)]
        prune_state: bool,
        /// Opt in to active ShieldBFT using an encrypted local V3 keystore.
        #[arg(
            long,
            requires = "validator_password_file",
            conflicts_with = "validator_signer_socket"
        )]
        validator_keystore: Option<PathBuf>,
        #[arg(long, requires = "validator_keystore")]
        validator_password_file: Option<PathBuf>,
        /// Use an independent signer; no validator keystore is loaded by the node.
        #[arg(
            long,
            requires = "validator_signer_credentials",
            conflicts_with = "validator_keystore"
        )]
        validator_signer_socket: Option<PathBuf>,
        #[arg(
            long,
            requires = "validator_signer_socket",
            conflicts_with = "validator_password_file"
        )]
        validator_signer_credentials: Option<PathBuf>,
        /// Enable ShieldBFT vote administration; requires a loopback HTTP listener.
        #[arg(long = "shieldbft-vote-rpc", alias = "qbft-vote-rpc")]
        qbft_vote_rpc: bool,
    },
    /// Initialize QTSOS's own database from the original chain genesis.
    Init {
        #[command(flatten)]
        chain: ChainArgs,
    },
    /// Upgrade a v1 state database to incremental MPT storage, preserving an original checkpoint.
    Migrate {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        backup_dir: PathBuf,
    },
    /// Verify all stored certificates and receipts, and independently rebuild the current state root.
    Audit {
        #[command(flatten)]
        chain: ChainArgs,
    },
    /// Reexecute an entire offline RLP block stream from genesis into a fresh database.
    Replay {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        blocks: PathBuf,
        #[arg(long)]
        expected_head_number: u64,
        #[arg(long)]
        expected_head_hash: alloy_primitives::B256,
        /// Local admission budget, independent of consensus validity.
        #[arg(long, default_value_t = 268435456)]
        max_block_bytes: usize,
        #[arg(long, default_value_t = 68719476736)]
        max_source_bytes: u64,
    },
    /// Remove unreachable historical state trie nodes; retain all blocks/receipts and current assets.
    PruneState {
        #[command(flatten)]
        chain: ChainArgs,
    },
    /// Inspect or configure the persisted state window; requires exclusive database access.
    StateHistory {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        window: Option<u64>,
    },
    /// Inspect the authenticated QTSOS head and current state.
    Status {
        #[command(flatten)]
        chain: ChainArgs,
    },
    /// Read an account from QTSOS's own state.
    Account {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        block: Option<u64>,
        #[arg(long)]
        address: Address,
    },
    /// Read a slot from QTSOS's own state.
    Storage {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        block: Option<u64>,
        #[arg(long)]
        address: Address,
        #[arg(long)]
        slot: String,
    },
    /// Read a block from QTSOS's canonical database.
    Block {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        number: u64,
    },
    /// Read canonical consensus receipt envelopes from QTSOS's database.
    Receipts {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        number: u64,
    },
    /// Verify, execute and atomically commit one raw RLP block.
    ImportBlock {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        file: PathBuf,
    },
    /// Sync raw blocks from a trusted RPC; fully execute into QTSOS state. Not devp2p.
    Sync {
        #[command(flatten)]
        chain: ChainArgs,
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        to: Option<u64>,
        #[arg(long, default_value_t = 1000)]
        max_blocks: u64,
        #[arg(long, default_value_t = 15)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 256)]
        max_response_mib: usize,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value_t = 3000)]
        poll_ms: u64,
    },
    /// Inspect an offline, consistent BONSAI v3 snapshot without migrating it.
    #[cfg(feature = "storage-import")]
    BesuInspect {
        #[command(flatten)]
        source: Data,
    },
    /// Decode a canonical block directly from the original RocksDB.
    #[cfg(feature = "storage-import")]
    BesuBlock {
        #[command(flatten)]
        source: Data,
        #[arg(long)]
        number: u64,
    },
    #[cfg(feature = "storage-import")]
    BesuAccount {
        #[command(flatten)]
        source: Data,
        #[arg(long)]
        address: Address,
    },
    #[cfg(feature = "storage-import")]
    BesuStorage {
        #[command(flatten)]
        source: Data,
        #[arg(long)]
        address: Address,
        #[arg(long)]
        slot: String,
    },
    /// Export the original on-disk receipt RLP (not an eth_getTransactionReceipt response).
    #[cfg(feature = "storage-import")]
    BesuReceiptsRaw {
        #[command(flatten)]
        source: Data,
        #[arg(long)]
        number: u64,
    },
    /// Execute a London EVM call at the snapshot state without committing changes.
    #[cfg(feature = "storage-import")]
    BesuCall {
        #[command(flatten)]
        source: Data,
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        to: Address,
        #[arg(long, default_value = "0x0000000000000000000000000000000000000000")]
        from: Address,
        #[arg(long, default_value = "0x")]
        input: String,
        #[arg(long, default_value_t = 30_000_000)]
        gas: u64,
    },
    /// Verify local canonical headers/certificates and, optionally, transaction roots.
    #[cfg(feature = "storage-import")]
    BesuVerifyData {
        #[command(flatten)]
        source: Data,
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        to: Option<u64>,
        #[arg(long)]
        bodies: bool,
    },
    /// Download raw blocks via trusted RPC, verify ShieldBFT/tx roots, archive separately. NOT devp2p or EVM state sync.
    SyncRpc {
        #[arg(long)]
        genesis: PathBuf,
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        data: Option<PathBuf>,
        #[arg(long)]
        database: Option<PathBuf>,
        #[arg(long)]
        to: Option<u64>,
        #[arg(long, default_value_t = 1000)]
        max_blocks: u64,
        #[arg(long, default_value_t = 15)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 256)]
        max_response_mib: usize,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value_t = 3000)]
        poll_ms: u64,
    },
    /// Describe implemented and reserved capabilities. This command never enables an unimplemented engine.
    Capabilities,
}

#[derive(Args)]
struct WalletArgs {
    #[arg(long)]
    keystore: PathBuf,
    #[arg(long)]
    password_file: PathBuf,
}
#[derive(Subcommand)]
enum WalletCommand {
    New {
        #[command(flatten)]
        wallet: WalletArgs,
    },
    Import {
        #[command(flatten)]
        wallet: WalletArgs,
        #[arg(long)]
        private_key_file: PathBuf,
    },
    Address {
        #[command(flatten)]
        wallet: WalletArgs,
    },
}
#[derive(Subcommand)]
enum TxCommand {
    Sign {
        #[command(flatten)]
        wallet: WalletArgs,
        #[arg(long)]
        transaction: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    Send {
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        file: PathBuf,
    },
}
#[derive(Clone, clap::ValueEnum)]
enum VoteAction {
    Add,
    Remove,
}
#[derive(Subcommand)]
enum QbftCommand {
    Validators {
        #[arg(long)]
        rpc: String,
        #[arg(long, default_value = "latest")]
        block: String,
    },
    Vote {
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        address: Address,
        #[arg(long)]
        action: VoteAction,
    },
    DiscardVote {
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        address: Address,
    },
    PendingVotes {
        #[arg(long)]
        rpc: String,
    },
}

fn rpc_call(url: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
    use std::io::Read;
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .map_err(|_| error("RPC transport error"))?;
    if !response.status().is_success() {
        return Err(error(format!("RPC HTTP status {}", response.status())));
    }
    let mut body = Vec::new();
    response.take(2 * 1024 * 1024 + 1).read_to_end(&mut body)?;
    if body.len() > 2 * 1024 * 1024 {
        return Err(error("RPC response exceeds 2 MiB"));
    }
    let result: serde_json::Value = serde_json::from_slice(&body)?;
    if result["id"] != 1 || result["jsonrpc"] != "2.0" {
        return Err(error("RPC response identity mismatch"));
    }
    if let Some(error_value) = result.get("error") {
        return Err(error(format!("RPC rejected request: {error_value}")));
    }
    result
        .get("result")
        .cloned()
        .ok_or_else(|| error("RPC result missing"))
}

fn spec(path: &std::path::Path) -> Result<ChainSpec> {
    Ok(ChainSpec::from_json(&qtsos_node::read_bounded(
        path,
        16 * 1024 * 1024,
    )?)?)
}
fn print(value: impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}
fn snapshot_start(
    chain: &ChainSpec,
    data: Option<PathBuf>,
    database: Option<PathBuf>,
) -> Result<(QbftVerifier, Header, Vec<PathBuf>)> {
    if let Some(data) = data {
        #[cfg(feature = "storage-import")]
        {
            let db = BonsaiDb::open(&data, database.as_deref())?;
            let protected = vec![db.data_dir.clone(), db.database_dir.clone()];
            let (verifier, head) = bootstrap(&db, chain.clone(), db.world_header()?.number, false)?;
            return Ok((verifier, head, protected));
        }
        #[cfg(not(feature = "storage-import"))]
        {
            let _ = (data, database);
            return Err(error(
                "optional BONSAI import tools require building with --features storage-import",
            ));
        }
    }
    if database.is_some() {
        return Err(error("--database requires --data"));
    }
    Ok((
        QbftVerifier::new(chain.clone())?,
        chain.genesis.clone(),
        Vec::new(),
    ))
}
#[cfg(feature = "storage-import")]
fn bootstrap(
    db: &BonsaiDb,
    spec: ChainSpec,
    to: u64,
    bodies: bool,
) -> Result<(QbftVerifier, Header)> {
    let actual = db.header(0)?;
    if actual.hash()? != spec.genesis.hash()? {
        return Err(error("snapshot genesis hash does not match supplied genesis file; do not repair/rewrite the original genesis"));
    }
    let mut verifier = QbftVerifier::new(spec)?;
    let mut parent = actual;
    if bodies {
        db.block(0)?.verify_body()?;
    }
    for n in 1..=to {
        if bodies {
            let block = db.block(n)?;
            verifier.verify_next(&parent, &block)?;
            parent = block.header;
        } else {
            let h = db.header(n)?;
            verifier.verify_header(&parent, &h)?;
            parent = h;
        }
    }
    Ok((verifier, parent))
}
fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Auth { command } => print(qtsos_node::auth::run(command)?),
        Command::Wallet { command } => {
            use qtsos_node::wallet;
            match command {
                WalletCommand::New { wallet: args } => print(wallet::create(
                    &args.keystore,
                    &wallet::password(&args.password_file)?,
                    None,
                )?),
                WalletCommand::Import {
                    wallet: args,
                    private_key_file,
                } => print(wallet::create(
                    &args.keystore,
                    &wallet::password(&args.password_file)?,
                    Some(wallet::raw_key(&private_key_file)?),
                )?),
                WalletCommand::Address { wallet: args } => {
                    let key =
                        wallet::load(&args.keystore, &wallet::password(&args.password_file)?)?;
                    print(json!({"address":wallet::address(&key),"privateKeyPrinted":false}))
                }
            }
        }
        Command::Tx { command } => {
            use qtsos_node::wallet;
            match command {
                TxCommand::Sign {
                    wallet: args,
                    transaction,
                    out,
                } => {
                    let key =
                        wallet::load(&args.keystore, &wallet::password(&args.password_file)?)?;
                    let tx = serde_json::from_slice(&qtsos_node::read_bounded(
                        &transaction,
                        qtsos_node::resources::RPC_REQUEST_MAX,
                    )?)?;
                    let signed = wallet::sign_transaction(&tx, &key)?;
                    if let Some(out) = out {
                        wallet::write_private(&out, &serde_json::to_vec_pretty(&signed)?)?;
                    }
                    print(signed)
                }
                TxCommand::Send { rpc, file } => {
                    let text = String::from_utf8(qtsos_node::read_bounded(
                        &file,
                        qtsos_node::resources::RPC_REQUEST_MAX,
                    )?)?;
                    let raw = if text.trim_start().starts_with('{') {
                        let v: serde_json::Value = serde_json::from_str(&text)?;
                        v["raw"]
                            .as_str()
                            .ok_or_else(|| error("signed transaction JSON requires raw"))?
                            .to_owned()
                    } else {
                        text.trim().to_owned()
                    };
                    let chain = rpc_call(&rpc, "eth_chainId", json!([]))?;
                    let chain: u64 = qtsos_protocol::spec::quantity(&chain)?
                        .try_into()
                        .map_err(|_| error("RPC chain ID exceeds u64"))?;
                    let bytes = qtsos_protocol::decode_hex(&raw, 8 * 1024 * 1024)?;
                    let tx = qtsos_protocol::transaction::SignedTransaction::decode(&bytes, chain)?;
                    let sent = rpc_call(&rpc, "eth_sendRawTransaction", json!([raw]))?;
                    if sent != json!(tx.hash) {
                        return Err(error("RPC returned a different transaction hash"));
                    }
                    print(json!({"hash":tx.hash,"submitted":true,"confirmed":false}))
                }
            }
        }
        Command::Qbft { command } => {
            let (rpc, method, params) = match command {
                QbftCommand::Validators { rpc, block } => {
                    (rpc, "qbft_getValidatorsByBlockNumber", json!([block]))
                }
                QbftCommand::Vote {
                    rpc,
                    address,
                    action,
                } => (
                    rpc,
                    "qbft_proposeValidatorVote",
                    json!([address, matches!(action, VoteAction::Add)]),
                ),
                QbftCommand::DiscardVote { rpc, address } => {
                    (rpc, "qbft_discardValidatorVote", json!([address]))
                }
                QbftCommand::PendingVotes { rpc } => (rpc, "qbft_getPendingVotes", json!([])),
            };
            print(rpc_call(&rpc, method, params)?)
        }
        Command::PeerHeader {
            genesis,
            peer,
            network_id,
            number,
        } => {
            let chain = spec(&genesis)?;
            let network_id = network_id.unwrap_or(chain.chain_id);
            let header = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(qtsos_node::network::probe_header(
                    chain, peer, network_id, number,
                ))?;
            print(
                json!({"header":header.summary()?,"scope":"peer header observation only; consensus/execution not verified"}),
            )
        }
        Command::Signer { command } => print(qtsos_node::signer::execute(command)?),
        Command::Doctor { args } => doctor(*args),
        Command::Run {
            chain,
            node_dir,
            network_id,
            peers,
            p2p_listen,
            http_listen,
            max_peers,
            cors_origins,
            websocket,
            filters,
            health_max_head_age_seconds,
            resources,
            max_sync_blocks,
            run_seconds,
            prune_state,
            history_state_window,
            validator_keystore,
            validator_password_file,
            validator_signer_socket,
            validator_signer_credentials,
            qbft_vote_rpc,
        } => {
            if run_seconds == Some(0) {
                return Err(error("run seconds must be nonzero"));
            }
            let spec = spec(&chain.genesis)?;
            if qbft_vote_rpc && validator_keystore.is_none() && validator_signer_socket.is_none() {
                return Err(error("vote administration requires validator signing"));
            }
            let mut config = qtsos_node::runtime::RuntimeConfig::new(
                node_dir,
                chain.chain_dir,
                network_id.unwrap_or(spec.chain_id),
            );
            config.peers = peers;
            config.p2p_listen = p2p_listen;
            config.http_listen = http_listen;
            config.max_peers = max_peers;
            config.cors_origins = cors_origins;
            config.websocket = (*websocket).into();
            config.filters = (*filters).into();
            config.pool.max_bytes = resources.pool_bytes;
            config.resources = *resources;
            config.health.max_head_age_seconds = health_max_head_age_seconds;
            config.max_sync_blocks = max_sync_blocks;
            config.prune_interval_blocks = prune_state.then_some(100_000);
            config.history_state_window = history_state_window;
            if let Some(socket) = validator_signer_socket {
                config.remote_validator = Some(qtsos_node::consensus::RemoteValidatorConfig {
                    socket,
                    credentials: validator_signer_credentials
                        .ok_or_else(|| error("independent signer credentials required"))?,
                    vote_rpc: qbft_vote_rpc,
                });
            }
            if let Some(keystore) = validator_keystore {
                config.validator = Some(qtsos_node::consensus::ValidatorConfig {
                    keystore,
                    password_file: validator_password_file
                        .ok_or_else(|| error("validator password file required"))?,
                    vote_rpc: qbft_vote_rpc,
                });
            }
            tokio::runtime::Builder::new_multi_thread().worker_threads(4).max_blocking_threads(16).enable_all().build()?.block_on(async move{
                let node=qtsos_node::runtime::RunningNode::start(config,spec).await?;
                print(json!({"client":"QTSOS","version":env!("CARGO_PKG_VERSION"),"p2p":node.p2p_addr,"http":node.http_addr,"websocket":format!("ws://{}/",node.http_addr),
                    "enode":node.enode,"validator_signing":node.validator_signing()?,"transport":"native_rlpx_eth68"}))?;
                tokio::select! {result=shutdown_signal(run_seconds)=>result?,_=node.stopped()=>{}}
                node.shutdown().await
            })
        }
        Command::Migrate { chain, backup_dir } => {
            Chain::migrate(&chain.chain_dir, spec(&chain.genesis)?, &backup_dir)?;
            print(
                json!({"migrated":true,"schema_version":2,"backup_dir":backup_dir,"chain":chain.existing()?.info()?}),
            )
        }
        Command::Audit { chain } => print(chain.existing()?.audit()?),
        Command::Replay {
            chain,
            blocks,
            expected_head_number,
            expected_head_hash,
            max_block_bytes,
            max_source_bytes,
        } => print(qtsos_node::replay::replay(
            spec(&chain.genesis)?,
            &blocks,
            &chain.chain_dir,
            expected_head_number,
            expected_head_hash,
            qtsos_node::replay::ReplayLimits {
                max_block_bytes,
                max_source_bytes,
            },
        )?),
        Command::PruneState { chain } => print(chain.existing()?.prune_state()?),
        Command::Init { chain } => print(chain.open()?.info()?),
        Command::Status { chain } => print(chain.existing()?.info()?),
        Command::StateHistory { chain, window } => {
            let mut chain = chain.existing()?;
            if let Some(window) = window {
                chain.configure_state_history(window)?;
            }
            print(chain.state_history())
        }
        Command::Account {
            chain,
            address,
            block,
        } => {
            let chain = chain.existing()?;
            let state = chain.state_at(block.unwrap_or(chain.head().number))?;
            let account = state.account(address)?.map(|account| json!({"nonce":account.nonce,"balance":account.balance,
                "code":format!("0x{}",hex::encode(&account.code)),"storage_slots":account.storage.len()}));
            print(json!({"at":state.header().summary()?,"address":address,"account":account}))
        }
        Command::Storage {
            block,
            chain,
            address,
            slot,
        } => {
            let chain = chain.existing()?;
            let state = chain.state_at(block.unwrap_or(chain.head().number))?;
            let slot = qtsos_protocol::spec::quantity(&json!(slot))?;
            print(
                json!({"at":state.header().summary()?,"address":address,"slot":slot,"value":state.storage(address,slot)?}),
            )
        }
        Command::Block { chain, number } => {
            let block = chain.existing()?.block(number)?;
            print(
                json!({"header":block.header.summary()?,"transactions":block.transactions.len(),"raw":format!("0x{}",hex::encode(block.raw)),"execution_verified":true}),
            )
        }
        Command::Receipts { chain, number } => {
            let receipts = chain.existing()?.receipts(number)?;
            print(
                json!({"number":number,"encoding":"canonical_consensus_receipt_envelopes",
                "receipts":receipts.iter().map(|raw|format!("0x{}",hex::encode(raw))).collect::<Vec<_>>()}),
            )
        }
        Command::ImportBlock { chain, file } => {
            let block = Block::decode(&qtsos_node::read_bounded(&file, 256 * 1024 * 1024)?)?;
            print(chain.existing()?.import(&block)?)
        }
        Command::Sync {
            chain,
            rpc,
            to,
            max_blocks,
            timeout_secs,
            max_response_mib,
            follow,
            poll_ms,
        } => {
            if max_blocks == 0 || timeout_secs == 0 || poll_ms < 100 {
                return Err(error("invalid sync resource limits"));
            }
            let cap = max_response_mib
                .checked_mul(1024 * 1024)
                .ok_or_else(|| error("response limit overflow"))?;
            let mut source = RpcSource::new(&rpc, Duration::from_secs(timeout_secs), cap)?;
            let mut local =
                qtsos_node::sync::connect(&mut source, &chain.chain_dir, spec(&chain.genesis)?)?;
            let mut total = 0;
            loop {
                let report = qtsos_node::sync::advance(
                    &mut source,
                    &mut local,
                    to,
                    max_blocks - total,
                    print,
                )?;
                total += report.downloaded;
                print(&report)?;
                if !follow || total >= max_blocks || to.is_some_and(|n| local.head().number >= n) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
            }
            print(
                json!({"client":"QTSOS","downloaded":total,"tip":local.head().summary()?,"execution_verified":true,"validator_signing":false}),
            )
        }
        #[cfg(feature = "storage-import")]
        Command::BesuInspect { source } => print(source.open()?.inspect()?),
        #[cfg(feature = "storage-import")]
        Command::BesuBlock { source, number } => {
            let block = source.open()?.block(number)?;
            block.verify_body()?;
            print(
                json!({"header":block.header.summary()?,"transactions":block.transactions.len(),"body_validation":"transaction_root_and_empty_ommers","execution_verified":false}),
            )
        }
        #[cfg(feature = "storage-import")]
        Command::BesuAccount { source, address } => {
            let db = source.open()?;
            let account = db.account(address)?;
            let code = account
                .as_ref()
                .map(|a| db.code(address, a.code_hash))
                .transpose()?;
            print(
                json!({"at":db.world_block_hash,"address":address,"account":account,"code":code.map(|b|format!("0x{}",hex::encode(b)))}),
            )
        }
        #[cfg(feature = "storage-import")]
        Command::BesuStorage {
            source,
            address,
            slot,
        } => {
            let db = source.open()?;
            let slot = qtsos_protocol::spec::quantity(&json!(slot))?;
            print(
                json!({"at":db.world_block_hash,"address":address,"slot":slot,"value":db.storage(address,slot)?}),
            )
        }
        #[cfg(feature = "storage-import")]
        Command::BesuReceiptsRaw { source, number } => {
            let raw = source.open()?.receipts_raw(number)?;
            print(
                json!({"block_number":number,"encoding":"besu_on_disk_receipts","raw":format!("0x{}",hex::encode(raw))}),
            )
        }
        #[cfg(feature = "storage-import")]
        Command::BesuCall {
            source,
            genesis,
            to,
            from,
            input,
            gas,
        } => print(qtsos_storage_import::execution::call(
            &source.open()?,
            &spec(&genesis)?,
            from,
            to,
            qtsos_protocol::decode_hex(&input, 16 * 1024 * 1024)?,
            gas,
        )?),
        #[cfg(feature = "storage-import")]
        Command::BesuVerifyData {
            source,
            genesis,
            to,
            bodies,
        } => {
            let db = source.open()?;
            let last = to.unwrap_or(db.world_header()?.number);
            let (v, h) = bootstrap(&db, spec(&genesis)?, last, bodies)?;
            print(
                json!({"client":"QTSOS","consensus":qtsos_protocol::CONSENSUS_NAME,"implementation":qtsos_node::CONSENSUS_IMPLEMENTATION,"protocol_profile":v.engine_id(),"through":h.summary()?,"validators":v.snapshot.validators,"transaction_roots_verified":bodies,"execution_verified":false}),
            )
        }
        Command::SyncRpc {
            genesis,
            rpc,
            archive,
            data,
            database,
            to,
            max_blocks,
            timeout_secs,
            max_response_mib,
            follow,
            poll_ms,
        } => {
            if max_blocks == 0 || poll_ms < 100 || timeout_secs == 0 {
                return Err(error("invalid sync resource limits"));
            }
            let chain = spec(&genesis)?;
            let (mut verifier, base, protected) = snapshot_start(&chain, data, database)?;
            let max_response = max_response_mib
                .checked_mul(1024 * 1024)
                .ok_or_else(|| error("response limit overflow"))?;
            let mut source = RpcSource::new(&rpc, Duration::from_secs(timeout_secs), max_response)?;
            if source.chain_id()? != chain.chain_id {
                return Err(error("RPC chain ID does not match chain specification"));
            }
            let remote_genesis = Block::decode(&source.raw_block(0)?)?;
            remote_genesis.verify_body()?;
            if remote_genesis.header.hash()? != chain.genesis.hash()? {
                return Err(error(
                    "RPC genesis hash does not match independently derived genesis",
                ));
            }
            let archive = Archive::open(
                &archive,
                &protected,
                &base,
                chain.genesis.hash()?,
                chain.chain_id,
            )?;
            let mut parent = archive.replay(&mut verifier, base)?;
            archive.checkpoint(&verifier, &parent)?;
            let mut downloaded = 0;
            loop {
                let latest = source.latest()?;
                let target = to.unwrap_or(latest).min(latest);
                while parent.number < target && downloaded < max_blocks {
                    let next = parent
                        .number
                        .checked_add(1)
                        .ok_or_else(|| error("height overflow"))?;
                    let block = Block::decode(&source.raw_block(next)?)?;
                    let report = verifier.verify_next(&parent, &block)?;
                    archive.append(&block)?;
                    archive.checkpoint(&verifier, &block.header)?;
                    print(&report)?;
                    parent = block.header;
                    downloaded += 1;
                }
                if !follow || downloaded >= max_blocks || to.is_some_and(|n| parent.number >= n) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
            }
            print(
                json!({"client":"QTSOS","transport":"json_rpc_raw_block_bootstrap","tip":parent.summary()?,"downloaded":downloaded,"execution_verified":false,"validator_signing":false}),
            )
        }
        Command::Capabilities => print(
            json!({"client":"QTSOS","version":env!("CARGO_PKG_VERSION"),"consensus":qtsos_protocol::CONSENSUS_NAME,"consensus_implementation":qtsos_node::CONSENSUS_IMPLEMENTATION,"storage":{"primary":"QTSOS_CHAIN v2","historical_state_format":"QTSOS_CHAIN v3 (opt-in)","history_window_default":1,"history_window_max":qtsos_chain::MAX_HISTORY_WINDOW,"history_window_persistent":true,"archive_state":false,"bonsai_import_tools":cfg!(feature="storage-import")},"transports":{"rpc_execute_sync":true,"rpc_raw_block_bootstrap":true,"devp2p":true,"rlpx_eth68":true,"static_enode_peers":true,"udp_discovery":false},"signer":{"hybrid_consensus":true,"hybrid_signatures_persisted_before_release":true,"independent_process":true,"transport":"unix_domain_socket","fencing":"single_authority_epochs","rollback_protection":"separately_retained_anchor","hardware_monotonic_counter":false,"distributed_ha":false},"rpc_compatibility":{"full_ethereum_rpc":false,"matrix_method":"qtsos_rpcCapabilities","state_overrides":false,"historical_state_queries":true,"account_storage_proofs":true,"proof_storage_keys_max":qtsos_chain::MAX_PROOF_STORAGE_KEYS,"proof_raw_bytes_max":qtsos_chain::MAX_PROOF_BYTES,"block_receipts":true,"block_index_transactions":true,"access_list_generation":true,"access_list_limits":{"maxAccounts":qtsos_chain::MAX_ACCESS_LIST_ACCOUNTS,"maxStorageKeys":qtsos_chain::MAX_ACCESS_LIST_STORAGE_KEYS,"maxIterations":qtsos_chain::MAX_ACCESS_LIST_ITERATIONS,"maxGas":qtsos_chain::MAX_ACCESS_LIST_GAS,"maxInputBytes":qtsos_chain::MAX_ACCESS_LIST_INPUT_BYTES},"polling_filters":true,"polling_filter_defaults":qtsos_node::runtime::FilterConfig::default().limits()},"services":{"takeover_preflight":true,"doctor_cli":true,"health_checks":true,"prometheus_metrics":true,"websocket_json_rpc":true,"websocket_subscriptions":["newHeads","logs","newPendingTransactions"],"http_json_rpc":true,"transaction_pool":true,"transaction_gossip":true,"wallet_cli":true,"offline_transaction_signing":true,"qbft_vote_rpc":true},"validation":{"parent_link":true,"qbft_commit_certificates":true,"validator_votes_and_epochs":true,"transaction_root":true,"transaction_authorization":true,"block_gas_used":true,"logs_bloom":true,"receipts_root":true,"full_block_execution_state_root":true},"execution":"REVM London legacy/type-1/type-2 execute-then-commit; ShieldBFT zero block reward; empty ommers","database":{"atomic_block_state_receipts_validator_commit":true,"sync_wal":true,"incremental_mpt":true,"on_demand_state_reads":true,"fast_checkpoint_restart":true},"reserved_interfaces":["ConsensusVerifier","AuthenticationPolicy"],"post_quantum_implemented":false,"post_quantum":qtsos_node::auth::capabilities(),"validator_signing":true,"validator_mode_default":false,"production_validator_replacement_verified":false,"ai_security_claim":false}),
        ),
    }
}
async fn shutdown_signal(seconds: Option<u64>) -> Result<()> {
    let timer = async {
        if let Some(seconds) = seconds {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {result=tokio::signal::ctrl_c()=>result?,_=terminate.recv()=>{},_=timer=>{}}
    }
    #[cfg(not(unix))]
    {
        tokio::select! {result=tokio::signal::ctrl_c()=>result?,_=timer=>{}}
    }
    Ok(())
}
fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("QTSOS: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod branding_tests {
    use super::*;

    #[test]
    fn shieldbft_and_legacy_commands_select_the_same_validator_query() {
        for name in ["shieldbft", "qbft"] {
            let cli =
                Cli::try_parse_from(["qtsos", name, "validators", "--rpc", "http://127.0.0.1:1"])
                    .unwrap();
            assert!(matches!(cli.command, Command::Qbft {
                command: QbftCommand::Validators { ref rpc, ref block }
            } if rpc == "http://127.0.0.1:1" && block == "latest"));
        }
    }

    #[test]
    fn shieldbft_and_legacy_vote_flags_enable_the_same_runtime_option() {
        for flag in ["--shieldbft-vote-rpc", "--qbft-vote-rpc"] {
            let cli = Cli::try_parse_from([
                "qtsos",
                "run",
                "--genesis",
                "unused-genesis.json",
                "--chain-dir",
                "unused-chain",
                "--validator-keystore",
                "unused-wallet.json",
                "--validator-password-file",
                "unused-password",
                flag,
            ])
            .unwrap();
            assert!(matches!(
                cli.command,
                Command::Run {
                    qbft_vote_rpc: true,
                    ..
                }
            ));
        }
    }
}
