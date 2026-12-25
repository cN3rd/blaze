use bstd::{
    hosting::Record,
    telemetry::{
        Exit, Level, Report, ReportOpts,
        advise::ProfileSummary,
        rpc::{
            ExecMode, ProcessMeta, RpcRequest, RpcResponse, StoredSnapshot, decode_request_in,
            decode_response_in, decode_snapshot_in, encode_request_in, encode_response_in, encode_snapshot_in,
        },
    },
};

#[test]
fn hosted_record_and_rpc_use_canonical_cbor() -> Result<(), Box<dyn std::error::Error>> {
    let heap = blaze_own::testing::heap();
    let alloc = heap.alloc();

    let record = Record::default();
    let record_bytes = record.write(alloc)?;
    assert_eq!(record_bytes.as_slice(), b"\x83\x6bbstd.record\x01\x80");
    assert_eq!(Record::read(&record_bytes)?, record);
    let mut overlong_record = vec![0x98, 3];
    overlong_record.extend_from_slice(&record_bytes[1..]);
    assert!(Record::read(&overlong_record).is_err());

    let request = RpcRequest::<blaze_own::Alloc<'_>>::Status;
    let request_bytes = encode_request_in(&request, alloc)?;
    assert_eq!(request_bytes.as_slice(), b"\x82\x01\x00");
    assert!(matches!(decode_request_in(&request_bytes, alloc)?, RpcRequest::Status));
    assert!(decode_request_in(&[0x98, 2, 1, 0], alloc).is_err());

    let response = RpcResponse::Error {
        code: 404,
        message: blaze_own::String::from_str_in("missing", alloc),
    };
    let response_bytes = encode_response_in(&response, alloc)?;
    assert!(matches!(
        decode_response_in(&response_bytes, alloc)?,
        RpcResponse::Error { code: 404, message } if message.as_str() == "missing"
    ));
    Ok(())
}

#[test]
fn persisted_telemetry_snapshot_is_canonical_and_round_trips() -> Result<(), Box<dyn std::error::Error>> {
    let heap = blaze_own::testing::heap();
    let alloc = heap.alloc();
    let snapshot = StoredSnapshot {
        id: 7,
        captured_unix_secs: 123,
        meta: ProcessMeta {
            pid: 42,
            program: blaze_own::String::from_str_in("compiler", alloc),
            mode: ExecMode::Jit,
            started_unix_secs: 120,
            uptime_ns: 300,
        },
        level: Level::Detail,
        sampler_enabled: false,
        summary: ProfileSummary::empty_in(alloc),
        advice: blaze_own::Vec::new_in(alloc),
    };
    let encoded = encode_snapshot_in(&snapshot, alloc)?;
    assert!(encoded.starts_with(b"\x88\x01"));
    let decoded = decode_snapshot_in(&encoded, alloc)?;
    assert_eq!(encode_snapshot_in(&decoded, alloc)?.as_slice(), encoded.as_slice());
    assert_eq!(decoded, snapshot);
    let mut overlong = vec![0x98, 8];
    overlong.extend_from_slice(&encoded[1..]);
    assert!(decode_snapshot_in(&overlong, alloc).is_err());
    Ok(())
}

#[test]
fn telemetry_encode_refusal_keeps_existing_output_intact() -> Result<(), bstd::telemetry::TelemetryError> {
    let heap = blaze_own::testing::heap();
    let alloc = heap.alloc();
    let mut report = Report::new(ReportOpts { level: Level::Detail, most_workers: 0 }, alloc)?;
    report.finish(Exit::Returned)?;

    let inline = blaze_own::Inline::<48>::new();
    let erased = blaze_own::Erased::new(&inline);
    let mut out = blaze_own::Vec::new_in(erased.handle());
    out.extend_from_slice(b"seed");
    assert!(report.encode_into(&mut out).is_err());
    assert_eq!(out.as_slice(), b"seed");
    Ok(())
}
