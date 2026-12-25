use blaze_own::testing::heap;
use bstd::spec::{RunSpec, SpecError};

#[test]
fn run_spec_json_and_digest_round_trip_without_reordering() -> Result<(), Box<dyn std::error::Error>> {
    let alloc = heap().shared();
    let spec = RunSpec::defaults(
        blaze_own::Vec::new_in(alloc),
        blaze_own::Vec::new_in(alloc),
        blaze_own::String::from_str_in("/work", alloc),
        alloc,
    );
    let json = spec.write(alloc);
    assert_eq!(
        json.as_str(),
        "{\"args\":[],\"dir\":\"/work\",\"env\":{},\"grants\":{},\"layers\":[],\"limits\":{\"memory\":null,\"time_ms\":null},\"provider\":\"real\",\"seed\":0,\"streams\":{\"stderr\":\"inherit\",\"stdin\":\"inherit\",\"stdout\":\"inherit\"},\"version\":1}"
    );
    let decoded = RunSpec::read(json.as_bytes(), alloc)?;
    assert_eq!(decoded.write(alloc), json);
    assert_eq!(decoded.digest(alloc), spec.digest(alloc));
    Ok(())
}

#[test]
fn run_spec_refuses_unknown_and_duplicate_keys() {
    let alloc = heap().shared();
    let duplicate = RunSpec::read(br#"{"version":1,"version":1}"#, alloc);
    assert!(matches!(duplicate, Err(SpecError::Duplicate { .. })));

    let unknown = RunSpec::read(
        br#"{"args":[],"dir":"/work","env":{},"grants":{},"layers":[],"limits":{},"provider":"real","seed":0,"streams":{"stdin":"inherit","stdout":"inherit","stderr":"inherit"},"version":1,"colour":"red"}"#,
        alloc,
    );
    let Err(SpecError::Shape(error)) = unknown else {
        panic!("unknown field should be rejected");
    };
    assert!(error.to_string().contains("unknown field \"colour\""));
}
