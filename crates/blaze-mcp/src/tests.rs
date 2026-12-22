//! Comprehensive unit tests for `blaze-mcp`:
//! - zero-stored-allocator layout proofs and leak-checked `Counting` + `DropWith`,
//! - `initialize`, `notifications/initialized`, `ping`, `tools/list` (exact 2 tools),
//! - `tools/call` for `blaze_eval` and `blaze_rpc` (zero schema drift via `Request::from_value`),
//! - strict JSON-RPC 2.0 envelope validation & error codes (`-32700`..`-32603`),
//! - oversized frame refusal (`> MAX_MESSAGE_BYTES`),
//! - deterministic `encode_tool_result_in` and `encode_error_in`.

use blaze_own::cap::StringCompat;
use core::mem::size_of;

use blaze_api::{CompileMode, DiagnosticSeverity, Request, Response, ResponseError, Target};
use blaze_data::{Int, ToValue, Value};
use blaze_json::{Limits as JsonLimits, read_in};
use blaze_own::cap::{CompactString, CompactVec};
use blaze_own::testing::{Counting, TestHeap};
use blaze_own::{
    Alloc, DropWith, Erased, LinearGuard, String as DataString, Vec as DataVec,
};
use blaze_repl::{EvalResponse, ReplEdition};

use crate::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, MAX_MESSAGE_BYTES,
    McpCore, PROTOCOL_VERSION, RequestId, SERVER_NAME, Step, encode_error_in, encode_result_in,
    encode_tool_result_in, format_eval_summary_in, format_rpc_summary_in,
    parse_blaze_diagnostics, resolve_blaze_home_dir,
};

#[test]
fn zero_stored_allocator_layout_proof() {
    assert_eq!(size_of::<RequestId>(), 24);
}

#[test]
fn initialize_notification_and_ping_lifecycle() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::with_version("0.9.0-test");
        assert!(!core.is_initialized());
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":42}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("protocolVersion"),
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","method":"initialize","id":2,"params":{"capabilities":[]}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("capabilities"),
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","method":"initialize","id":3,"params":{"clientInfo":{"name":"bad\u0000name"}}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("clientInfo"),
            alloc,
        );
        assert!(!core.is_initialized());

        let step = core.step(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"test"}}}"#,
            alloc,
        );
        assert!(core.is_initialized());
        let Step::Reply(reply) = step else { panic!("expected Reply, got {step:?}") };
        let Ok(val) = read_in(reply.as_bytes(), JsonLimits::SHIPPED, &counting) else {
            panic!("invalid initialize reply: {}", reply.as_str());
        };
        reply.free(alloc);

        let Value::Map(ref env) = val else { panic!("expected object") };
        assert_eq!(env.get("jsonrpc"), Some(&Value::Text(DataString::from_str_in("2.0", &counting))));
        assert_eq!(env.get("id"), Some(&Value::Int(Int::from_u64(1))));
        let Some(Value::Map(res)) = env.get("result") else { panic!("missing result") };
        assert_eq!(
            res.get("protocolVersion"),
            Some(&Value::Text(DataString::from_str_in(PROTOCOL_VERSION, &counting)))
        );
        let Some(Value::Map(caps)) = res.get("capabilities") else { panic!("missing capabilities") };
        assert!(matches!(caps.get("tools"), Some(Value::Map(_))));
        let Some(Value::Map(info)) = res.get("serverInfo") else { panic!("missing serverInfo") };
        assert_eq!(info.get("name"), Some(&Value::Text(DataString::from_str_in(SERVER_NAME, &counting))));
        assert_eq!(
            info.get("version"),
            Some(&Value::Text(DataString::from_str_in("0.9.0-test", &counting)))
        );

        let step =
            core.step(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\r\n", alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);

        let step = core.step(b"{\"jsonrpc\":\"2.0\",\"id\":\"p-42\",\"method\":\"ping\"}\n", alloc);
        let Step::Reply(ping_reply) = step else { panic!("expected Reply") };
        assert_eq!(ping_reply.as_str(), r#"{"id":"p-42","jsonrpc":"2.0","result":{}}"#);
        ping_reply.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn initialize_and_ping_reject_unexpected_params_before_dispatch() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();
        for frame in [
            r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{"protocolVerison":"v"}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"ping","params":{"_meta":{},"cursor":1}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"ping","params":[]}"#,
        ] {
            let step = core.step(frame.as_bytes(), alloc);
            assert!(matches!(&step, Step::Reply(s) if s.as_str().contains(r#""id":7,"#)));
            assert_error_code(step, ERR_INVALID_PARAMS, None, alloc);
            assert!(!core.is_initialized());
        }
        let ping = core.step(
            br#"{"jsonrpc":"2.0","id":8,"method":"ping","params":{"_meta":{"client/custom":true}}}"#,
            alloc,
        );
        assert!(matches!(&ping, Step::Reply(s) if s.as_str().contains(r#""result":{}"#)));
        ping.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn malformed_frames_do_not_initialize_or_poison_the_next_request() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();
        for frame in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize""#,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}{}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","meth\u006fd":"initialize"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"_meta":{},"_meta":{}}}"#,
        ] {
            assert_error_code(core.step(frame.as_bytes(), alloc), ERR_PARSE, None, alloc);
            assert!(!core.is_initialized());
        }
        let init = core.step(
            br#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"capabilities":{"experimental":{}},"_meta":{}}}"#,
            alloc,
        );
        assert!(core.is_initialized());
        init.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn tools_list_exposes_exactly_two_tools() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();

        let step =
            core.step(br#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#, alloc);
        let Step::Reply(reply) = step else { panic!("expected Reply") };
        let Ok(parsed) = read_in(reply.as_bytes(), JsonLimits::SHIPPED, &counting) else {
            panic!("invalid tools/list reply: {}", reply.as_str());
        };
        let Value::Map(ref env) = parsed else {
            panic!("expected map")
        };
        reply.free(alloc);

        let Some(Value::Map(res)) = env.get("result") else { panic!("missing result") };
        let Some(Value::List(tools)) = res.get("tools") else { panic!("missing tools list") };

        assert_eq!(tools.len(), 2, "blaze mcp must expose exactly 2 tools (no tool sprawl)");

        let Value::Map(t0) = &tools[0] else { panic!("tool 0 must be object") };
        let Value::Map(t1) = &tools[1] else { panic!("tool 1 must be object") };
        assert_eq!(t0.get("name"), Some(&Value::Text(DataString::from_str_in("blaze_eval", &counting))));
        assert_eq!(t1.get("name"), Some(&Value::Text(DataString::from_str_in("blaze_rpc", &counting))));
        let Some(Value::Text(eval_desc)) = t0.get("description") else {
            panic!("missing blaze_eval description")
        };
        assert!(eval_desc.as_str().contains("blaze-tab"), "{}", eval_desc.as_str());
        assert!(eval_desc.as_str().contains("fixpoint"), "{}", eval_desc.as_str());
        assert!(eval_desc.as_str().contains("BuildSpec"), "{}", eval_desc.as_str());
        for feature in ["2024", "|>", ".match"] {
            assert!(eval_desc.as_str().contains(feature));
        }

        for tool in [t0, t1] {
            let Some(Value::Map(schema)) = tool.get("inputSchema") else {
                panic!("missing inputSchema")
            };
            assert_eq!(schema.get("additionalProperties"), Some(&Value::Bool(false)));
        }
    }
    counting.assert_empty();
}

#[test]
fn mcp_request_metadata_stays_out_of_tool_arguments() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();
        let list = core.step(
            br#"{"jsonrpc":"2.0","id":"a\nb","method":"tools/list","params":{"_meta":{"progressToken":42,"client/custom":true},"cursor":"next"}}"#,
            alloc,
        );
        assert!(matches!(&list, Step::Reply(s) if s.as_str().contains(r#""id":"a\nb","jsonrpc":"2.0","result":"#)));
        list.free(alloc);
        let call = core.step(
            br#"{"jsonrpc":"2.0","id":0,"method":"tools/call","params":{"_meta":{"progressToken":"tok"},"name":"blaze_eval","arguments":{"code":"42"}}}"#,
            alloc,
        );
        assert!(matches!(&call, Step::CallEval { code, .. } if code.as_str() == "42"));
        call.free(alloc);
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"progressToken":false}}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("progressToken"),
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":null,"name":"blaze_eval","arguments":{"code":"42"}}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("_meta"),
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"42","_meta":{}}}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("_meta"),
            alloc,
        );
    }
    counting.assert_empty();
}

#[test]
fn tools_call_blaze_eval_happy_and_error_paths() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();

        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"bad\u0000input","edition":"2024"}}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("control character"),
            alloc,
        );
        let step = core.step(
            br#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"(x\n  |> f(_, 2)).match { Some(v) => v, None => 0 }"}}}"#,
            alloc,
        );
        match step {
            Step::CallEval { id, code, reset, edition } => {
                let expected_id = RequestId::Int(Int::from_u64(10));
                assert_eq!(id, expected_id);
                expected_id.free(alloc);
                assert_eq!(code.as_str(), "(x\n  |> f(_, 2)).match { Some(v) => v, None => 0 }");
                assert!(!reset);
                assert_eq!(edition, Some(ReplEdition::default()));
                id.free(alloc);
                code.free(alloc);
            }
            Step::NoReply | Step::Reply(_) | Step::CallRpc { .. } => {
                panic!("expected CallEval, got {step:?}")
            }
        }

        let mut core = McpCore::with_version("test");
        let step = core.step(
            br#"{"jsonrpc":"2.0","id":"ev-2","method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"let x = 7;","reset":true,"edition":"2024"}}}"#,
            alloc,
        );
        match step {
            Step::CallEval { id, code, reset, edition } => {
                assert!(matches!(&id, RequestId::Text(text) if text.as_str() == "ev-2"));
                assert_eq!(code.as_str(), "let x = 7;");
                assert!(reset);
                assert_eq!(edition, Some(ReplEdition::Rust2024));
                id.free(alloc);
                code.free(alloc);
            }
            Step::NoReply | Step::Reply(_) | Step::CallRpc { .. } => {
                panic!("expected CallEval, got {step:?}")
            }
        }

        assert!(!core.is_initialized());
        let initialized = core.step(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, alloc);
        assert!(matches!(&initialized, Step::NoReply));
        initialized.free(alloc);
        let next = core.step(
            br#"{"jsonrpc":"2.0","id":"ev-3","method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"x"}}}"#,
            alloc,
        );
        assert!(matches!(&next, Step::CallEval { edition: None, .. }));
        next.free(alloc);
        assert!(core.is_initialized());

        let step = core.step(
            br#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"1","bogus":true}}}"#,
            alloc,
        );
        assert_error_code(step, ERR_INVALID_PARAMS, None, alloc);

        let step = core.step(
            br#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"1","edition":"2015"}}}"#,
            alloc,
        );
        assert_error_code(step, ERR_INVALID_PARAMS, None, alloc);
    }
    counting.assert_empty();
}

#[test]
fn tools_call_blaze_rpc_delegates_strictly_to_blaze_api() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();

        let step = core.step(
            br#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"blaze_rpc","arguments":{"request":{"cmd":"build","target":{"kind":"package","name":"blaze-mcp"},"mode":{"kind":"jit","eager":true}}}}}"#,
            alloc,
        );
        match step {
            Step::CallRpc { id, request } => {
                let expected_id = RequestId::Int(Int::from_u64(20));
                assert_eq!(id, expected_id);
                expected_id.free(alloc);
                match request {
                    Request::Build { target, mode, .. } => {
                        let Ok(expected) = Target::package("blaze-mcp", &counting) else {
                            panic!("failed to allocate the blaze-mcp package target");
                        };
                        assert_eq!(target, expected);
                        assert_eq!(mode, CompileMode::Jit { eager: true });
                    }
                    Request::Check { .. } | Request::Run { .. } | Request::Test { .. }
                    | Request::Why { .. } => panic!("expected Build, got {request:?}"),
                }
                id.free(alloc);
            }
            Step::NoReply | Step::Reply(_) | Step::CallEval { .. } => {
                panic!("expected CallRpc, got {step:?}")
            }
        }

        let step = core.step(
            br#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"blaze_rpc","arguments":{"request":{"cmd":"build","mode":{"kind":"jit","opt_all":true}}}}}"#,
            alloc,
        );
        assert_error_code(step, ERR_INVALID_PARAMS, Some("opt_all"), alloc);

        let step = core.step(
            br#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"blaze_rpc","arguments":{"request":{"cmd":"build"}}}}"#,
            alloc,
        );
        assert_error_code(step, ERR_INVALID_PARAMS, Some("mode"), alloc);
    }
    counting.assert_empty();
}

#[test]
fn invalid_envelopes_unknown_methods_and_oversized_frames() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();

        assert_error_code(core.step(b"{not valid json", alloc), ERR_PARSE, None, alloc);
        assert_error_code(core.step(b"\"\xff\"", alloc), ERR_PARSE, None, alloc);
        assert_error_code(core.step(b"\"raw\tcontrol\"", alloc), ERR_PARSE, None, alloc);
        let step = core.step(br#"{"jsonrpc":"2.0","id":17,"method":"p\u0000ing"}"#, alloc);
        assert!(matches!(&step, Step::Reply(s) if s.as_str().contains(r#""id":17,"#)));
        assert_error_code(step, ERR_INVALID_REQUEST, Some("method"), alloc);
        let step = core.step(br#"{"jsonrpc":"2.0","method":"p\u0000ing"}"#, alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);
        let step = core.step(br#"{"jsonrpc":"2.0","id":"bad\u0000id","method":"ping"}"#, alloc);
        assert!(matches!(&step, Step::Reply(s) if s.as_str().contains(r#""id":null,"#)));
        assert_error_code(step, ERR_INVALID_REQUEST, Some("id"), alloc);
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":18,"method":"tools/list","params":{"cursor":"x\n"}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("cursor"),
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"blaze_eval","arguments":{"code":"a\u0000b","reset":true}}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("control"),
            alloc,
        );
        assert_error_code(core.step(b"[1, 2, 3]", alloc), ERR_INVALID_REQUEST, None, alloc);
        assert_error_code(
            core.step(br#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, alloc),
            ERR_INVALID_REQUEST,
            None,
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":123}"#, alloc),
            ERR_INVALID_REQUEST,
            None,
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#, alloc),
            ERR_INVALID_REQUEST,
            None,
            alloc,
        );
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":99,"method":"resources/list"}"#, alloc),
            ERR_METHOD_NOT_FOUND,
            None,
            alloc,
        );

        let notif = core.step(
            br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
            alloc,
        );
        assert!(matches!(notif, Step::NoReply));
        notif.free(alloc);

        assert_error_code(
            core.step(
                br#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"blaze_unknown","arguments":{}}}"#,
                alloc,
            ),
            ERR_INVALID_PARAMS,
            None,
            alloc,
        );

        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","id":"list","method":"tools/list","params":{"cursor":42}}"#, alloc),
            ERR_INVALID_PARAMS,
            Some("cursor"),
            alloc,
        );

        let huge = CompactVec::from_elem(b' ', MAX_MESSAGE_BYTES + 1, alloc);
        let step = core.step(huge.as_slice(), alloc);
        huge.free(alloc);
        assert_error_code(step, ERR_INVALID_REQUEST, Some("MAX_MESSAGE_BYTES"), alloc);
    }
    counting.assert_empty();
}

#[test]
fn encode_tool_result_and_error_are_deterministic_compact_json() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let id = RequestId::Int(Int::from_u64(7));
        let eval_resp = LinearGuard::new(
            EvalResponse::ok(
                1,
                Some(CompactString::from_str("42", alloc)),
                CompactString::new(),
                CompactString::new(),
                2,
            ),
            |r| r.drop_with(erased.handle()),
        );
        let structured = eval_resp.to_value(&counting);
        let encoded = encode_tool_result_in(&id, "42", &structured, false, alloc);
        assert_eq!(
            encoded.as_str(),
            r#"{"id":7,"jsonrpc":"2.0","result":{"content":[{"text":"42","type":"text"}],"isError":false,"structuredContent":{"diagnostics":[],"ok":true,"stderr":"","stdout":"","turn":1,"value":"42","wall_ms":2}}}"#
        );
        encoded.free(alloc);
        id.free(alloc);

        let null_id = RequestId::Null;
        let err_line = encode_error_in(&null_id, ERR_PARSE, "bad json", alloc);
        null_id.free(alloc);
        assert_eq!(
            err_line.as_str(),
            r#"{"error":{"code":-32700,"message":"bad json"},"id":null,"jsonrpc":"2.0"}"#
        );
        err_line.free(alloc);
    }
    counting.assert_empty();
}

fn assert_error_code(
    step: Step<'_>,
    expected_code: i64,
    expected_fragment: Option<&str>,
    alloc: Alloc<'_>,
) {
    let step = LinearGuard::new(step, |s| s.drop_with(alloc));
    let Step::Reply(reply) = &*step else {
        panic!("expected Reply with error {expected_code}, got {:?}", &*step);
    };
    let Ok(parsed) = read_in(reply.as_bytes(), JsonLimits::SHIPPED, alloc) else {
        panic!("invalid JSON error reply: {}", reply.as_str());
    };
    let Value::Map(ref env) = parsed else {
        panic!("reply was not a JSON object: {}", reply.as_str());
    };
    let Some(Value::Map(err)) = env.get("error") else {
        panic!("reply missing `error` field: {}", reply.as_str());
    };
    assert_eq!(
        err.get("code"),
        Some(&Value::Int(Int::from_i64(expected_code))),
        "unexpected error code in reply: {}",
        reply.as_str()
    );
    let Some(Value::Text(msg)) = err.get("message") else {
        panic!("error missing `message` field: {}", reply.as_str());
    };
    if let Some(fragment) = expected_fragment {
        assert!(msg.as_str().contains(fragment), "expected {fragment} in {}", msg.as_str());
    }
}

#[test]
fn driver_helpers_resolve_home_parse_diagnostics_and_format_summaries() {
    assert_eq!(
        resolve_blaze_home_dir("/Users/andrewgazelka/.cache/blaze/mcp-blaze-home"),
        "/Users/andrewgazelka/.cache/blaze/mcp-blaze-home"
    );
    assert_eq!(
        resolve_blaze_home_dir("/Users/andrewgazelka/.cache/blaze/mcp-blaze-home/.blaze"),
        "/Users/andrewgazelka/.cache/blaze/mcp-blaze-home"
    );
    assert_eq!(
        resolve_blaze_home_dir("/Users/andrewgazelka/.cache/blaze/mcp-blaze-home/.blaze/"),
        "/Users/andrewgazelka/.cache/blaze/mcp-blaze-home"
    );

    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let stderr = "xqz9m  error[types]  src/cell_4.rs:7:30  found `&str`, expected `i32` (E0308 Mismatch)\n\
                      src/cell_3.rs:12:9: error[E0308]: mismatched types\n\
                      warning: unused variable\n\
                      error: aborting due to 1 previous error\n";
        let diags = parse_blaze_diagnostics(stderr, alloc);
        assert_eq!(diags.len(), 4);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[0].code.as_ref().map(|s| s.as_str()), Some("types"));
        assert_eq!(diags[0].file.as_ref().map(|s| s.as_str()), Some("src/cell_4.rs"));
        assert_eq!(diags[0].line, Some(7));
        assert_eq!(diags[0].column, Some(30));
        assert_eq!(diags[0].message.as_str(), "found `&str`, expected `i32` (E0308 Mismatch)");
        assert_eq!(diags[1].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[1].code.as_ref().map(|s| s.as_str()), Some("E0308"));
        assert_eq!(diags[1].file.as_ref().map(|s| s.as_str()), Some("src/cell_3.rs"));
        assert_eq!(diags[1].line, Some(12));
        assert_eq!(diags[1].column, Some(9));
        assert_eq!(diags[1].message.as_str(), "mismatched types");
        assert_eq!(diags[2].severity, DiagnosticSeverity::Warning);
        assert_eq!(diags[3].severity, DiagnosticSeverity::Error);

        let err_eval = EvalResponse {
            ok: false,
            turn: 2,
            value: Some(CompactString::from_str("partial", alloc)),
            stdout: CompactString::new(),
            stderr: CompactString::from_str(stderr, alloc),
            diagnostics: diags,
            wall_ms: 9,
        };
        let eval_text = format_eval_summary_in(&err_eval, alloc);
        assert!(eval_text.as_str().contains("error[E0308]: mismatched types"));
        let id = RequestId::Int(Int::from_u64(2));
        let result = encode_tool_result_in(&id, eval_text.as_str(), &err_eval.to_value(&counting), !err_eval.ok, alloc);
        assert!(result.as_str().contains(r#""isError":true,"structuredContent":{"diagnostics":["#));
        assert!(result.as_str().contains(r#""code":"E0308""#));
        assert!(result.as_str().contains(r#""ok":false"#));
        assert!(result.as_str().contains(r#""value":"partial""#));
        result.free(alloc);
        id.free(alloc);
        eval_text.free(alloc);
        err_eval.drop_with(erased.handle());

        let ok_eval = EvalResponse::ok(
            3,
            Some(CompactString::from_str("84", alloc)),
            CompactString::from_str("hi\n", alloc),
            CompactString::new(),
            5,
        );
        let ok_text = format_eval_summary_in(&ok_eval, alloc);
        assert_eq!(ok_text.as_str(), "hi\n84");
        ok_text.free(alloc);
        ok_eval.drop_with(erased.handle());

        let rpc_err = Response::Err {
            error: ResponseError {
                code: DataString::from_str_in("check_error", &counting),
                message: DataString::from_str_in("no Cargo.toml found", &counting),
                path: None,
            },
            diagnostics: DataVec::new_in(&counting),
        };
        let rpc_text = format_rpc_summary_in(&rpc_err, alloc);
        assert_eq!(rpc_text.as_str(), "check_error: no Cargo.toml found");
        rpc_text.free(alloc);

        let rpc_failed = Response::Ok {
            exit_code: i32::MIN,
            diagnostics: DataVec::new_in(&counting),
            artifact: None,
            stdout: None,
            stderr: None,
            tab: None,
            stats: None,
        };
        let summary = format_rpc_summary_in(&rpc_failed, alloc);
        assert_eq!(summary.as_str(), "failed (exit_code=-2147483648)");
        summary.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn warning_only_eval_failure_keeps_the_driver_error() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        for stderr in ["worker exited\n", "worker exited\nwarning: unused variable\n"] {
            let failed = EvalResponse {
                ok: false,
                turn: 1,
                value: None,
                stdout: CompactString::from_str("partial", alloc),
                stderr: CompactString::from_str(stderr, alloc),
                diagnostics: parse_blaze_diagnostics("warning: unused variable", alloc),
                wall_ms: 1,
            };
            let summary = format_eval_summary_in(&failed, alloc);
            assert_eq!(summary.as_str(), "partial\nworker exited\nwarning: unused variable");
            summary.free(alloc);
            failed.drop_with(erased.handle());
        }
    }
    counting.assert_empty();
}

#[test]
fn rpc_failure_summary_surfaces_diagnostic_code_despite_stdout() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let Ok(response) = blaze_api::decode_response_json(
            r#"{"status":"ok","exit_code":1,"stdout":"partial","diagnostics":[{"severity":"error","code":"E0308","message":"mismatch"}]}"#,
            &counting,
        ) else {
            panic!("expected a typed RPC response with an error diagnostic");
        };
        let summary = format_rpc_summary_in(&response, alloc);
        assert_eq!(summary.as_str(), "failed (exit_code=1)\nerror[E0308]: mismatch");
        summary.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn rpc_failure_without_error_keeps_output_before_diagnostics() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let Ok(response) = blaze_api::decode_response_json(
            r#"{"status":"ok","exit_code":2,"stderr":"link failed","stdout":"partial","diagnostics":[{"severity":"warning","message":"unused"},{"severity":"note","message":"details"}]}"#,
            &counting,
        ) else {
            panic!("expected a typed RPC response with link failure output");
        };
        let summary = format_rpc_summary_in(&response, alloc);
        assert_eq!(
            summary.as_str(),
            "failed (exit_code=2)\nlink failed\npartial\nwarning: unused\nnote: details",
        );
        summary.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn diagnostics_distinguish_severity_filenames_from_quoted_locations() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    let diagnostics = { let alloc = erased.handle();
        parse_blaze_diagnostics(
            "warning:12:4: error[E1]: bad\nwarning: src/lib.rs:12:4: error[E1]: bad",
            alloc,
        )
    };
    assert_eq!(diagnostics.len(), 2);
    let located = &diagnostics[0];
    assert_eq!(located.file.as_ref().map(|s| s.as_str()), Some("warning"));
    assert_eq!((located.line, located.column), (Some(12), Some(4)));
    assert_eq!(located.severity, DiagnosticSeverity::Error);
    assert_eq!(located.code.as_ref().map(|s| s.as_str()), Some("E1"));
    assert_eq!(located.message.as_str(), "bad");
    let bare = &diagnostics[1];
    assert!(bare.file.is_none());
    assert_eq!(bare.severity, DiagnosticSeverity::Warning);
    assert_eq!(bare.message.as_str(), "src/lib.rs:12:4: error[E1]: bad");
    diagnostics.drop_with_alloc_elems(erased.handle());
    counting.assert_empty();
}

#[test]
fn diagnostic_paths_can_contain_coordinates_and_native_field_separators() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    let diagnostics = { let alloc = erased.handle();
        parse_blaze_diagnostics(
            "src/a:1:2:b.rs:3:4: error: bad\nx  error  my  path.rs:1:2  bad\n\
             warning:1:2:b.rs:3:4: error: bad",
            alloc,
        )
    };
    assert_eq!(diagnostics.len(), 3);
    let plain = &diagnostics[0];
    assert_eq!(plain.file.as_ref().map(|s| s.as_str()), Some("src/a:1:2:b.rs"));
    assert_eq!((plain.line, plain.column), (Some(3), Some(4)));
    assert_eq!(plain.message.as_str(), "bad");
    let native = &diagnostics[1];
    assert_eq!(native.file.as_ref().map(|s| s.as_str()), Some("my  path.rs"));
    assert_eq!((native.line, native.column), (Some(1), Some(2)));
    assert_eq!(native.message.as_str(), "bad");
    let combined = &diagnostics[2];
    assert_eq!(combined.file.as_ref().map(|s| s.as_str()), Some("warning:1:2:b.rs"));
    assert_eq!((combined.line, combined.column), (Some(3), Some(4)));
    assert_eq!(combined.severity, DiagnosticSeverity::Error);
    diagnostics.drop_with_alloc_elems(erased.handle());
    counting.assert_empty();
}

#[test]
fn diagnostic_locations_preserve_drive_prefix_spaces_and_utf8() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    let diagnostics = { let alloc = erased.handle();
        parse_blaze_diagnostics(
            "C:\\my project\\λ.rs:12:4: error[E0308]: type: mismatch\n\
             xqz9m  error[types]  C:\\my project\\λ.rs:12:4  type: mismatch\n",
            alloc,
        )
    };
    assert_eq!(diagnostics.len(), 2);
    for d in diagnostics.iter() {
        assert_eq!(d.file.as_ref().map(|s| s.as_str()), Some(r"C:\my project\λ.rs"));
        assert_eq!((d.line, d.column), (Some(12), Some(4)));
        assert_eq!(d.message.as_str(), "type: mismatch");
    }
    diagnostics.drop_with_alloc_elems(erased.handle());
    counting.assert_empty();
}

#[test]
fn diagnostics_skip_malformed_lines_and_release_owned_fields() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    let diagnostics = { let alloc = erased.handle();
        parse_blaze_diagnostics("error[broken\nsrc/lib.rs:2:7: error[E0001]: bad type\nnoise\n", alloc)
    };
    assert_eq!(diagnostics.len(), 1);
    diagnostics.drop_with_alloc_elems(erased.handle());
    counting.assert_empty();
}

#[test]
fn only_notifications_can_skip_the_initialized_reply() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();
        let step = core.step(br#"{"jsonrpc":"2.0","method":"initialize"}"#, alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);
        let step = core.step(br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":1}"#, alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);
        assert_error_code(
            core.step(br#"{"jsonrpc":"2.0","method":"notifications/initialized","id":"x"}"#, alloc),
            ERR_METHOD_NOT_FOUND,
            Some("notifications/initialized"),
            alloc,
        );
        assert!(!core.is_initialized());
        let step = core.step(br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{"_meta":{"progressToken":"x\t"}}}"#, alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);
        let step = core.step(br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{"extra":true}}"#, alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);
        assert!(!core.is_initialized());
        let step = core.step(br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{"_meta":{}}}"#, alloc);
        assert!(matches!(step, Step::NoReply));
        step.free(alloc);
        assert!(core.is_initialized());
    }
    counting.assert_empty();
}

#[test]
fn frame_limit_requires_a_complete_terminator() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut core = McpCore::new();
        assert_error_code(
            core.step(b"{\n\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}", alloc),
            ERR_PARSE,
            None,
            alloc,
        );
        let mut frame = CompactVec::from_elem(b' ', MAX_MESSAGE_BYTES, alloc);
        let ping = br#"{"jsonrpc":"2.0","method":"ping","id":1}"#;
        frame.as_mut_slice()[..ping.len()].copy_from_slice(ping);
        frame.push(b'\r', alloc);
        assert_error_code(core.step(frame.as_slice(), alloc), ERR_INVALID_REQUEST, Some("MAX_MESSAGE_BYTES"), alloc);
        frame.push(b'\n', alloc);
        let step = core.step(frame.as_slice(), alloc);
        let Step::Reply(reply) = step else { panic!("expected a ping reply") };
        assert_eq!(reply.as_str(), r#"{"id":1,"jsonrpc":"2.0","result":{}}"#);
        reply.free(alloc);
        frame.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn unwritable_result_leaves_return_an_error_with_the_original_id() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let id = RequestId::Text(CompactString::from_str("a\nb", alloc));
        let bytes = Value::Bytes(DataVec::new_in(&counting));
        let reply = encode_result_in(&id, &bytes, alloc);
        assert!(reply.as_str().contains(r#""id":"a\nb""#));
        assert_error_code(Step::Reply(reply), ERR_INTERNAL, Some("bytes"), alloc);
        let invalid: Value<&Counting<TestHeap>> = Value::Float(f64::NAN);
        let reply = encode_tool_result_in(&id, "text", &invalid, false, alloc);
        assert_error_code(Step::Reply(reply), ERR_INTERNAL, Some("cannot encode result"), alloc);
        id.free(alloc);
    }
    counting.assert_empty();
}

#[test]
fn deeply_nested_results_use_the_iterative_json_writer() {
    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    { let alloc = erased.handle();
        let mut body = Value::Null;
        for _ in 0..4096 {
            let mut items = DataVec::with_capacity_in(1, &counting);
            items.push(body);
            body = Value::List(items);
        }
        let id = RequestId::Null;
        let reply = encode_result_in(&id, &body, alloc);
        assert_eq!(reply.as_str().len(), r#"{"id":null,"jsonrpc":"2.0","result":null}"#.len() + 8192);
        reply.free(alloc);
        id.free(alloc);
    }
    counting.assert_empty();
}
