//! Bounded fixed-point access discovery using opcode hooks, independent of final EVM state.
use crate::{invalid, CallRequest, Error, Result, StateAt};
use qtsos_protocol::{keccak256, safe_rlp as r, Address, B256, U256};
use revm::{
    interpreter::{InstructionResult, Interpreter},
    Database, EvmContext, Inspector,
};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_ACCESS_LIST_ACCOUNTS: usize = 1024;
pub const MAX_ACCESS_LIST_STORAGE_KEYS: usize = 4096;
pub const MAX_ACCESS_LIST_ITERATIONS: usize = 8;
pub const MAX_ACCESS_LIST_GAS: u64 = 5_000_000;
pub const MAX_ACCESS_LIST_INPUT_BYTES: usize = 128 * 1024;
type Accesses = BTreeMap<Address, BTreeSet<B256>>;

#[derive(Debug)]
pub struct AccessListResult {
    pub access_list: Vec<(Address, Vec<B256>)>,
    pub gas_used: u64,
    pub error: Option<String>,
}

struct Tracer {
    accesses: Accesses,
    excluded: BTreeSet<Address>,
    slots: usize,
    exceeded: bool,
}
impl Tracer {
    fn new(seed: Accesses, excluded: BTreeSet<Address>) -> Self {
        let slots = seed.values().map(BTreeSet::len).sum();
        Self {
            accesses: seed,
            excluded,
            slots,
            exceeded: false,
        }
    }
    fn touch(&mut self, address: Address, slot: Option<B256>) {
        if slot.is_none() && self.excluded.contains(&address) {
            return;
        }
        if !self.accesses.contains_key(&address) && self.accesses.len() >= MAX_ACCESS_LIST_ACCOUNTS
        {
            self.exceeded = true;
            return;
        }
        let keys = self.accesses.entry(address).or_default();
        if let Some(slot) = slot {
            if !keys.contains(&slot) && self.slots >= MAX_ACCESS_LIST_STORAGE_KEYS {
                self.exceeded = true;
                return;
            }
            if keys.insert(slot) {
                self.slots += 1;
            }
        }
    }
}
impl<DB: Database> Inspector<DB> for Tracer {
    fn step(&mut self, interp: &mut Interpreter, _context: &mut EvmContext<DB>) {
        if !self.exceeded {
            let op = interp.current_opcode();
            match op {
                0x54 | 0x55 => {
                    if let Ok(slot) = interp.stack.peek(0) {
                        self.touch(
                            interp.contract.target_address,
                            Some(B256::from(slot.to_be_bytes::<32>())),
                        );
                    }
                }
                0x31 | 0x3b | 0x3c | 0x3f | 0xff | 0xf1 | 0xf2 | 0xf4 | 0xfa => {
                    let index = usize::from(matches!(op, 0xf1 | 0xf2 | 0xf4 | 0xfa));
                    if let Ok(word) = interp.stack.peek(index) {
                        self.touch(Address::from_slice(&word.to_be_bytes::<32>()[12..]), None);
                    }
                }
                _ => {}
            }
        }
        // A bounded failure is reported after the run; no artificial STOP result is returned.
        if self.exceeded {
            interp.instruction_result = InstructionResult::Stop;
        }
    }
}
fn as_list(accesses: &Accesses) -> Vec<(Address, Vec<B256>)> {
    accesses
        .iter()
        .map(|(address, keys)| (*address, keys.iter().copied().collect()))
        .collect()
}
fn exhausted() -> Error {
    Error::LimitExceeded("access list account or storage-key budget exceeded".into())
}

impl StateAt<'_> {
    /// Returns gas from an execution using exactly the returned list. Each pass starts from the
    /// same pinned state, including after revert. The result is not a promise of lower gas cost.
    pub fn create_access_list(
        &self,
        request: &CallRequest,
        nonce: Option<u64>,
    ) -> Result<AccessListResult> {
        if request.gas > MAX_ACCESS_LIST_GAS || request.input.len() > MAX_ACCESS_LIST_INPUT_BYTES {
            return Err(Error::LimitExceeded(
                "access list gas/input budget exceeded".into(),
            ));
        }
        if nonce == Some(u64::MAX) {
            return Err(invalid("simulation nonce cannot be incremented"));
        }
        if request.value
            > self
                .account_info(request.from)?
                .map(|a| a.balance)
                .unwrap_or_default()
        {
            return Err(invalid("insufficient funds for simulation value"));
        }
        if request.access_list.len() > MAX_ACCESS_LIST_ACCOUNTS
            || request
                .access_list
                .iter()
                .map(|(_, slots)| slots.len())
                .sum::<usize>()
                > MAX_ACCESS_LIST_STORAGE_KEYS
        {
            return Err(exhausted());
        }
        let sender_nonce = nonce.unwrap_or(
            self.account_info(request.from)?
                .map(|a| a.nonce)
                .unwrap_or(0),
        );
        let target = request.to.unwrap_or_else(|| {
            let digest = keccak256(r::list(&[
                r::bytes(request.from.as_slice()),
                r::number(sender_nonce),
            ]));
            Address::from_slice(&digest.as_slice()[12..])
        });
        // London has the nine Berlin-era precompiles; later fork profiles are not selected here.
        let mut excluded = (1..=9)
            .map(Address::with_last_byte)
            .collect::<BTreeSet<_>>();
        excluded.extend([request.from, target]);
        let mut tracer = Tracer::new(BTreeMap::new(), excluded.clone());
        for (address, slots) in &request.access_list {
            if slots.is_empty() {
                tracer.touch(*address, None);
            }
            for slot in slots {
                tracer.touch(*address, Some(*slot));
            }
        }
        if tracer.exceeded {
            return Err(exhausted());
        }
        let mut current = tracer.accesses;
        for _ in 0..MAX_ACCESS_LIST_ITERATIONS {
            let mut call = request.clone();
            call.access_list = as_list(&current);
            // Omitted fee fields use zero for access discovery; London BASEFEE remains the header value.
            call.gas_price = Some(call.gas_price.unwrap_or(U256::ZERO));
            let (result, tracer) =
                self.inspect_call(&call, nonce, Tracer::new(current.clone(), excluded.clone()))?;
            if tracer.exceeded {
                return Err(exhausted());
            }
            if tracer.accesses == current {
                return Ok(AccessListResult {
                    access_list: as_list(&current),
                    gas_used: result.gas_used,
                    error: result.error,
                });
            }
            current = tracer.accesses;
        }
        Err(Error::LimitExceeded(
            "access list did not converge within eight simulation passes".into(),
        ))
    }
}
