//! Node-scoped polling cursors. The chain/pool lock linearizes installation, admission and polling.
use super::{arg, number, queries::LogFilter, string, RpcError, RpcResult};
use crate::rpc_types as model;
use qtsos_chain::Chain;
use qtsos_protocol::{B256, U256};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

pub const MAX_CRITERIA_BYTES: usize = 16 * 1024;
pub const MAX_QUERY_BLOCKS: u64 = 2048;
pub const MAX_RESULTS: usize = 4096;

#[derive(Clone, Debug)]
pub struct FilterConfig {
    pub max_filters: usize,
    pub idle_timeout: Duration,
    pub pending_events: usize,
    pub max_result_bytes: usize,
}
impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            max_filters: 1024,
            idle_timeout: Duration::from_secs(300),
            pending_events: 8192,
            max_result_bytes: 4 * 1024 * 1024,
        }
    }
}
impl FilterConfig {
    pub(crate) fn validate(&self) -> crate::Result<()> {
        if !(1..=4096).contains(&self.max_filters)
            || self.idle_timeout.is_zero()
            || self.idle_timeout > Duration::from_secs(3600)
            || !(1..=65536).contains(&self.pending_events)
            || !(1024..=8 * 1024 * 1024).contains(&self.max_result_bytes)
        {
            return Err(crate::error("invalid polling filter resource limits"));
        }
        Ok(())
    }
    pub fn limits(&self) -> Value {
        json!({"maxFilters":self.max_filters,"idleTimeoutMillis":self.idle_timeout.as_millis() as u64,
            "pendingEvents":self.pending_events,"maxResultBytes":self.max_result_bytes,
            "maxCriteriaBytes":MAX_CRITERIA_BYTES,"maxQueryBlocks":MAX_QUERY_BLOCKS,"maxResults":MAX_RESULTS})
    }
}

enum Bound {
    Latest,
    Number(u64),
}
impl Bound {
    fn parse(value: Option<&Value>, chain: &Chain) -> RpcResult<Self> {
        match value {
            None => Ok(Self::Latest),
            Some(value) if matches!(value.as_str(), Some("latest" | "safe" | "finalized")) => {
                Ok(Self::Latest)
            }
            Some(value) => Ok(Self::Number(number(value, chain)?)),
        }
    }
    fn resolve(&self, head: u64) -> u64 {
        match self {
            Self::Latest => head,
            Self::Number(n) => *n,
        }
    }
}
struct LogSpec {
    matcher: LogFilter,
    from: Bound,
    to: Bound,
    live_from: u64,
}
impl LogSpec {
    fn parse(value: &Value, chain: &Chain) -> RpcResult<Self> {
        let object = value.as_object().ok_or_else(RpcError::params)?;
        if serde_json::to_vec(value)
            .map_err(|_| RpcError::params())?
            .len()
            > MAX_CRITERIA_BYTES
        {
            return Err(limit("filter criteria byte limit exceeded"));
        }
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "fromBlock" | "toBlock" | "address" | "topics"))
        {
            return Err(RpcError::params());
        }
        let from = Bound::parse(object.get("fromBlock"), chain)?;
        let to = Bound::parse(object.get("toBlock"), chain)?;
        if matches!((&from,&to),(Bound::Number(a),Bound::Number(b)) if a>b) {
            return Err(RpcError::params());
        }
        Ok(Self {
            matcher: LogFilter::parse(value)?,
            live_from: from.resolve(chain.head().number),
            from,
            to,
        })
    }
}
enum Kind {
    Logs { spec: LogSpec, next: u128 },
    Blocks { next: u128 },
    Pending { sequence: u128 },
}
struct Entry {
    kind: Kind,
    touched: Instant,
}
pub(crate) struct Filters {
    config: FilterConfig,
    entries: BTreeMap<U256, Entry>,
    pending: VecDeque<(u128, B256)>,
    sequence: u128,
    evicted: u128,
    pending_failed: bool,
}
fn limit(message: &str) -> RpcError {
    RpcError::new(-32005, message)
}
fn id(value: &Value) -> RpcResult<U256> {
    let digits = string(value)?
        .strip_prefix("0x")
        .ok_or_else(RpcError::params)?;
    if digits.is_empty() || digits.len() > 64 || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(RpcError::params());
    }
    U256::from_str_radix(digits, 16).map_err(|_| RpcError::params())
}
fn push(output: &mut Vec<Value>, value: Value, bytes: &mut usize, max: usize) -> RpcResult<()> {
    let size = serde_json::to_vec(&value)
        .map_err(|_| RpcError::new(-32603, "filter result encoding failed"))?
        .len();
    let total = bytes
        .checked_add(size)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| limit("filter result byte limit exceeded"))?;
    if output.len() >= MAX_RESULTS || total > max {
        return Err(limit(
            "filter result limit exceeded; recreate the filter and recover with bounded log/block or transaction-pool queries",
        ));
    }
    *bytes = total;
    output.push(value);
    Ok(())
}
fn logs(
    chain: &Chain,
    spec: &LogSpec,
    first: u128,
    last: u64,
    max_bytes: usize,
) -> RpcResult<Vec<Value>> {
    if first > u128::from(last) {
        return Ok(vec![]);
    }
    let first = u64::try_from(first).map_err(|_| RpcError::params())?;
    if last - first >= MAX_QUERY_BLOCKS {
        return Err(limit(
            "filter scan exceeds 2048 blocks; recover with bounded historical queries",
        ));
    }
    let mut output = Vec::new();
    let mut bytes = 2;
    for height in first..=last {
        let block = chain.block(height)?;
        for log in model::bounded_logs(chain, &block, max_bytes, MAX_RESULTS)? {
            if spec.matcher.matches(&log)? {
                push(&mut output, log, &mut bytes, max_bytes)?;
            }
        }
    }
    Ok(output)
}
impl Filters {
    pub(crate) fn new(config: FilterConfig) -> Self {
        Self {
            config,
            entries: BTreeMap::new(),
            pending: VecDeque::new(),
            sequence: 0,
            evicted: 0,
            pending_failed: false,
        }
    }
    pub(crate) fn expire(&mut self, now: Instant) {
        self.entries.retain(|_, entry| {
            now.saturating_duration_since(entry.touched) < self.config.idle_timeout
        });
    }
    /// Admission never waits for a filter, and never silently advances an overrun reader.
    pub(crate) fn record_pending(&mut self, hash: B256) {
        let Some(sequence) = self.sequence.checked_add(1) else {
            self.pending_failed = true;
            self.pending.clear();
            return;
        };
        self.sequence = sequence;
        self.pending.push_back((sequence, hash));
        while self.pending.len() > self.config.pending_events {
            if let Some((sequence, _)) = self.pending.pop_front() {
                self.evicted = sequence;
            }
        }
    }
    pub(crate) fn status(&mut self) -> Value {
        self.expire(Instant::now());
        json!({"active":self.entries.len(),"logs":self.entries.values().filter(|e|matches!(e.kind,Kind::Logs{..})).count(),
            "blocks":self.entries.values().filter(|e|matches!(e.kind,Kind::Blocks{..})).count(),
            "pending":self.entries.values().filter(|e|matches!(e.kind,Kind::Pending{..})).count(),
            "pendingHistoryEvents":self.pending.len(),"pendingHistoryAvailable":!self.pending_failed,"limits":self.config.limits()})
    }
    pub(super) fn execute(
        &mut self,
        method: &str,
        params: &[Value],
        chain: &Chain,
        reply: bool,
    ) -> RpcResult<Value> {
        self.execute_at(method, params, chain, reply, Instant::now())
    }
    fn execute_at(
        &mut self,
        method: &str,
        params: &[Value],
        chain: &Chain,
        reply: bool,
        now: Instant,
    ) -> RpcResult<Value> {
        self.expire(now);
        match method {
            "eth_newFilter" | "eth_newBlockFilter" | "eth_newPendingTransactionFilter" => {
                let next = u128::from(chain.head().number) + 1;
                let kind = match method {
                    "eth_newFilter" => Kind::Logs {
                        spec: LogSpec::parse(arg(params, 0)?, chain)?,
                        next,
                    },
                    "eth_newBlockFilter" => Kind::Blocks { next },
                    _ => {
                        if self.pending_failed {
                            return Err(limit(
                                "pending filter history is unavailable; restart the node",
                            ));
                        }
                        Kind::Pending {
                            sequence: self.sequence,
                        }
                    }
                };
                if !reply {
                    return Ok(Value::Null);
                }
                if self.entries.len() >= self.config.max_filters {
                    return Err(limit("active filter limit exceeded"));
                }
                let key = loop {
                    let key = U256::from_be_slice(&rand::random::<[u8; 16]>());
                    if key != U256::ZERO && !self.entries.contains_key(&key) {
                        break key;
                    }
                };
                self.entries.insert(key, Entry { kind, touched: now });
                Ok(model::quantity(key))
            }
            "eth_uninstallFilter" => {
                Ok(json!(self.entries.remove(&id(arg(params, 0)?)?).is_some()))
            }
            "eth_getFilterChanges" | "eth_getFilterLogs" => {
                let key = id(arg(params, 0)?)?;
                let entry = self
                    .entries
                    .get_mut(&key)
                    .ok_or_else(|| RpcError::new(-32000, "filter not found or expired"))?;
                entry.touched = now;
                let head = chain.head().number;
                if method == "eth_getFilterLogs" {
                    let Kind::Logs { spec, .. } = &entry.kind else {
                        return Err(RpcError::new(-32000, "filter is not a log filter"));
                    };
                    let first = spec.from.resolve(head);
                    let last = spec.to.resolve(head);
                    if first > head || last > head || first > last {
                        return Err(RpcError::params());
                    }
                    return Ok(json!(logs(
                        chain,
                        spec,
                        u128::from(first),
                        last,
                        self.config.max_result_bytes
                    )?));
                }
                let values = match &mut entry.kind {
                    Kind::Logs { spec, next } => {
                        let first = (*next).max(u128::from(spec.live_from));
                        let last = head.min(spec.to.resolve(head));
                        let output = logs(chain, spec, first, last, self.config.max_result_bytes)?;
                        *next = u128::from(head) + 1;
                        output
                    }
                    Kind::Blocks { next } => {
                        let mut output = Vec::new();
                        let mut bytes = 2;
                        if *next <= u128::from(head) {
                            let first = u64::try_from(*next).map_err(|_| RpcError::params())?;
                            if head - first >= MAX_QUERY_BLOCKS {
                                return Err(limit("filter scan exceeds 2048 blocks; recover with bounded historical queries"));
                            }
                            for height in first..=head {
                                push(
                                    &mut output,
                                    json!(chain.block(height)?.header.hash()?),
                                    &mut bytes,
                                    self.config.max_result_bytes,
                                )?;
                            }
                        }
                        *next = u128::from(head) + 1;
                        output
                    }
                    Kind::Pending { sequence } => {
                        if self.pending_failed || *sequence < self.evicted {
                            return Err(limit("pending filter history overrun; recreate the filter and reconcile the transaction pool"));
                        }
                        let mut output = Vec::new();
                        let mut bytes = 2;
                        for (_, hash) in self.pending.iter().filter(|(n, _)| n > sequence) {
                            push(
                                &mut output,
                                json!(hash),
                                &mut bytes,
                                self.config.max_result_bytes,
                            )?;
                        }
                        *sequence = self.sequence;
                        output
                    }
                };
                Ok(json!(values))
            }
            _ => Err(RpcError::new(-32601, "method not found")),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn chain(root: &std::path::Path) -> Chain {
        Chain::open(
            root,
            crate::test_support::spec(&crate::test_support::keys(5)),
        )
        .unwrap()
    }
    #[test]
    fn pending_overrun_is_explicit_expiry_reclaims_quota_and_notifications_do_not_allocate() {
        let root = tempfile::tempdir().unwrap();
        let chain = chain(root.path());
        let now = Instant::now();
        let mut filters = Filters::new(FilterConfig {
            max_filters: 1,
            idle_timeout: Duration::from_secs(10),
            pending_events: 2,
            ..FilterConfig::default()
        });
        let key = filters
            .execute_at("eth_newPendingTransactionFilter", &[], &chain, true, now)
            .unwrap();
        assert_eq!(
            filters
                .execute_at("eth_newBlockFilter", &[], &chain, true, now)
                .unwrap_err()
                .code,
            -32005
        );
        filters.record_pending(B256::with_last_byte(1));
        assert_eq!(
            filters
                .execute_at(
                    "eth_getFilterChanges",
                    std::slice::from_ref(&key),
                    &chain,
                    true,
                    now
                )
                .unwrap(),
            json!([B256::with_last_byte(1)])
        );
        assert_eq!(
            filters
                .execute_at(
                    "eth_getFilterChanges",
                    std::slice::from_ref(&key),
                    &chain,
                    true,
                    now
                )
                .unwrap(),
            json!([])
        );
        for n in 2..=4 {
            filters.record_pending(B256::with_last_byte(n));
        }
        for _ in 0..2 {
            assert_eq!(
                filters
                    .execute_at(
                        "eth_getFilterChanges",
                        std::slice::from_ref(&key),
                        &chain,
                        true,
                        now
                    )
                    .unwrap_err()
                    .code,
                -32005
            );
        }
        assert_eq!(
            filters
                .execute_at(
                    "eth_uninstallFilter",
                    std::slice::from_ref(&key),
                    &chain,
                    true,
                    now
                )
                .unwrap(),
            true
        );
        assert_eq!(
            filters
                .execute_at("eth_uninstallFilter", &[key], &chain, true, now)
                .unwrap(),
            false
        );
        for _ in 0..100 {
            filters
                .execute_at("eth_newBlockFilter", &[], &chain, false, now)
                .unwrap();
        }
        let key = filters
            .execute_at("eth_newBlockFilter", &[], &chain, true, now)
            .unwrap();
        filters
            .execute_at(
                "eth_getFilterChanges",
                std::slice::from_ref(&key),
                &chain,
                true,
                now + Duration::from_secs(9),
            )
            .unwrap();
        assert!(filters
            .execute_at(
                "eth_getFilterChanges",
                std::slice::from_ref(&key),
                &chain,
                true,
                now + Duration::from_secs(18)
            )
            .is_ok());
        assert_eq!(
            filters
                .execute_at(
                    "eth_getFilterChanges",
                    &[key],
                    &chain,
                    true,
                    now + Duration::from_secs(28)
                )
                .unwrap_err()
                .code,
            -32000
        );
        assert!(filters
            .execute_at(
                "eth_newBlockFilter",
                &[],
                &chain,
                true,
                now + Duration::from_secs(28)
            )
            .is_ok());
    }
    #[test]
    fn oversized_results_do_not_advance_cursor_or_break_other_filters() {
        let root = tempfile::tempdir().unwrap();
        let chain = chain(root.path());
        let now = Instant::now();
        let mut filters = Filters::new(FilterConfig {
            max_result_bytes: 1024,
            ..FilterConfig::default()
        });
        let key = filters
            .execute_at("eth_newPendingTransactionFilter", &[], &chain, true, now)
            .unwrap();
        for n in 0..20 {
            filters.record_pending(B256::with_last_byte(n));
        }
        for _ in 0..2 {
            assert_eq!(
                filters
                    .execute_at(
                        "eth_getFilterChanges",
                        std::slice::from_ref(&key),
                        &chain,
                        true,
                        now
                    )
                    .unwrap_err()
                    .code,
                -32005
            );
        }
        let healthy = filters
            .execute_at("eth_newPendingTransactionFilter", &[], &chain, true, now)
            .unwrap();
        assert_eq!(
            filters
                .execute_at(
                    "eth_getFilterChanges",
                    std::slice::from_ref(&healthy),
                    &chain,
                    true,
                    now
                )
                .unwrap(),
            json!([])
        );
        filters.record_pending(B256::with_last_byte(99));
        assert_eq!(
            filters
                .execute_at("eth_getFilterChanges", &[healthy], &chain, true, now)
                .unwrap(),
            json!([B256::with_last_byte(99)])
        );
    }
    #[test]
    fn invalid_criteria_and_configuration_fail_without_allocating() {
        let root = tempfile::tempdir().unwrap();
        let chain = chain(root.path());
        let now = Instant::now();
        let mut filters = Filters::new(FilterConfig {
            max_filters: 1,
            ..FilterConfig::default()
        });
        for value in [
            json!({"blockHash":B256::ZERO}),
            json!({"unknown":1}),
            json!({"fromBlock":"0x2","toBlock":"0x1"}),
            json!({"topics":[false]}),
        ] {
            assert_eq!(
                filters
                    .execute_at("eth_newFilter", &[value], &chain, true, now)
                    .unwrap_err()
                    .code,
                -32602
            );
        }
        assert_eq!(
            filters
                .execute_at(
                    "eth_newFilter",
                    &[json!({"fromBlock":"pending"})],
                    &chain,
                    true,
                    now
                )
                .unwrap_err()
                .code,
            -32001
        );
        assert_eq!(
            filters
                .execute_at(
                    "eth_newFilter",
                    &[json!({"address":vec!["0x0000000000000000000000000000000000000000";500]})],
                    &chain,
                    true,
                    now
                )
                .unwrap_err()
                .code,
            -32005
        );
        assert!(filters
            .execute_at("eth_newFilter", &[json!({})], &chain, true, now)
            .is_ok());
        assert!(FilterConfig {
            max_filters: 0,
            ..FilterConfig::default()
        }
        .validate()
        .is_err());
        assert!(FilterConfig {
            idle_timeout: Duration::ZERO,
            ..FilterConfig::default()
        }
        .validate()
        .is_err());
        assert!(FilterConfig {
            pending_events: 0,
            ..FilterConfig::default()
        }
        .validate()
        .is_err());
        assert!(FilterConfig {
            max_result_bytes: 1023,
            ..FilterConfig::default()
        }
        .validate()
        .is_err());
    }
    #[test]
    fn exhausted_pending_sequence_fails_closed_while_block_filters_remain_usable() {
        let root = tempfile::tempdir().unwrap();
        let chain = chain(root.path());
        let mut filters = Filters::new(FilterConfig::default());
        filters.sequence = u128::MAX;
        filters.record_pending(B256::ZERO);
        assert_eq!(
            filters
                .execute("eth_newPendingTransactionFilter", &[], &chain, true)
                .unwrap_err()
                .code,
            -32005
        );
        assert!(filters
            .execute("eth_newBlockFilter", &[], &chain, true)
            .is_ok());
    }
}
