use super::*;
use crate::consensus::{codec, journal::Record};
use qtsos_chain::Chain;
use qtsos_protocol::{Header, QbftVerifier};
use secp256k1::{PublicKey, SecretKey};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use subtle::ConstantTimeEq;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub journal: State,
    pub head: String,
    pub revision: u64,
    pub public_key: String,
}
fn snapshot(state: &AuthorityState) -> Snapshot {
    Snapshot {
        journal: state.journal.clone(),
        head: state.head.clone(),
        revision: state.revision,
        public_key: state.identity.public_key.clone(),
    }
}
fn read_frame(stream: &mut UnixStream) -> Result<Value> {
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix)?;
    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_IPC {
        return Err(error("signer IPC resource limit"));
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}
fn write_frame(stream: &mut UnixStream, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_IPC {
        return Err(error("signer IPC resource limit"));
    }
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}
fn request(socket: &Path, value: Value) -> Result<Value> {
    let operation = value["request"]["op"]
        .as_str()
        .unwrap_or("unknown")
        .to_string();
    if !fs::symlink_metadata(socket)?.file_type().is_socket() {
        return Err(error("signer endpoint must be a Unix socket"));
    }
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write_frame(&mut stream, &value)
        .map_err(|e| error(format!("signer IPC {operation} write: {e}")))?;
    let response =
        read_frame(&mut stream).map_err(|e| error(format!("signer IPC {operation} read: {e}")))?;
    if let Some(e) = response.get("error") {
        return Err(error(format!("signer: {e}")));
    }
    response
        .get("result")
        .cloned()
        .ok_or_else(|| error("invalid signer IPC response"))
}
pub(super) fn admin(socket: &Path, token: &Path, op: Value) -> Result<Value> {
    let token = wallet::password(token)?;
    request(
        socket,
        json!({"version":1,"role":"admin","token":std::str::from_utf8(&token)?,"request":op}),
    )
}
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}
struct ClientInner {
    socket: PathBuf,
    credentials: Credentials,
    session: B256,
    snapshot: Mutex<Snapshot>,
    public_key: PublicKey,
}
impl Client {
    pub fn connect(socket: &Path, credentials: &Path) -> Result<Self> {
        let credentials: Credentials = serde_json::from_slice(&wallet::password(credentials)?)?;
        let session = random();
        let value = request(
            socket,
            json!({"version":1,"role":"node","credentials":credentials,"session":session,"request":{"op":"attach"}}),
        )?;
        let snapshot: Snapshot = serde_json::from_value(value)?;
        let public_key = PublicKey::from_slice(&hex::decode(&snapshot.public_key)?)?;
        Ok(Self {
            inner: Arc::new(ClientInner {
                socket: socket.into(),
                credentials,
                session,
                snapshot: Mutex::new(snapshot),
                public_key,
            }),
        })
    }
    fn call(&self, op: Value) -> Result<Value> {
        request(
            &self.inner.socket,
            json!({"version":1,"role":"node","credentials":self.inner.credentials,"session":self.inner.session,"request":op}),
        )
    }
    pub(crate) fn snapshot(&self) -> Result<Snapshot> {
        Ok(self
            .inner
            .snapshot
            .lock()
            .map_err(|_| error("signer client lock poisoned"))?
            .clone())
    }
    pub fn ensure_current(&self) -> Result<()> {
        self.call(json!({"op":"ping"}))?;
        Ok(())
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.inner.credentials.epoch
    }
    pub fn sign_template(&self, code: u8, template: &[u8]) -> Result<Vec<u8>> {
        let mut state = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| error("signer client lock poisoned"))?;
        let result=self.call(json!({"op":"sign","revision":state.revision,"code":code,"template":hex::encode(template)}))?;
        *state = serde_json::from_value(result["snapshot"].clone())?;
        Ok(hex::decode(
            result["message"]
                .as_str()
                .ok_or_else(|| error("missing signer message"))?,
        )?)
    }
    pub(crate) fn save_progress(&self, journal: &State) -> Result<()> {
        let mut state = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| error("signer client lock poisoned"))?;
        let result =
            self.call(json!({"op":"progress","revision":state.revision,"journal":journal}))?;
        *state = serde_json::from_value(result)?;
        Ok(())
    }
    pub(crate) fn approve_proposal(&self, raw: &[u8]) -> Result<()> {
        let mut state = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| error("signer client lock poisoned"))?;
        *state =
            serde_json::from_value(self.call(
                json!({"op":"approve","revision":state.revision,"message":hex::encode(raw)}),
            )?)?;
        Ok(())
    }
    pub(crate) fn sync_chain(&self, chain: &Chain) -> Result<State> {
        if self.inner.credentials.identity
            != identity(
                chain.spec(),
                self.inner.credentials.identity.public_key.clone(),
            )?
        {
            return Err(error(
                "node chain/profile does not match signer credentials",
            ));
        }
        let mut state = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| error("signer client lock poisoned"))?;
        let mut head = Header::decode(&hex::decode(&state.head)?)?;
        if chain.head().number < head.number
            || chain.block(head.number)?.header.hash()? != head.hash()?
        {
            return Err(error(
                "chain is behind or conflicts with independent signer; refusing rollback",
            ));
        }
        while head.number < chain.head().number {
            let hybrid = super::hybrid::enabled(chain.spec());
            let end = chain
                .head()
                .number
                .min(head.number + if hybrid { 4 } else { 64 });
            let values = (head.number + 1..=end)
                .map(|n| {
                    let block = chain.block(n)?;
                    Ok(hex::encode(if hybrid {
                        block.raw
                    } else {
                        block.header.raw
                    }))
                })
                .collect::<Result<Vec<_>>>()?;
            let op = if hybrid {
                json!({"op":"sync","revision":state.revision,"blocks":values})
            } else {
                json!({"op":"sync","revision":state.revision,"headers":values})
            };
            *state = serde_json::from_value(self.call(op)?)?;
            head = Header::decode(&hex::decode(&state.head)?)?;
        }
        Ok(state.journal.clone())
    }
    pub(crate) fn transport_public_key(&self) -> PublicKey {
        self.inner.public_key
    }
    pub(crate) fn ecdh(&self, point: &PublicKey) -> Result<B256> {
        let result = self.call(json!({"op":"ecdh","point":hex::encode(point.serialize())}))?;
        Ok(serde_json::from_value(result)?)
    }
}
fn number(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .ok_or_else(|| error(format!("invalid signer {key}")))
}
fn check_token(raw: &str, hash: B256) -> bool {
    bool::from(keccak256(raw.as_bytes()).as_slice().ct_eq(hash.as_slice()))
}
fn dispatch(
    store: &mut store::Store,
    spec: &ChainSpec,
    key: &SecretKey,
    request: Value,
    pq: Option<&qtsos_protocol::auth::Mldsa65Secret>,
) -> Result<Value> {
    store.healthy()?;
    if request["version"] != 1 {
        return Err(error("unsupported signer protocol version"));
    }
    let op = &request["request"];
    let name = op["op"]
        .as_str()
        .ok_or_else(|| error("missing signer operation"))?;
    if request["role"] == "admin" {
        if !check_token(
            request["token"].as_str().unwrap_or(""),
            store.state.admin_hash,
        ) {
            return Err(error("signer admin authentication failed"));
        }
        return match name {
            "status" => Ok(status(&store.state)),
            "backup" => store.backup(),
            "handover" => {
                if number(op, "expectedEpoch")? != store.state.epoch {
                    return Err(error("stale expected fencing epoch"));
                }
                let instance = op["instance"]
                    .as_str()
                    .ok_or_else(|| error("missing instance ID"))?;
                if instance.is_empty()
                    || instance.len() > 64
                    || !instance
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                {
                    return Err(error("invalid instance ID"));
                }
                let mut next = store.state.clone();
                next.epoch = next
                    .epoch
                    .checked_add(1)
                    .ok_or_else(|| error("fencing epoch overflow"))?;
                let token = hex::encode(random());
                next.owner = Some(Owner {
                    instance: instance.into(),
                    epoch: next.epoch,
                    token_hash: keccak256(token.as_bytes()),
                    session_hash: None,
                });
                store.commit(next)?;
                Ok(serde_json::to_value(Credentials {
                    format: "QTSOS_SIGNER_CREDENTIALS_V1".into(),
                    authority: store.state.authority,
                    identity: store.state.identity.clone(),
                    instance: instance.into(),
                    epoch: store.state.epoch,
                    token,
                })?)
            }
            _ => Err(error("unknown signer admin operation")),
        };
    }
    if request["role"] != "node" {
        return Err(error("invalid signer role"));
    }
    let credentials: Credentials = serde_json::from_value(request["credentials"].clone())?;
    let session: B256 = serde_json::from_value(request["session"].clone())?;
    let session = keccak256(session.as_slice());
    let owner = store
        .state
        .owner
        .as_ref()
        .ok_or_else(|| error("signer has no authorized instance"))?;
    if credentials.format != "QTSOS_SIGNER_CREDENTIALS_V1"
        || credentials.authority != store.state.authority
        || credentials.identity != store.state.identity
        || credentials.epoch != owner.epoch
        || credentials.instance != owner.instance
        || !check_token(&credentials.token, owner.token_hash)
    {
        return Err(error(
            "instance fenced or credentials do not match authority",
        ));
    }
    if name == "attach" {
        if owner.session_hash.is_some_and(|old| old != session) {
            return Err(error(
                "another process is already attached; explicit handover required",
            ));
        }
        if owner.session_hash.is_none() {
            let mut next = store.state.clone();
            if let Some(o) = &mut next.owner {
                o.session_hash = Some(session);
            }
            store.commit(next)?;
        }
        return Ok(serde_json::to_value(snapshot(&store.state))?);
    }
    if owner.session_hash != Some(session) {
        return Err(error("instance process session is not authorized"));
    }
    if name == "ping" {
        return Ok(json!({"epoch":owner.epoch,"revision":store.state.revision}));
    }
    if name == "ecdh" {
        let point = PublicKey::from_slice(&hex::decode(
            op["point"]
                .as_str()
                .ok_or_else(|| error("missing ECDH point"))?,
        )?)?;
        return Ok(serde_json::to_value(B256::from_slice(
            &secp256k1::ecdh::shared_secret_point(&point, key)[..32],
        ))?);
    }
    if number(op, "revision")? != store.state.revision {
        return Err(error("stale signer state revision"));
    }
    let mut next = store.state.clone();
    match name {
        "sync" => {
            let mut verifier = QbftVerifier::new(spec.clone())?;
            verifier.snapshot = next.validators.clone();
            verifier.registry = super::hybrid::registry(&next, spec)?;
            let mut parent = Header::decode(&hex::decode(&next.head)?)?;
            if super::hybrid::enabled(spec) {
                if op.get("headers").is_some() {
                    return Err(error(
                        "hybrid signer requires finalized blocks, not header-only registry updates",
                    ));
                }
                let blocks = op["blocks"]
                    .as_array()
                    .ok_or_else(|| error("missing finalized block batch"))?;
                if blocks.is_empty() || blocks.len() > 4 {
                    return Err(error("hybrid signer block batch limit"));
                }
                for value in blocks {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| error("invalid finalized block"))?;
                    if raw.len() > 2 * codec::MAX_MESSAGE {
                        return Err(error("finalized block resource limit"));
                    }
                    let block = qtsos_protocol::Block::decode(&hex::decode(raw)?)?;
                    qtsos_protocol::ConsensusVerifier::verify_next(&mut verifier, &parent, &block)?;
                    parent = block.header;
                }
                next.hybrid_registry = Some(String::from_utf8(
                    verifier
                        .registry
                        .as_ref()
                        .ok_or_else(|| error("missing finalized registry"))?
                        .to_json()?,
                )?);
            } else {
                let headers = op["headers"]
                    .as_array()
                    .ok_or_else(|| error("invalid finalized header batch"))?;
                if headers.is_empty() || headers.len() > 64 {
                    return Err(error("signer header batch limit"));
                }
                for value in headers {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| error("invalid signer header"))?;
                    if raw.len() > 2 * 1024 * 1024 {
                        return Err(error("signer header resource limit"));
                    }
                    let header = Header::decode(&hex::decode(raw)?)?;
                    verifier.verify_header(&parent, &header)?;
                    parent = header;
                }
            }
            next.head = hex::encode(&parent.raw);
            next.validators = verifier.snapshot;
            next.journal.height = parent
                .number
                .checked_add(1)
                .ok_or_else(|| error("signer height overflow"))?;
            next.journal.parent = parent.hash()?;
            next.journal.round = 0;
            next.journal.prepared = None;
            next.journal.records.clear();
            next.approved = None;
        }
        "progress" => {
            let progress: State = serde_json::from_value(op["journal"].clone())?;
            validation::progress(&next, spec, &progress)?;
            if progress.round != next.journal.round {
                next.approved = None;
            }
            next.journal = progress;
        }
        "approve" => {
            let raw = op["message"]
                .as_str()
                .ok_or_else(|| error("missing proposal"))?;
            if raw.len() > 2 * codec::MAX_MESSAGE {
                return Err(error("proposal resource limit"));
            }
            let hash = validation::approve(&next, spec, &hex::decode(raw)?)?;
            if next.approved == Some((next.journal.round, hash)) {
                return Ok(serde_json::to_value(snapshot(&next))?);
            }
            if next.approved.is_some() {
                return Err(error("conflicting proposal in already approved round"));
            }
            next.approved = Some((next.journal.round, hash));
        }
        "sign" => {
            let code = u8::try_from(number(op, "code")?)
                .map_err(|_| error("invalid signing message type"))?;
            let raw = op["template"]
                .as_str()
                .ok_or_else(|| error("missing signing template"))?;
            if raw.len() > 2 * codec::MAX_MESSAGE {
                return Err(error("signer template resource limit"));
            }
            let template = hex::decode(raw)?;
            let (payload, message) = validation::message(&next, spec, key, code, &template, pq)?;
            if code == codec::PROPOSAL {
                let hash = validation::approve(&next, spec, &message)?;
                if next
                    .approved
                    .is_some_and(|old| old != (next.journal.round, hash))
                {
                    return Err(error("conflicting signed proposal"));
                }
                next.approved = Some((next.journal.round, hash));
            }
            let id = format!("{}:{code}", next.journal.round);
            let hash = codec::signature_hash(code, &payload);
            if let Some(old) = next.journal.records.get(&id) {
                if old.payload_hash != hash {
                    return Err(error(
                        "cross-instance double-sign prevention: conflicting payload",
                    ));
                }
                return Ok(json!({"snapshot":snapshot(&next),"message":old.message}));
            }
            next.journal.records.insert(
                id,
                Record {
                    code,
                    round: next.journal.round,
                    payload_hash: hash,
                    message: hex::encode(&message),
                },
            );
            store.commit(next)?;
            return Ok(json!({"snapshot":snapshot(&store.state),"message":hex::encode(message)}));
        }
        _ => return Err(error("unknown signer node operation")),
    }
    store.commit(next)?;
    Ok(serde_json::to_value(snapshot(&store.state))?)
}
pub(super) fn serve_command(
    paths: Paths,
    key: PathBuf,
    password: PathBuf,
    pq_args: PqKeyArgs,
) -> Result<Value> {
    let spec = spec(&paths)?;
    let key = wallet::load(&key, &wallet::password(&password)?)?;
    let mut store = store::Store::open(&paths, &spec)?;
    if wallet::address(&key) != store.state.journal.signer
        || hex::encode(
            key.public_key(secp256k1::SECP256K1)
                .serialize_uncompressed(),
        ) != store.state.identity.public_key
    {
        return Err(error("signer key identity mismatch"));
    }
    let pq = super::hybrid::load_key(&spec, &pq_args)?;
    super::hybrid::check_key(&store.state, &spec, pq.as_ref())?;
    let socket = paths.signer_dir.join("control.sock");
    if socket.exists() {
        if !fs::symlink_metadata(&socket)?.file_type().is_socket()
            || UnixStream::connect(&socket).is_ok()
        {
            return Err(error("signer socket already in use"));
        }
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let task = runtime.spawn(async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        stop.store(true, Ordering::Release);
        Ok::<(), std::io::Error>(())
    });
    let result = (|| -> Result<()> {
        while !stopped.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS accepted Unix sockets inherit the listener's
                    // nonblocking mode. Framed read_exact/write_all must block
                    // with deadlines, including when a frame spans socket buffers.
                    stream.set_nonblocking(false)?;
                    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
                    let value = read_frame(&mut stream)
                        .and_then(|v| dispatch(&mut store, &spec, &key, v, pq.as_ref()));
                    let response = match value {
                        Ok(v) => json!({"result":v}),
                        Err(e) => json!({"error":e.to_string()}),
                    };
                    let _ = write_frame(&mut stream, &response);
                    store.healthy()?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2))
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    })();
    task.abort();
    drop(listener);
    let _ = fs::remove_file(socket);
    result?;
    Ok(json!({"signerStopped":true}))
}
