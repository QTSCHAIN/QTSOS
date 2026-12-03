//! Machine-readable support declarations also enforce request arity on HTTP and WebSocket.
use serde_json::Value;
use std::sync::OnceLock;

fn catalog() -> &'static Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG.get_or_init(|| {
        // Compile-time embedded project data; validity is checked by the catalog tests.
        #[allow(clippy::expect_used)]
        serde_json::from_str(include_str!("rpc-compatibility.json")).expect("valid RPC catalog")
    })
}

pub fn matrix() -> Value {
    catalog().clone()
}

pub(crate) fn arity(method: &str) -> Option<(usize, usize)> {
    catalog()["methods"]
        .as_array()?
        .iter()
        .find(|entry| entry["method"] == method && entry["status"] != "unsupported")
        .and_then(|entry| {
            Some((
                entry["minParams"].as_u64()? as usize,
                entry["maxParams"].as_u64()? as usize,
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_matches_dispatch_and_documents_partial_support() {
        let source = concat!(
            include_str!("server.rs"),
            include_str!("server/websocket.rs"),
            include_str!("server/filters.rs")
        );
        let matrix = matrix();
        let mut names = std::collections::BTreeSet::new();
        #[allow(clippy::unwrap_used)]
        for entry in matrix["methods"].as_array().unwrap() {
            let name = entry["method"].as_str().unwrap();
            assert!(names.insert(name));
            if entry["status"] != "unsupported" {
                assert!(
                    source.contains(&format!("\"{name}\"")),
                    "missing dispatch: {name}"
                );
                let (min, max) = arity(name).unwrap();
                assert!(min <= max);
            } else {
                assert_eq!(arity(name), None);
            }
        }
        // Every dispatch branch must be described, including the WebSocket-only methods.
        for quoted in source.split('"').skip(1).step_by(2) {
            if quoted != "eth_subscription"
                && !source.contains(&format!(".starts_with(\"{quoted}\")"))
                && (quoted.starts_with("eth_")
                    || quoted.starts_with("qtsos_")
                    || quoted.starts_with("qbft_")
                    || quoted.starts_with("net_")
                    || quoted.starts_with("web3_")
                    || quoted.starts_with("txpool_")
                    || quoted == "rpc_modules")
            {
                assert!(names.contains(quoted), "undocumented method: {quoted}");
            }
        }
        assert_eq!(matrix["fullEthereumRpc"], false);
    }
}
