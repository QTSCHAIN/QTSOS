#![allow(clippy::unwrap_used)]
use qtsos_protocol::{decode_hex, keccak256, safe_rlp as r, transaction::SignedTransaction, U256};

#[test]
fn eip155_official_signed_transaction_and_wrong_chain() {
    // Literal from https://eips.ethereum.org/EIPS/eip-155#example .
    let raw=decode_hex("0xf86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83",1024).unwrap();
    let tx = SignedTransaction::decode(&raw, 1).unwrap();
    assert_eq!(
        tx.signer.to_string().to_lowercase(),
        "0x9d8a62f656a8d1615c1294fd71e9cfb3e4855a4f"
    );
    assert_eq!(tx.nonce, 9);
    assert_eq!(tx.gas_limit, 21000);
    assert_eq!(tx.kind, 0);
    assert!(SignedTransaction::decode(&raw, 88868).is_err());
}

#[test]
fn signatures_reject_high_s_zero_scalars_and_noncanonical_integers() {
    let raw=decode_hex("0xf86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83",1024).unwrap();
    let root = r::decode(&raw).unwrap();
    let f = root.list().unwrap();
    let original = f.iter().map(|v| v.raw.to_vec()).collect::<Vec<_>>();
    let mut high = original.clone();
    let order = U256::from_str_radix(
        "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141",
        16,
    )
    .unwrap();
    high[8] = r::uint(order - f[8].uint().unwrap());
    high[6] = r::number(38);
    assert!(SignedTransaction::decode(&r::list(&high), 1)
        .unwrap_err()
        .to_string()
        .contains("high-S"));
    let mut zero = original.clone();
    zero[7] = r::number(0);
    assert!(SignedTransaction::decode(&r::list(&zero), 1).is_err());
    let mut malformed = original.clone();
    malformed[2] = r::bytes(&[0, 0x52, 0x08]);
    assert!(SignedTransaction::decode(&r::list(&malformed), 1).is_err());
    let mut invalid_v = original;
    invalid_v[6] = r::number(1);
    assert!(SignedTransaction::decode(&r::list(&invalid_v), 1).is_err());
}

#[test]
fn unprotected_legacy_transaction_remains_valid_for_historical_compatibility() {
    let key = k256::ecdsa::SigningKey::from_slice(&[0x46; 32]).unwrap();
    let mut fields = vec![
        r::number(0),
        r::number(2_000_000_000),
        r::number(21000),
        r::bytes(&[0x35; 20]),
        r::number(1),
        r::bytes(&[]),
    ];
    let (sig, id) = key
        .sign_prehash_recoverable(keccak256(r::list(&fields)).as_slice())
        .unwrap();
    fields.extend([
        r::number(27 + u64::from(id.to_byte())),
        r::uint(U256::from_be_slice(&sig.to_bytes()[..32])),
        r::uint(U256::from_be_slice(&sig.to_bytes()[32..])),
    ]);
    let tx = SignedTransaction::decode(&r::list(&fields), 88868).unwrap();
    assert_eq!(tx.chain_id, None);
    assert_eq!(
        tx.signer.to_string().to_lowercase(),
        "0x9d8a62f656a8d1615c1294fd71e9cfb3e4855a4f"
    );
}
