use bstd::jwt::{Alg, JwtLimits, VerifyOpts, sign_hs256_in, verify_hs256_in};

#[test]
fn jwt_accepts_serde_claims_and_signs_sorted_keys() -> Result<(), Box<dyn std::error::Error>> {
    let heap = blaze_own::testing::heap();
    let alloc = heap.alloc();
    let mut left = serde_json::Map::new();
    left.insert("sub".into(), serde_json::json!("agent"));
    left.insert("exp".into(), serde_json::json!(1000));
    let mut right = serde_json::Map::new();
    right.insert("exp".into(), serde_json::json!(1000));
    right.insert("sub".into(), serde_json::json!("agent"));

    let token = sign_hs256_in(&serde_json::Value::Object(left), None, b"key", alloc)?;
    let reordered = sign_hs256_in(&serde_json::Value::Object(right), None, b"key", alloc)?;
    assert_eq!(token, reordered);

    let verified = verify_hs256_in(token.as_str(), b"key", VerifyOpts {
        alg: Alg::Hs256,
        now_unix_secs: Some(999),
        leeway_secs: 0,
        require_exp: true,
        limits: JwtLimits::USUAL,
    }, alloc)?;
    assert_eq!(verified.sub(), Some("agent"));
    assert_eq!(verified.claims.get("exp").and_then(serde_json::Value::as_i64), Some(1000));

    let mut nested = serde_json::Value::Null;
    for _ in 0..65 {
        nested = serde_json::Value::Array(vec![nested]);
    }
    assert!(sign_hs256_in(&serde_json::json!({"nested": nested}), None, b"key", alloc).is_err());
    Ok(())
}
