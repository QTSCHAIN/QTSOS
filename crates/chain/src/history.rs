//! A bounded, persisted set of canonical post-block states. Readers cannot outlive the chain lock.
use crate::{invalid, store::HistoryPolicy, Account, Chain, Error, Result, StateAccount};
use qtsos_protocol::{Address, Header, U256};
use serde::Serialize;
use std::borrow::Cow;

pub const MAX_HISTORY_WINDOW: u64 = 100_000;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateHistoryInfo {
    pub window_blocks: u64,
    pub earliest_available_block: u64,
    pub latest_available_block: u64,
    pub available_states: u64,
    pub storage_version: u32,
    pub legacy_client_compatible: bool,
}

pub struct StateAt<'a> {
    pub(crate) chain: &'a Chain,
    pub(crate) header: Cow<'a, Header>,
}

impl Chain {
    pub fn state_history(&self) -> StateHistoryInfo {
        let (window, earliest) = self
            .metadata
            .state_history
            .as_ref()
            .map(|p| (p.window, p.earliest))
            .unwrap_or((1, self.head.number));
        StateHistoryInfo {
            window_blocks: window,
            earliest_available_block: earliest,
            latest_available_block: self.head.number,
            available_states: self.head.number - earliest + 1,
            storage_version: self.metadata.version,
            legacy_client_compatible: self.metadata.version == 2,
        }
    }

    /// Growing never resurrects previously discarded states. A one-state window restores v2.
    pub fn configure_state_history(&mut self, window: u64) -> Result<StateHistoryInfo> {
        self.ensure_signing_state_healthy()?;
        if !(1..=MAX_HISTORY_WINDOW).contains(&window) {
            return Err(invalid(format!(
                "state history window must be 1..={MAX_HISTORY_WINDOW}"
            )));
        }
        let current = self.state_history();
        if current.window_blocks == window {
            return Ok(current);
        }
        self.store.validate_root(self.head.state_root)?;
        let mut meta = self.metadata.clone();
        meta.version = if self
            .spec()
            .hybrid
            .as_ref()
            .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            if window == 1 {
                6
            } else {
                7
            }
        } else if self.spec().hybrid.is_some() {
            if window == 1 {
                4
            } else {
                5
            }
        } else if window == 1 {
            2
        } else {
            3
        };
        meta.state_history = (window > 1).then_some(HistoryPolicy {
            window,
            earliest: current
                .earliest_available_block
                .max(self.head.number.saturating_sub(window - 1)),
        });
        if let Err(error) = self.store.update_metadata(&meta) {
            self.poisoned = true;
            return Err(error);
        }
        self.metadata = meta;
        Ok(self.state_history())
    }

    pub fn state_at(&self, number: u64) -> Result<StateAt<'_>> {
        self.ensure_signing_state_healthy()?;
        let info = self.state_history();
        if number < info.earliest_available_block || number > info.latest_available_block {
            return Err(Error::StateUnavailable {
                requested: number,
                earliest: info.earliest_available_block,
                latest: info.latest_available_block,
            });
        }
        let header = if number == self.head.number {
            Cow::Borrowed(&self.head)
        } else {
            Cow::Owned(self.block(number)?.header)
        };
        self.store.validate_root(header.state_root)?;
        Ok(StateAt {
            chain: self,
            header,
        })
    }
}

impl StateAt<'_> {
    pub fn header(&self) -> &Header {
        &self.header
    }
    pub fn account(&self, address: Address) -> Result<Option<Account>> {
        self.chain.store.account(self.header.state_root, address)
    }
    pub fn account_info(&self, address: Address) -> Result<Option<StateAccount>> {
        self.chain
            .store
            .account_info(self.header.state_root, address)
    }
    pub fn code(&self, address: Address) -> Result<Vec<u8>> {
        self.account_info(address)?
            .map(|a| self.chain.store.code(a.code_hash))
            .transpose()
            .map(|code| code.unwrap_or_default())
    }
    pub fn storage(&self, address: Address, slot: U256) -> Result<U256> {
        let root = self
            .account_info(address)?
            .map(|a| a.storage_root)
            .unwrap_or_else(crate::trie_state::empty_root);
        self.chain.store.storage_at(root, slot)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::test_support as common;

    #[test]
    fn malformed_retention_metadata_is_rejected_before_writer_open() {
        for (version, policy) in [
            (3, None),
            (
                2,
                Some(HistoryPolicy {
                    window: 2,
                    earliest: 0,
                }),
            ),
            (
                3,
                Some(HistoryPolicy {
                    window: 1,
                    earliest: 0,
                }),
            ),
            (
                3,
                Some(HistoryPolicy {
                    window: 100001,
                    earliest: 0,
                }),
            ),
            (
                3,
                Some(HistoryPolicy {
                    window: 2,
                    earliest: 1,
                }),
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let spec = common::spec(&common::keys(5));
            let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
            chain.metadata.version = version;
            chain.metadata.state_history = policy;
            chain.store.update_metadata(&chain.metadata).unwrap();
            drop(chain);
            assert!(Chain::open(root.path(), spec).is_err());
        }
    }
}
