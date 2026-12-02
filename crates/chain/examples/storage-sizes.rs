//! Offline read-only storage accounting, separate from ordinary node startup.
use std::{collections::BTreeMap, path::PathBuf};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("provide QTSOS chain directory")?,
    );
    let temporary = tempfile::tempdir()?;
    let mut options = rocksdb::Options::default();
    options.set_db_log_dir(temporary.path());
    let db = rocksdb::DB::open_for_read_only(&options, root.join("chain.db"), false)?;
    let raw = db.get(b"qtsos:metadata")?.ok_or("QTSOS metadata missing")?;
    let metadata: serde_json::Value = serde_json::from_slice(&raw)?;
    if metadata["format"] != "QTSOS_CHAIN" {
        return Err("not a QTSOS database".into());
    }
    let mut sizes = BTreeMap::<String, (u64, u64)>::new();
    for row in db.iterator(rocksdb::IteratorMode::Start) {
        let (key, value) = row?;
        let kind = match key.first() {
            Some(b'a') => "legacy_accounts",
            Some(b'b') => "blocks",
            Some(b'c') => "code",
            Some(b'h') => "block_index",
            Some(b'n') => "trie_nodes",
            Some(b'p') => "address_preimages",
            Some(b'r') => "receipts",
            Some(b's') => "slot_preimages",
            Some(b't') => "transaction_index",
            _ => "metadata",
        };
        let entry = sizes.entry(kind.into()).or_default();
        entry.0 += 1;
        entry.1 += (key.len() + value.len()) as u64;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &serde_json::json!({"height":metadata["head_number"],"accounts":metadata["account_count"],"logicalKeyValueBytes":sizes,"sstBytes":db.property_int_value("rocksdb.total-sst-files-size")?,"liveDataBytesEstimate":db.property_int_value("rocksdb.estimate-live-data-size")?,"note":"Logical bytes are uncompressed; SST and filesystem bytes differ."})
        )?
    );
    Ok(())
}
