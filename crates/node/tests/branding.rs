#![allow(clippy::unwrap_used)]
use serde_json::Value;
use std::process::Command;

fn output(args: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn capabilities_brand_the_engine_and_preserve_existing_feature_keys() {
    let value: Value = serde_json::from_str(&output(&["capabilities"])).unwrap();
    assert_eq!(value["consensus"], "ShieldBFT");
    assert_eq!(
        value["storage"]["bonsai_import_tools"],
        cfg!(feature = "storage-import")
    );
    assert_eq!(
        value["consensus_implementation"],
        qtsos_node::CONSENSUS_IMPLEMENTATION
    );
    for field in ["consensus_implementation", "execution"] {
        let text = value[field].as_str().unwrap().to_lowercase();
        assert!(
            !text.contains("qbft") && !text.contains("besu"),
            "{field}: {text}"
        );
    }
    assert_eq!(value["services"]["qbft_vote_rpc"], true);
    assert_eq!(value["validation"]["qbft_commit_certificates"], true);
    assert_eq!(value["post_quantum_implemented"], false);
    assert_eq!(value["ai_security_claim"], false);
}

#[test]
fn public_command_help_displays_shieldbft_with_hidden_legacy_aliases() {
    let help = output(&["--help"]);
    assert!(help.contains("ShieldBFT") && help.contains("shieldbft"));
    assert!(!help.contains("London/QBFT"));
    for command in ["run", "sync", "sync-rpc", "shieldbft", "qbft"] {
        let help = output(&[command, "--help"]);
        assert!(!help.to_lowercase().contains("qbft"), "{command}: {help}");
    }
    let help = output(&["run", "--help"]);
    assert!(help.contains("--shieldbft-vote-rpc"));
    assert!(output(&["shieldbft", "validators", "--help"]).contains("qtsos shieldbft validators"));
}
