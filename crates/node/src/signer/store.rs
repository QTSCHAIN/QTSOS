use super::{identity, AuthorityState, Paths, MAX_STATE};
use crate::{error, Result};
use qtsos_protocol::{keccak256, ChainSpec};
use rocksdb::{Options, WriteOptions, DB};
use std::{fs, path::Path};

pub(super) struct Store {
    primary: DB,
    anchor: DB,
    pub state: AuthorityState,
    poisoned: bool,
}
fn options() -> Options {
    let mut o = Options::default();
    o.create_if_missing(true);
    o.set_write_buffer_size(2 * 1024 * 1024);
    o.set_max_open_files(32);
    o
}
fn put(db: &DB, bytes: &[u8]) -> Result<()> {
    let mut options = WriteOptions::default();
    options.set_sync(true);
    db.put_opt(b"state", bytes, &options)?;
    Ok(())
}
fn read(db: &DB) -> Result<Option<AuthorityState>> {
    db.get(b"state")?
        .map(|raw| {
            if raw.len() > MAX_STATE {
                return Err(error("signer state resource limit"));
            }
            Ok(serde_json::from_slice(&raw)?)
        })
        .transpose()
}
fn private_directory(path: &Path, create: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !path.exists() && create {
        fs::create_dir_all(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(error(
            "signer/anchor directory must be a private real directory (0700)",
        ));
    }
    Ok(())
}
fn marker(path: &Path, state: &AuthorityState, role: &str, create: bool) -> Result<()> {
    let expected = serde_json::json!({"format":"QTSOS_SIGNER_ROOT_V1","authority":state.authority,"identity":state.identity,"role":role});
    let file = path.join("identity.json");
    if file.exists() {
        if !fs::symlink_metadata(&file)?.file_type().is_file()
            || serde_json::from_slice::<serde_json::Value>(&crate::read_bounded(&file, 4096)?)?
                != expected
        {
            return Err(error("signer/anchor identity mismatch"));
        }
    } else if create && fs::read_dir(path)?.next().is_none() {
        crate::wallet::write_private(&file, &serde_json::to_vec(&expected)?)?;
        fs::File::open(path)?.sync_all()?;
    } else {
        return Err(error(
            "missing signer/anchor identity; refusing foreign directory",
        ));
    }
    Ok(())
}
fn disjoint(paths: &Paths) -> Result<()> {
    let primary = paths.signer_dir.canonicalize()?;
    let anchor = paths.anchor_dir.canonicalize()?;
    if primary.starts_with(&anchor) || anchor.starts_with(&primary) {
        return Err(error(
            "anchor must be separate from the signer and its backups",
        ));
    }
    Ok(())
}
impl Store {
    pub fn create(paths: &Paths, state: AuthorityState) -> Result<Self> {
        for path in [&paths.signer_dir, &paths.anchor_dir] {
            if path.exists() && fs::read_dir(path)?.next().is_some() {
                return Err(error("refusing to initialize an existing signer or anchor"));
            }
            private_directory(path, true)?;
        }
        disjoint(paths)?;
        marker(&paths.signer_dir, &state, "primary", true)?;
        marker(&paths.anchor_dir, &state, "anchor", true)?;
        let anchor = DB::open(&options(), paths.anchor_dir.join("guard.db"))?;
        let primary = DB::open(&options(), paths.signer_dir.join("signing.db"))?;
        let raw = serde_json::to_vec(&state)?;
        put(&anchor, &raw)?;
        put(&primary, &raw)?;
        Ok(Self {
            primary,
            anchor,
            state,
            poisoned: false,
        })
    }
    pub fn open(paths: &Paths, spec: &ChainSpec) -> Result<Self> {
        // Never recreate a missing anchor. It is the rollback protection authority.
        private_directory(&paths.anchor_dir, false)?;
        if !paths.anchor_dir.join("guard.db/CURRENT").is_file() {
            return Err(error(
                "signer anchor missing; refusing a fresh signing history",
            ));
        }
        let anchor = DB::open(&options(), paths.anchor_dir.join("guard.db"))?;
        let state = read(&anchor)?.ok_or_else(|| error("signer anchor state missing"))?;
        if state.format
            != if super::hybrid::enabled(spec) {
                "QTSOS_SIGNER_V2"
            } else {
                "QTSOS_SIGNER_V1"
            }
            || state.identity != identity(spec, state.identity.public_key.clone())?
        {
            return Err(error("signer chain/profile identity mismatch"));
        }
        super::hybrid::registry(&state, spec)?;
        marker(&paths.anchor_dir, &state, "anchor", false)?;
        private_directory(&paths.signer_dir, true)?;
        disjoint(paths)?;
        marker(&paths.signer_dir, &state, "primary", true)?;
        let primary = DB::open(&options(), paths.signer_dir.join("signing.db"))?;
        let raw = serde_json::to_vec(&state)?;
        if let Some(old) = read(&primary)? {
            if old.authority != state.authority
                || old.identity != state.identity
                || old.revision > state.revision
                || (old.revision == state.revision && serde_json::to_vec(&old)? != raw)
            {
                return Err(error(
                    "signer rollback/fork detected against independent anchor",
                ));
            }
        }
        // The anchor is a write-ahead authoritative copy. Repair an interrupted
        // primary write or a stale primary without rolling back any signature.
        put(&primary, &raw)?;
        Ok(Self {
            primary,
            anchor,
            state,
            poisoned: false,
        })
    }
    pub fn healthy(&self) -> Result<()> {
        if self.poisoned {
            return Err(error(
                "signer persistence outcome uncertain; restart required",
            ));
        }
        Ok(())
    }
    pub fn commit(&mut self, mut next: AuthorityState) -> Result<()> {
        self.healthy()?;
        next.revision = self
            .state
            .revision
            .checked_add(1)
            .ok_or_else(|| error("signer revision overflow"))?;
        let raw = serde_json::to_vec(&next)?;
        if raw.len() > MAX_STATE {
            return Err(error("signer state resource limit"));
        }
        // Acknowledgement/signature release follows BOTH synchronous writes.
        // The separately retained anchor prevents old primary/backup reactivation.
        if let Err(e) = put(&self.anchor, &raw).and_then(|_| put(&self.primary, &raw)) {
            self.poisoned = true;
            return Err(e);
        }
        self.state = next;
        Ok(())
    }
    pub fn backup(&self) -> Result<serde_json::Value> {
        self.healthy()?;
        let data = serde_json::to_value(&self.state)?;
        Ok(
            serde_json::json!({"format":if self.state.hybrid_registry.is_some() {"QTSOS_SIGNER_BACKUP_V2"} else {"QTSOS_SIGNER_BACKUP_V1"},"checksum":keccak256(serde_json::to_vec(&data)?),"state":data}),
        )
    }
    pub fn restore(&mut self, backup: &Path) -> Result<()> {
        let value: serde_json::Value =
            serde_json::from_slice(&crate::read_bounded(backup, MAX_STATE + 4096)?)?;
        let data = &value["state"];
        if value["format"]
            != if self.state.hybrid_registry.is_some() {
                "QTSOS_SIGNER_BACKUP_V2"
            } else {
                "QTSOS_SIGNER_BACKUP_V1"
            }
            || value["checksum"] != serde_json::to_value(keccak256(serde_json::to_vec(data)?))?
            || data != &serde_json::to_value(&self.state)?
        {
            return Err(error(
                "stale, foreign or corrupt signer backup; independent anchor forbids rollback",
            ));
        }
        put(&self.primary, &serde_json::to_vec(&self.state)?)
    }
}
