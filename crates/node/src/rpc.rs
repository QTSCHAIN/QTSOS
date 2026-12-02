//! Bootstrap transport, deliberately named RPC rather than claiming devp2p support.
use crate::{error, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{io::Read, time::Duration};
use url::Url;

pub trait BlockSource {
    fn chain_id(&mut self) -> Result<u64>;
    fn latest(&mut self) -> Result<u64>;
    fn raw_block(&mut self, number: u64) -> Result<Vec<u8>>;
}
pub struct RpcSource {
    client: Client,
    url: Url,
    id: u64,
    max_response: usize,
}
impl RpcSource {
    pub fn new(endpoint: &str, timeout: Duration, max_response: usize) -> Result<Self> {
        let url = Url::parse(endpoint).map_err(|_| error("invalid RPC URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || url.fragment().is_some()
        {
            return Err(error("RPC URL must be http(s) without a fragment"));
        }
        if timeout.is_zero() || !(1024..=1024 * 1024 * 1024).contains(&max_response) {
            return Err(error("invalid RPC resource limits"));
        }
        let client = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            url,
            id: 0,
            max_response,
        })
    }
    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id = self
            .id
            .checked_add(1)
            .ok_or_else(|| error("RPC request id exhausted"))?;
        let mut response = self
            .client
            .post(self.url.clone())
            .json(&json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .send()
            .map_err(|e| error(format!("RPC transport failed: {}", e.without_url())))?;
        if !response.status().is_success() {
            return Err(error(format!("RPC HTTP status {}", response.status())));
        }
        if response
            .content_length()
            .is_some_and(|n| n > self.max_response as u64)
        {
            return Err(error("RPC response exceeds configured byte limit"));
        }
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(self.max_response as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error("RPC response read failed"))?;
        if bytes.len() > self.max_response {
            return Err(error("RPC response exceeds configured byte limit"));
        }
        let body: Value =
            serde_json::from_slice(&bytes).map_err(|_| error("malformed JSON-RPC response"))?;
        if body.get("id").and_then(Value::as_u64) != Some(self.id)
            || body.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        {
            return Err(error("JSON-RPC version/id mismatch"));
        }
        if let Some(e) = body.get("error") {
            let code = e.get("code").and_then(Value::as_i64).unwrap_or(0);
            return Err(error(format!("RPC method {method} failed with code {code}; raw sync requires debug_getRawBlock on a trusted/local endpoint")));
        }
        body.get("result")
            .cloned()
            .filter(|v| !v.is_null())
            .ok_or_else(|| error("RPC result missing or null"))
    }
    fn numeric(&mut self, method: &str) -> Result<u64> {
        let value = self.request(method, json!([]))?;
        let number = qtsos_protocol::spec::quantity(&value)?;
        number
            .try_into()
            .map_err(|_| error("RPC quantity exceeds u64"))
    }
}
impl BlockSource for RpcSource {
    fn chain_id(&mut self) -> Result<u64> {
        self.numeric("eth_chainId")
    }
    fn latest(&mut self) -> Result<u64> {
        self.numeric("eth_blockNumber")
    }
    fn raw_block(&mut self, number: u64) -> Result<Vec<u8>> {
        let value = self.request("debug_getRawBlock", json!([format!("0x{number:x}")]))?;
        Ok(qtsos_protocol::decode_hex(
            value
                .as_str()
                .ok_or_else(|| error("raw block result must be hex"))?,
            self.max_response / 2,
        )?)
    }
}
