//! Synchronous WAL before any signed message is exposed; rollback/key/chain changes fail closed.
use super::codec;
use crate::{error, Result};
use qtsos_chain::Chain;
use qtsos_protocol::{Address, B256};
use rocksdb::{Options, WriteOptions, DB};
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Prepared {
    pub round: u32,
    pub hash: B256,
    pub block: String,
    pub prepares: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub code: u8,
    pub round: u32,
    pub payload_hash: B256,
    pub message: String,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct State {
    pub format: String,
    pub genesis: B256,
    pub chain_id: u64,
    pub signer: Address,
    pub height: u64,
    pub parent: B256,
    pub round: u32,
    pub prepared: Option<Prepared>,
    pub records: BTreeMap<String, Record>,
    pub votes: BTreeMap<Address, bool>,
}
pub struct Journal {
    db: Option<DB>,
    remote: Option<crate::signer::Client>,
    pub state: State,
    poisoned: bool,
}
impl Journal {
    pub fn ensure_healthy(&self) -> Result<()> {
        if self.poisoned {
            Err(error("ShieldBFT signing journal write outcome uncertain"))
        } else {
            if let Some(client) = &self.remote {
                client.ensure_current()?;
            }
            Ok(())
        }
    }
    pub fn open(path: &Path, chain: &Chain, signer: Address) -> Result<Self> {
        let mut options = Options::default();
        options.create_if_missing(true);
        options.set_write_buffer_size(2 * 1024 * 1024);
        options.set_max_open_files(32);
        let db = DB::open(&options, path)?;
        let state = if let Some(bytes) = db.get(b"state")? {
            if bytes.len() > crate::resources::SIGNING_STATE_MAX {
                return Err(error("ShieldBFT journal resource limit"));
            }
            serde_json::from_slice(&bytes)?
        } else {
            State {
                format: "QTSOS_QBFT_SIGNER_V1".into(),
                genesis: chain.genesis_hash()?,
                chain_id: chain.chain_id(),
                signer,
                height: chain.head().number + 1,
                parent: chain.head().hash()?,
                round: 0,
                prepared: None,
                records: BTreeMap::new(),
                votes: BTreeMap::new(),
            }
        };
        if state.format != "QTSOS_QBFT_SIGNER_V1"
            || state.genesis != chain.genesis_hash()?
            || state.chain_id != chain.chain_id()
            || state.signer != signer
        {
            return Err(error("ShieldBFT signer journal identity mismatch"));
        }
        let mut journal = Self {
            db: Some(db),
            remote: None,
            state,
            poisoned: false,
        };
        journal.sync_chain(chain)?;
        journal.save()?;
        Ok(journal)
    }
    pub fn save(&mut self) -> Result<()> {
        if self.poisoned {
            return Err(error(
                "ShieldBFT journal write outcome uncertain; restart required",
            ));
        }
        if let Some(client) = &self.remote {
            if let Err(e) = client.save_progress(&self.state) {
                self.poisoned = true;
                return Err(e);
            }
            return Ok(());
        }
        let bytes = serde_json::to_vec(&self.state)?;
        if bytes.len() > crate::resources::SIGNING_STATE_MAX {
            self.poisoned = true;
            return Err(error(
                "ShieldBFT signing state exceeds resource budget; signing stopped",
            ));
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        if let Err(e) = self
            .db
            .as_ref()
            .ok_or_else(|| error("missing local signing database"))?
            .put_opt(b"state", bytes, &options)
        {
            self.poisoned = true;
            return Err(e.into());
        }
        Ok(())
    }
    pub fn sync_chain(&mut self, chain: &Chain) -> Result<bool> {
        if let Some(client) = &self.remote {
            let next = client.sync_chain(chain)?;
            let changed = next.height != self.state.height;
            self.state = next;
            return Ok(changed);
        }
        let next = chain
            .head()
            .number
            .checked_add(1)
            .ok_or_else(|| error("ShieldBFT height overflow"))?;
        if self.state.height > next {
            return Err(error(
                "chain database is behind the signing journal; refusing rollback signing",
            ));
        }
        if self.state.height == 0
            || chain.block(self.state.height - 1)?.header.hash()? != self.state.parent
        {
            return Err(error(
                "ShieldBFT journal parent differs from canonical chain",
            ));
        }
        if self.state.height == next {
            return Ok(false);
        }
        self.state.height = next;
        self.state.parent = chain.head().hash()?;
        self.state.round = 0;
        self.state.prepared = None;
        self.state.records.clear();
        self.save()?;
        Ok(true)
    }
    pub fn advance_round(&mut self, round: u32) -> Result<()> {
        if round < self.state.round {
            return Err(error("ShieldBFT round cannot decrease"));
        }
        self.state.round = round;
        self.state
            .records
            .retain(|_, r| r.round.saturating_add(1) >= round);
        self.save()
    }
    pub fn sign(
        &mut self,
        key: Option<&SecretKey>,
        code: u8,
        round: u32,
        payload: &[u8],
        wrap: impl FnOnce(&[u8]) -> Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.ensure_healthy()?;
        if round != self.state.round {
            return Err(error(
                "refusing to sign outside persisted current ShieldBFT round",
            ));
        }
        if let Some(client) = &self.remote {
            let stub = qtsos_protocol::safe_rlp::list(&[
                payload.to_vec(),
                qtsos_protocol::safe_rlp::bytes(&[0; 65]),
            ]);
            match client.sign_template(code, &wrap(&stub)) {
                Ok(raw) => {
                    self.state = client.snapshot()?.journal;
                    return Ok(raw);
                }
                Err(e) => {
                    self.poisoned = true;
                    return Err(e);
                }
            }
        }
        let key = key.ok_or_else(|| error("local validator key missing"))?;
        if crate::wallet::address(key) != self.state.signer {
            return Err(error("validator signing key identity mismatch"));
        }
        let id = format!("{round}:{code}");
        let hash = codec::signature_hash(code, payload);
        if let Some(record) = self.state.records.get(&id) {
            if record.payload_hash != hash {
                return Err(error("ShieldBFT double-sign prevention: different payload for an already signed height/round/type"));
            }
            return Ok(hex::decode(&record.message)?);
        }
        let commit;
        let actual = if code == codec::COMMIT {
            let root = qtsos_protocol::safe_rlp::decode(payload)?;
            let fields = root.list()?;
            if fields.len() != 4 || !fields[3].bytes()?.is_empty() {
                return Err(error("invalid unsigned commit payload"));
            }
            commit = codec::commit_payload(
                self.state.height,
                round,
                qtsos_protocol::block::fixed::<32>(&fields[2])?.into(),
                key,
            );
            commit.as_slice()
        } else {
            payload
        };
        let signed = codec::encode_signed(code, actual, key);
        let message = wrap(&signed);
        if message.len() > codec::MAX_MESSAGE {
            return Err(error("ShieldBFT message limit"));
        }
        self.state.records.insert(
            id,
            Record {
                code,
                round,
                payload_hash: hash,
                message: hex::encode(&message),
            },
        );
        self.save()?;
        Ok(message)
    }
    pub fn propose_vote(&mut self, address: Address, add: bool) -> Result<()> {
        if self.state.votes.len() >= 128 && !self.state.votes.contains_key(&address) {
            return Err(error("local vote proposal limit"));
        }
        self.state.votes.insert(address, add);
        self.save()
    }
    pub fn discard_vote(&mut self, address: Address) -> Result<()> {
        self.state.votes.remove(&address);
        self.save()
    }
    pub fn address(&self) -> Address {
        self.state.signer
    }
    pub fn remote(chain: &Chain, client: crate::signer::Client) -> Result<Self> {
        let state = client.sync_chain(chain)?;
        Ok(Self {
            db: None,
            remote: Some(client),
            state,
            poisoned: false,
        })
    }
    pub fn approve_proposal(&mut self, message: &codec::MessageData) -> Result<()> {
        if let Some(client) = &self.remote {
            let raw = codec::proposal(&message.signed.raw, &message.changes, &message.prepares);
            client.approve_proposal(&raw)?;
        }
        Ok(())
    }
    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }
    pub fn remote_epoch(&self) -> Option<u64> {
        self.remote.as_ref().map(|client| client.epoch())
    }
}
