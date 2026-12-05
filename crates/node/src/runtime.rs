pub use crate::server::{filters::FilterConfig, websocket::WebSocketConfig};
use crate::{
    error,
    network::PeerAddress,
    pool::{PoolConfig, TransactionPool},
    service::{blocking, Node, NodeState},
    Result,
};
use qtsos_chain::Chain;
use qtsos_protocol::ChainSpec;
use secp256k1::SecretKey;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};

pub struct RuntimeConfig {
    pub validator: Option<crate::consensus::ValidatorConfig>,
    pub remote_validator: Option<crate::consensus::RemoteValidatorConfig>,
    pub node_dir: PathBuf,
    pub chain_dir: PathBuf,
    pub network_id: u64,
    pub p2p_listen: SocketAddr,
    pub http_listen: SocketAddr,
    pub peers: Vec<PeerAddress>,
    pub max_peers: usize,
    pub cors_origins: Vec<String>,
    pub websocket: WebSocketConfig,
    pub filters: FilterConfig,
    pub health: crate::diagnostics::HealthConfig,
    pub pool: PoolConfig,
    pub resources: crate::resources::ResourceLimits,
    pub max_sync_blocks: Option<u64>,
    pub prune_interval_blocks: Option<u64>,
    /// None preserves the persisted history policy; new databases default to one state.
    pub history_state_window: Option<u64>,
}
impl RuntimeConfig {
    pub fn new(node_dir: PathBuf, chain_dir: PathBuf, network_id: u64) -> Self {
        Self {
            validator: None,
            remote_validator: None,
            node_dir,
            chain_dir,
            network_id,
            p2p_listen: SocketAddr::from(([127, 0, 0, 1], 30303)),
            http_listen: SocketAddr::from(([127, 0, 0, 1], 8545)),
            peers: Vec::new(),
            max_peers: 8,
            cors_origins: Vec::new(),
            websocket: WebSocketConfig::default(),
            filters: FilterConfig::default(),
            health: crate::diagnostics::HealthConfig::default(),
            pool: PoolConfig::default(),
            resources: crate::resources::ResourceLimits::default(),
            max_sync_blocks: None,
            prune_interval_blocks: None,
            history_state_window: None,
        }
    }
}
pub struct RunningNode {
    pub http_addr: SocketAddr,
    pub p2p_addr: SocketAddr,
    pub enode: String,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    node: Arc<Node>,
}
impl Drop for RunningNode {
    fn drop(&mut self) {
        self.node
            .metrics
            .stopping
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = self.stop.send(true);
    }
}
impl RunningNode {
    pub fn validator_signing(&self) -> Result<bool> {
        self.node.validator_signing()
    }
    pub async fn start(mut config: RuntimeConfig, spec: ChainSpec) -> Result<Self> {
        if spec.hybrid.is_some()
            && (!config.p2p_listen.ip().is_loopback()
                || !config.http_listen.ip().is_loopback()
                || config.peers.iter().any(|p| {
                    p.host
                        .parse::<std::net::IpAddr>()
                        .map(|a| !a.is_loopback())
                        .unwrap_or(true)
                }))
        {
            return Err(error("experimental hybrid profile permits loopback listeners and literal loopback peers only"));
        }
        config.resources.validate()?;
        config.pool.max_transaction_bytes = config
            .pool
            .max_transaction_bytes
            .min(config.resources.max_transaction_bytes);
        config.pool.max_bytes = config.pool.max_bytes.min(config.resources.pool_bytes);
        config.websocket.validate()?;
        config.filters.validate()?;
        if !(1..=86400).contains(&config.health.max_head_age_seconds) {
            return Err(error("health maximum head age must be 1..86400 seconds"));
        }
        if !(1..=32).contains(&config.max_peers) || config.peers.len() > config.max_peers {
            return Err(error("peer limits invalid (1..32)"));
        }
        if config.prune_interval_blocks == Some(0) {
            return Err(error("pruning interval must be nonzero"));
        }
        for origin in &config.cors_origins {
            axum::http::HeaderValue::from_str(origin).map_err(|_| error("invalid CORS origin"))?;
        }
        if config.validator.is_some() && config.remote_validator.is_some() {
            return Err(error(
                "local and independent validator signing modes are mutually exclusive",
            ));
        }
        if (config.validator.as_ref().is_some_and(|v| v.vote_rpc)
            || config.remote_validator.as_ref().is_some_and(|v| v.vote_rpc))
            && !config.http_listen.ip().is_loopback()
        {
            return Err(error(
                "ShieldBFT vote administration requires a loopback HTTP listener",
            ));
        }
        guard_node_directory(&config.node_dir)?;
        let local_validator_key = if let Some(validator) = &config.validator {
            Some(crate::wallet::load(
                &validator.keystore,
                &crate::wallet::password(&validator.password_file)?,
            )?)
        } else {
            None
        };
        let pool_path = config.node_dir.join("txpool");
        let (chain, pool) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut chain = Chain::open(config.chain_dir, spec)?;
            if let Some(window) = config.history_state_window {
                chain.configure_state_history(window)?;
            }
            let pool = TransactionPool::open(config.pool, pool_path, &chain)?;
            Ok((chain, pool))
        })
        .await??;
        let node = Node::new(
            chain,
            pool,
            config.network_id,
            config.max_sync_blocks,
            config.health,
            config.resources,
            config.filters,
        )?;
        let key = if let Some(remote) = config.remote_validator {
            let client = tokio::task::spawn_blocking(move || {
                crate::signer::Client::connect(&remote.socket, &remote.credentials)
            })
            .await??;
            let transport = qtsos_rlpx::StaticKey::external(client.clone());
            blocking(node.clone(), move |node| {
                node.configure_remote_validator(client, remote.vote_rpc)
            })
            .await?;
            transport
        } else {
            qtsos_rlpx::StaticKey::from(match local_validator_key {
                Some(key) => key,
                None => load_key(&config.node_dir)?,
            })
        };
        if let Some(validator) = config.validator {
            let root = config.node_dir.join("qbft-journal");
            blocking(node.clone(), move |node| {
                node.configure_validator(
                    &root,
                    validator,
                    local_validator_key.ok_or_else(|| error("local validator key missing"))?,
                )
            })
            .await?;
        }
        let p2p = TcpListener::bind(config.p2p_listen).await?;
        let http = TcpListener::bind(config.http_listen).await?;
        let p2p_addr = p2p.local_addr()?;
        let http_addr = http.local_addr()?;
        let id = qtsos_rlpx::pk2id(&key.public_key());
        let enode = format!("enode://{}@{}", hex::encode(id), p2p_addr);
        node.network()?.enode = enode.clone();
        let (stop, rx) = watch::channel(false);
        let mut tasks = Vec::new();
        let shared = node.clone();
        let shutdown = stop.clone();
        let receiver = rx.clone();
        tasks.push(tokio::spawn(async move {
            if let Err(error) = crate::server::serve(
                http,
                shared.clone(),
                config.cors_origins,
                config.websocket,
                receiver,
            )
            .await
            {
                shared
                    .metrics
                    .fatal
                    .store(true, std::sync::atomic::Ordering::Release);
                eprintln!("QTSOS HTTP: {error}");
                let _ = shutdown.send(true);
            }
        }));
        let shared = node.clone();
        let shutdown = stop.clone();
        let receiver = rx.clone();
        tasks.push(tokio::spawn(async move {
            if let Err(error) = crate::network::serve(
                p2p,
                shared.clone(),
                key,
                config.peers,
                config.max_peers,
                receiver,
            )
            .await
            {
                shared
                    .metrics
                    .fatal
                    .store(true, std::sync::atomic::Ordering::Release);
                eprintln!("QTSOS P2P: {error}");
                let _ = shutdown.send(true);
            }
        }));
        tasks.push(tokio::spawn(maintenance(
            node.clone(),
            rx,
            stop.clone(),
            config.prune_interval_blocks,
        )));
        if node.has_validator()? {
            let shared = node.clone();
            let mut receiver = stop.subscribe();
            let shutdown = stop.clone();
            tasks.push(tokio::spawn(async move{
                let mut timer=tokio::time::interval(Duration::from_millis(50));
                timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                while !*receiver.borrow(){tokio::select!{
                    _=receiver.changed()=>break,
                    _=timer.tick()=>if let Err(error)=blocking(shared.clone(),|node|node.consensus_tick()).await{
                        shared.metrics.fatal.store(true,std::sync::atomic::Ordering::Release);
                        eprintln!("QTSOS ShieldBFT stopped: {error}");let _=shutdown.send(true);break;
                    }
                }}
            }));
        }
        Ok(Self {
            http_addr,
            p2p_addr,
            enode,
            stop,
            tasks,
            node,
        })
    }
    pub async fn stopped(&self) {
        let mut receiver = self.stop.subscribe();
        while !*receiver.borrow() {
            if receiver.changed().await.is_err() {
                break;
            }
        }
    }
    pub async fn shutdown(mut self) -> Result<()> {
        self.node
            .metrics
            .stopping
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = self.stop.send(true);
        for mut task in self.tasks.drain(..) {
            if tokio::time::timeout(Duration::from_secs(20), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        tokio::time::timeout(Duration::from_secs(20), self.node.wait_idle())
            .await
            .map_err(|_| error("node work still draining; database has not been released"))?;
        Ok(())
    }
}
async fn maintenance(
    node: Arc<Node>,
    mut stop: watch::Receiver<bool>,
    shutdown: watch::Sender<bool>,
    prune_interval: Option<u64>,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    let mut last_pruned = None;
    while !*stop.borrow() {
        tokio::select! {_=stop.changed()=>break,_=interval.tick()=>{
            match blocking(node.clone(),move |node|{
                let mut state=node.state()?;let NodeState{chain,pool,filters,..}=&mut*state;pool.revalidate(chain)?;filters.expire(std::time::Instant::now());
                let head=chain.head().number;
                if prune_interval.is_some_and(|gap|last_pruned.is_none_or(|last:u64|head.saturating_sub(last)>=gap)){
                    let report=chain.prune_state()?;eprintln!("QTSOS state pruning: {report}");Ok(Some(head))
                }else{Ok(last_pruned)}
            }).await {Ok(height)=>last_pruned=height,Err(error)=>{node.metrics.fatal.store(true,std::sync::atomic::Ordering::Release);eprintln!("QTSOS maintenance: {error}");let _=shutdown.send(true);break;}}
        }}
    }
}
fn guard_node_directory(root: &Path) -> Result<()> {
    let mut path = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    while !path.exists() {
        path = path
            .parent()
            .ok_or_else(|| error("invalid node directory"))?
            .to_path_buf();
    }
    let path = path.canonicalize()?;
    for ancestor in path.ancestors() {
        if ancestor.join("DATABASE_METADATA.json").exists()
            || ancestor.join("CURRENT").exists()
            || ancestor.join("chain.db").exists()
        {
            return Err(error(
                "node identity directory must be separate from chain/source databases",
            ));
        }
    }
    Ok(())
}
fn load_key(root: &Path) -> Result<SecretKey> {
    fs::create_dir_all(root)?;
    let path = root.join("p2p-key");
    if path.exists() && !fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(error("node identity must be a regular file"));
    }
    if !path.exists() {
        let key = SecretKey::new(&mut rand::thread_rng());
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(hex::encode(key.secret_bytes()).as_bytes())?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let raw = crate::read_bounded(&path, 256)?;
    let raw = std::str::from_utf8(&raw).map_err(|_| error("invalid node identity file"))?;
    let bytes = hex::decode(raw.trim()).map_err(|_| error("invalid node identity file"))?;
    SecretKey::from_slice(&bytes).map_err(|_| error("invalid node identity key"))
}
