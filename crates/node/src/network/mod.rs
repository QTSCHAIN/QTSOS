mod session;
mod wire;
use crate::{error, service::Node, Result};
use alloy_primitives::B512;
use qtsos_rlpx::{id2pk, pk2id, stream::ECIESStream};
use secp256k1::SecretKey;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{watch, Semaphore},
    task::JoinSet,
};

#[derive(Clone, Debug)]
pub struct PeerAddress {
    pub id: B512,
    pub host: String,
    pub port: u16,
}
impl std::str::FromStr for PeerAddress {
    type Err = Box<dyn std::error::Error + Send + Sync>;
    fn from_str(value: &str) -> Result<Self> {
        let url = url::Url::parse(value).map_err(|_| error("invalid enode URL"))?;
        if url.scheme() != "enode"
            || url.password().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return Err(error(
                "enode URL must contain a public node ID, host and TCP port",
            ));
        }
        let key = hex::decode(url.username()).map_err(|_| error("invalid enode public key"))?;
        if key.len() != 64 {
            return Err(error("enode public key must be 64 bytes"));
        }
        let id = B512::from_slice(&key);
        id2pk(id).map_err(|_| error("invalid secp256k1 node public key"))?;
        let host = match url.host().ok_or_else(|| error("enode host missing"))? {
            url::Host::Domain(host) => host.to_owned(),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Ipv6(ip) => ip.to_string(),
        };
        let port = url.port().ok_or_else(|| error("enode TCP port missing"))?;
        if port == 0 {
            return Err(error("enode port must be nonzero"));
        }
        Ok(Self { id, host, port })
    }
}

/// Read one header from an authenticated static peer without opening a chain database.
/// This diagnostic checks transport/chain identity, not the historical consensus certificate.
pub async fn probe_header(
    spec: qtsos_protocol::ChainSpec,
    peer: PeerAddress,
    network_id: u64,
    number: u64,
) -> Result<qtsos_protocol::Header> {
    use qtsos_protocol::{safe_rlp as r, Header};
    tokio::time::timeout(Duration::from_secs(20), async move {
        let key = SecretKey::new(&mut rand::thread_rng());
        let tcp = TcpStream::connect((peer.host.as_str(), peer.port)).await?;
        let stream = ECIESStream::connect(tcp, key, peer.id).await?;
        let mut wire = wire::Wire::new(stream);
        wire.hello(pk2id(&key.public_key(secp256k1::SECP256K1)), 0)
            .await?;
        let genesis = spec.genesis.hash()?;
        let local = wire::Status {
            network_id,
            head: genesis,
            genesis,
            fork: crc32fast::hash(genesis.as_slice()).to_be_bytes(),
            height: 0,
        };
        wire.send(wire::ETH, local.encode()).await?;
        let mut authenticated = false;
        for _ in 0..64 {
            let (code, payload) = wire.receive().await?;
            if code == 2 {
                wire.send(3, r::list(&[])).await?;
                continue;
            }
            if !authenticated {
                if code != wire::ETH {
                    return Err(error("expected peer Status before header probe"));
                }
                wire::Status::decode(&payload, &local)?;
                authenticated = true;
                wire.send(
                    wire::ETH + 3,
                    wire::request(
                        1,
                        r::list(&[r::number(number), r::number(1), r::number(0), r::number(0)]),
                    ),
                )
                .await?;
            } else if code == wire::ETH + 4 {
                let (id, body) = wire::envelope(&payload)?;
                if id != 1 {
                    return Err(error("header probe response ID mismatch"));
                }
                let root = r::decode(&body)?;
                let headers = root.list()?;
                if headers.len() != 1 {
                    return Err(error("peer did not provide requested header"));
                }
                let header = Header::decode(headers[0].raw)?;
                if header.number != number {
                    return Err(error("header probe returned wrong height"));
                }
                return Ok(header);
            } else if code == 1 {
                return Err(error("peer disconnected during header probe"));
            }
        }
        Err(error("header probe message budget exceeded"))
    })
    .await
    .map_err(|_| error("header probe timeout"))?
}
pub(crate) async fn serve(
    listener: TcpListener,
    node: Arc<Node>,
    key: qtsos_rlpx::StaticKey,
    peers: Vec<PeerAddress>,
    max_peers: usize,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    let local = listener.local_addr()?;
    let id = pk2id(&key.public_key());
    node.network()?.enode = format!("enode://{}@{}", hex::encode(id), local);
    let slots = Arc::new(Semaphore::new(max_peers));
    let mut tasks = JoinSet::new();
    for peer in peers {
        let key = key.clone();
        let node = node.clone();
        let slots = slots.clone();
        let mut stop = stop.clone();
        tasks.spawn(async move {
            let mut delay=Duration::from_millis(500);
            loop {
                if *stop.borrow(){break;}
                let permit=tokio::select! {p=slots.clone().acquire_owned()=>p.map_err(|_|error("peer slots closed"))?,_=stop.changed()=>break};
                let result=tokio::select! {
                    value=connect(peer.clone(),node.clone(),key.clone(),local,id,stop.clone())=>value,
                    _=stop.changed()=>break,
                };
                drop(permit);
                if let Err(error)=result {eprintln!("QTSOS P2P {}:{}: {error}",peer.host,peer.port);}
                tokio::select! {_=tokio::time::sleep(delay)=>{},_=stop.changed()=>break};
                delay=(delay*2).min(Duration::from_secs(30));
            }
            Ok::<(),Box<dyn std::error::Error+Send+Sync>>(())
        });
    }
    let mut stop = stop;
    loop {
        tokio::select! {
            _=stop.changed()=>break,
            result=listener.accept()=>{
                let (tcp,_)=result?;
                let Ok(permit)=slots.clone().try_acquire_owned() else{continue};
                let node=node.clone();let stop=stop.clone();let key=key.clone();
                tasks.spawn(async move {
                    let _permit=permit;
                    let stream=tokio::time::timeout(Duration::from_secs(10),ECIESStream::incoming(tcp,key)).await.map_err(|_|error("RLPx auth timeout"))??;
                    session::run(stream,node,id,local.port(),true,stop).await
                });
            }
            Some(result)=tasks.join_next(),if !tasks.is_empty()=>{
                if let Ok(Err(error))=result {eprintln!("QTSOS P2P incoming: {error}");}
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}
async fn connect(
    peer: PeerAddress,
    node: Arc<Node>,
    key: qtsos_rlpx::StaticKey,
    local: SocketAddr,
    id: B512,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    let tcp = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect((peer.host.as_str(), peer.port)),
    )
    .await
    .map_err(|_| error("TCP connect timeout"))??;
    tcp.set_nodelay(true)?;
    let stream = ECIESStream::connect(tcp, key, peer.id).await?;
    session::run(stream, node, id, local.port(), false, stop).await
}
