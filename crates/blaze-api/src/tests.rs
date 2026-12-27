//! Strict JSON build/check/run/test spec and compile-mode regression tests.

use crate::{Kind, Shape};
use blaze_own::Alloc;
use blaze_own::String;
use blaze_own::cap;
use crate::{
    ApiEncodeError, BuildSpec, CheckSpec, CompileMode, EmitMode, LinkMode, LtoMode, Profile,
    RunSpec, TestSpec, decode_build_spec_json, decode_check_spec_json,
    decode_compile_mode_json, decode_emit_mode_json, decode_run_spec_json, decode_test_spec_json,
    encode_build_spec_json, encode_check_spec_json, encode_compile_mode_json, encode_emit_mode_json,
    encode_run_spec_json, encode_test_spec_json,
};

#[cfg(test)]
#[track_caller]
fn must_ok<T, E: core::fmt::Debug>(result: Result<T, E>, msg: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{msg}: {error:?}"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_err<T: core::fmt::Debug, E>(result: Result<T, E>, msg: &str) -> E {
    match result {
        Err(error) => error,
        Ok(value) => panic!("{msg}: unexpected success {value:?}"),
    }
}

fn heap() -> Alloc<'static> {
    blaze_own::testing::heap().alloc()
}

fn encoded<'a, E: core::fmt::Debug>(
    alloc: Alloc<'a>,
     result: Result<cap::String, E>,
) -> cap::String {
    must_ok(result, "encode")
}

#[test]
fn codec_refusal_preserves_the_writer_error() {
    let a = heap();
    match { let alloc = a; crate::encode_json(&f64::INFINITY, alloc) } {
        Err(ApiEncodeError::Write(error)) => {
            assert!(blaze_own::text::format(a, core::format_args!("{error}")).as_str().contains("non-finite"));
        }
        Err(other) => panic!("wrong encoding error: {other:?}"),
        Ok(text) => {
            drop(text);
            panic!("non-finite number encoded as JSON");
        }
    }
}

#[test]
fn decode_compile_mode_json_for_build_opts() {
    let a = heap();

    let jit_default = must_ok(decode_compile_mode_json(r#"{"kind":"jit"}"#, a), "jit default");
    assert_eq!(jit_default, CompileMode::Jit { eager: false });
    assert_eq!(
        encoded(a, { encode_compile_mode_json(jit_default, a) }).as_str(),
        r#"{"eager":false,"kind":"jit"}"#
    );

    let jit_eager =
        must_ok(decode_compile_mode_json(r#"{"kind":"jit","eager":true}"#, a), "jit eager");
    assert_eq!(jit_eager, CompileMode::Jit { eager: true });
    let json = encoded(a, { encode_compile_mode_json(jit_eager, a) });
    assert_eq!(must_ok(decode_compile_mode_json(json.as_str(), a), "mode"), jit_eager);

    let aot_opt = must_ok(
        decode_compile_mode_json(r#"{"kind":"experimental_aot","opt_all":true}"#, a),
        "aot opt_all",
    );
    assert_eq!(aot_opt, CompileMode::ExperimentalAot { opt_all: true });
    assert_eq!(
        encoded(a, { encode_compile_mode_json(aot_opt, a) }).as_str(),
        r#"{"kind":"experimental_aot","opt_all":true}"#
    );

    // Illegal combo on `--opts`: `opt_all` on `jit` is refused.
    let err = must_err(
        decode_compile_mode_json(r#"{"kind":"jit","opt_all":false}"#, a),
        "opt_all on jit must fail",
    );
    assert_eq!(err.shape(), Some(Shape::UnknownFields { count: 1 }));
    let rendered = blaze_own::text::format(a, core::format_args!("{err}"));
    assert!(rendered.as_str().contains(r#"unknown field "opt_all""#), "{rendered}");
}

#[test]
fn build_spec_and_emit_mode_strict_json_round_trip() {
    let a = heap();

    // 1. Default empty BuildSpec -> Dev + Jit.
    let minimal: BuildSpec<_> = must_ok(decode_build_spec_json("{}", a), "minimal BuildSpec");
    assert_eq!(minimal.profile, Profile::Dev);
    assert_eq!(minimal.emit, EmitMode::Jit);
    assert!(minimal.packages.is_empty());

    // 2. All EmitMode variants: jit, precompiled, bundle, standalone (default link by profile).
    let jit = must_ok(decode_build_spec_json(r#"{"emit":"jit"}"#, a), "jit");
    assert_eq!(jit.emit, EmitMode::Jit);

    let pre = must_ok(
        decode_build_spec_json(
            r#"{"packages":["blaze-api","blaze-repl"],"emit":"precompiled","profile":"release","workers":8}"#,
            a,
        ),
        "precompiled release",
    );
    assert_eq!(pre.emit, EmitMode::Precompiled);
    assert_eq!(pre.profile, Profile::Release);
    assert_eq!(pre.workers, Some(8));
    assert_eq!(pre.packages.len(), 2);
    assert_eq!(pre.packages[0].as_str(), "blaze-api");
    assert_eq!(pre.packages[1].as_str(), "blaze-repl");

    // Round-trip JSON.
    let pre_json = encoded(a, { encode_build_spec_json(&pre, a) });
    assert_eq!(must_ok(decode_build_spec_json(pre_json.as_str(), a), "rt json"), pre);

    // 3. Bundle mode.
    let bundle = must_ok(
        decode_build_spec_json(r#"{"emit":"bundle","pgo_profile":"ci.blzpgo"}"#, a),
        "bundle",
    );
    assert_eq!(bundle.emit, EmitMode::Bundle);
    assert_eq!(bundle.pgo_profile.as_ref().map(|s| s.as_str()), Some("ci.blzpgo"));

    // 4. Standalone defaults link=Incremental on Dev, link=Full on Release, and lto=Thin on both!
    let sa_dev = must_ok(decode_build_spec_json(r#"{"emit":"standalone"}"#, a), "standalone dev");
    assert_eq!(sa_dev.emit, EmitMode::Standalone { link: LinkMode::Incremental, lto: LtoMode::Thin });

    let sa_rel = must_ok(
        decode_build_spec_json(
            r#"{"emit":"standalone","profile":"release"}"#,
            a,
        ),
        "standalone release",
    );
    assert_eq!(sa_rel.emit, EmitMode::Standalone { link: LinkMode::Full, lto: LtoMode::Thin });

    // 5. Explicit standalone link/lto object forms override defaults cleanly.
    let sa_explicit = must_ok(
        decode_build_spec_json(
            r#"{"emit":{"kind":"standalone","link":"incremental"},"profile":"release","opt_all":true}"#,
            a,
        ),
        "standalone explicit incremental",
    );
    assert_eq!(
        sa_explicit.emit,
        EmitMode::Standalone { link: LinkMode::Incremental, lto: LtoMode::Thin }
    );
    assert!(sa_explicit.opt_all);

    let sa_full_lto = must_ok(
        decode_build_spec_json(
            r#"{"emit":{"standalone":{"link":"full","lto":"full"}},"profile":"release"}"#,
            a,
        ),
        "standalone explicit full lto",
    );
    assert_eq!(sa_full_lto.emit, EmitMode::Standalone { link: LinkMode::Full, lto: LtoMode::Full });
    let sa_full_json = encoded(a, { encode_build_spec_json(&sa_full_lto, a) });
    assert_eq!(
        must_ok(decode_build_spec_json(sa_full_json.as_str(), a), "rt standalone full json"),
        sa_full_lto
    );

    let sa_nested_default = must_ok(
        decode_build_spec_json(
            r#"{"emit":{"standalone":{}},"profile":"release"}"#,
            a,
        ),
        "standalone nested default",
    );
    assert_eq!(
        sa_nested_default.emit,
        EmitMode::Standalone { link: LinkMode::Full, lto: LtoMode::Thin }
    );

    // 6. Standalone EmitMode JSON codec and CLI shorthand parser.
    assert_eq!(must_ok(decode_emit_mode_json(r#""precompiled""#, a), "emit pre"), EmitMode::Precompiled);
    assert_eq!(
        encoded(a, {
            encode_emit_mode_json(EmitMode::Standalone { link: LinkMode::Full, lto: LtoMode::Thin }, a)
        }).as_str(),
        r#"{"kind":"standalone","link":"full","lto":"thin"}"#
    );
    assert_eq!(
        encoded(a, {
            encode_emit_mode_json(EmitMode::Standalone { link: LinkMode::Full, lto: LtoMode::Full }, a)
        }).as_str(),
        r#"{"kind":"standalone","link":"full","lto":"full"}"#
    );
    assert_eq!(
        must_ok(EmitMode::parse_cli_shorthand("standalone", Profile::Release), "cli rel"),
        EmitMode::Standalone { link: LinkMode::Full, lto: LtoMode::Thin }
    );
    assert_eq!(
        must_ok(EmitMode::parse_cli_shorthand("standalone", Profile::Dev), "cli dev"),
        EmitMode::Standalone { link: LinkMode::Incremental, lto: LtoMode::Thin }
    );
    assert_eq!(
        must_ok(EmitMode::parse_cli_shorthand("precompiled", Profile::Dev), "cli pre"),
        EmitMode::Precompiled
    );
    assert!(EmitMode::parse_cli_shorthand("lazy", Profile::Dev).is_err());

    // Standalone CLI argv carries canonical `--emit` + `--lto`.
    let sa_argv = sa_full_lto.to_cli_argv_in(a);
    let expected = ["blaze", "build", "--emit", "standalone:full", "--lto", "full", "--release"];
    assert!(sa_argv.iter().map(|s| s.as_str()).eq(expected), "expected {expected:?}, got {sa_argv:?}");

    // 7. Single-invocation batched CLI argv conversion.
    let argv = pre.to_cli_argv_in(a);
    let expected = [
        "blaze", "build", "-p", "blaze-api", "-p", "blaze-repl", "--emit", "precompiled",
        "--release", "--workers", "8",
    ];
    assert!(argv.iter().map(|s| s.as_str()).eq(expected), "expected {expected:?}, got {argv:?}");


}

#[test]
fn build_packages_reject_duplicates_without_reordering() {
    let a = heap();
    for json in [r#"{"packages":["z","a","z"]}"#, r#"{"packages":["z",""]}"#] {
        let err = must_err(decode_build_spec_json(json, a), "invalid build packages");
        assert_eq!(err.path(), Some("packages"));
        assert!(matches!(err.shape(), Some(Shape::Invalid { .. })));
    }
    let mut spec = must_ok(decode_build_spec_json(r#"{"packages":["z","a","m"]}"#, a), "unique names");
    let argv = spec.to_cli_argv_in(a);
    assert!(argv.iter().map(|word| word.as_str()).eq(["blaze", "build", "-p", "z", "-p", "a", "-p", "m", "--emit", "jit"]));
    spec.packages.push(String::from_str_in("z", a));
    assert!(matches!(spec.validate(), Err(("packages", _))));
}

#[test]
fn build_spec_rejects_unknown_keys_and_illegal_combinations() {
    let a = heap();

    let err = must_err(decode_build_spec_json(r#"{"emit":[]}"#, a), "list is not a mode");
    assert_eq!(err.path(), Some("emit"));
    assert_eq!(err.shape(), Some(Shape::Expected { expected: Kind::Text, found: Kind::List }));

    // Unknown top-level field.
    let err = must_err(
        decode_build_spec_json(r#"{"emit":"jit","bogus":true}"#, a),
        "unknown key must be refused",
    );
    assert_eq!(err.shape(), Some(Shape::UnknownFields { count: 1 }));
    let msg = blaze_own::text::format(a, core::format_args!("{err}"));
    assert!(msg.as_str().contains(r#"unknown field "bogus""#), "{msg}");

    // Invalid emit variant string (e.g. "lazy").
    let err = must_err(
        decode_build_spec_json(r#"{"emit":"lazy"}"#, a),
        "invalid emit string must be refused",
    );
    assert_eq!(err.path(), Some("emit"));
    assert_eq!(err.shape(), Some(Shape::UnknownVariant));
    let msg = blaze_own::text::format(a, core::format_args!("{err}"));
    assert!(msg.as_str().contains(r#""jit""#), "{msg}");
    assert!(msg.as_str().contains(r#""precompiled""#), "{msg}");
    assert!(msg.as_str().contains(r#""bundle""#), "{msg}");
    assert!(msg.as_str().contains(r#""standalone""#), "{msg}");

    // Bogus link mode on standalone.
    let err = must_err(
        decode_build_spec_json(r#"{"emit":{"kind":"standalone","link":"turbo"}}"#, a),
        "invalid link mode must be refused",
    );
    assert_eq!(err.path(), Some("emit.link"));
    assert_eq!(err.shape(), Some(Shape::UnknownVariant));
    let msg = blaze_own::text::format(a, core::format_args!("{err}"));
    assert!(msg.as_str().contains(r#""full""#), "{msg}");
    assert!(msg.as_str().contains(r#""incremental""#), "{msg}");

    // Bogus lto mode on standalone (both internally and externally tagged forms) refused strictly.
    let err = must_err(
        decode_build_spec_json(r#"{"emit":{"kind":"standalone","lto":"ultra"}}"#, a),
        "invalid lto mode must be refused",
    );
    assert_eq!(err.path(), Some("emit.lto"));
    assert_eq!(err.shape(), Some(Shape::UnknownVariant));
    let msg = blaze_own::text::format(a, core::format_args!("{err}"));
    assert!(msg.as_str().contains(r#""thin""#), "{msg}");
    assert!(msg.as_str().contains(r#""full""#), "{msg}");

    let err = must_err(
        decode_build_spec_json(
            r#"{"emit":{"standalone":{"link":"full","lto":"fat"}}}"#,
            a,
        ),
        "invalid nested lto mode must be refused",
    );
    assert_eq!(err.path(), Some("emit.standalone.lto"));
    assert_eq!(err.shape(), Some(Shape::UnknownVariant));

    // `link` or `lto` on non-standalone emit mode is refused as unknown field.
    let err = must_err(
        decode_build_spec_json(r#"{"emit":{"kind":"jit","link":"full"}}"#, a),
        "link on jit must be refused",
    );
    assert_eq!(err.path(), Some("emit"));
    assert_eq!(err.shape(), Some(Shape::UnknownFields { count: 1 }));

    let err = must_err(
        decode_build_spec_json(r#"{"emit":{"kind":"jit","lto":"full"}}"#, a),
        "lto on jit must be refused",
    );
    assert_eq!(err.path(), Some("emit"));
    assert_eq!(err.shape(), Some(Shape::UnknownFields { count: 1 }));

    // `opt_all: true` on non-standalone emit mode is refused.
    let err = must_err(
        decode_build_spec_json(r#"{"emit":"precompiled","opt_all":true}"#, a),
        "opt_all on precompiled must be refused",
    );
    assert_eq!(err.path(), Some("opt_all"));
    assert!(matches!(err.shape(), Some(Shape::Invalid { .. })));

    // A second invalid option must not redirect the first diagnostic.
    let err = must_err(
        decode_build_spec_json(
            r#"{"packages":["a","b"],"bin":"app","opt_all":true}"#,
            a,
        ),
        "a bin cannot select multiple packages",
    );
    assert_eq!(err.path(), Some("bin"));
    assert!(blaze_own::text::format(a, core::format_args!("{err}")).as_str().contains("at most one package"));

    // Both `out` and `out_dir` refused.
    let err = must_err(
        decode_build_spec_json(r#"{"out":"./a","out_dir":"./dist"}"#, a),
        "both out and out_dir must be refused",
    );
    assert!(matches!(err.shape(), Some(Shape::Invalid { .. })));

    // `workers: 0` refused.
    let err = must_err(decode_build_spec_json(r#"{"workers":0}"#, a), "workers=0 must be refused");
    assert_eq!(err.path(), Some("workers"));
    assert!(matches!(err.shape(), Some(Shape::Invalid { .. })));

    // Invalid profile value refused.
    let err = must_err(
        decode_build_spec_json(r#"{"profile":"fast"}"#, a),
        "invalid profile must be refused",
    );
    assert_eq!(err.path(), Some("profile"));
    assert_eq!(err.shape(), Some(Shape::UnknownVariant));
}

#[test]
fn options_cannot_end_parsing_but_program_arguments_can_contain_separators() {
    let a = heap();
    let err = must_err(decode_build_spec_json(r#"{"out_dir":"--"}"#, a), "separator");
    assert_eq!(err.path(), Some("out_dir"));
    let err = must_err(decode_run_spec_json(r#"{"bin":"--"}"#, a), "separator");
    assert_eq!(err.path(), Some("bin"));
    let mut spec = BuildSpec::default_in(a);
    spec.pgo_profile = Some(String::from_str_in("a\0b", a));
    assert!(matches!(spec.validate(), Err(("pgo_profile", _))));
    let run = must_ok(decode_run_spec_json(r#"{"args":["","--"]}"#, a), "literal arguments");
    assert_eq!(run.args.len(), 2);
}

#[test]
fn target_cannot_be_the_passthrough_separator() {
    let a = heap();
    let input = r#"{"targets":["--"]}"#;
    let build = must_err(decode_build_spec_json(input, a), "separator in build targets");
    assert_eq!(build.path(), Some("targets[0]"));
    let check = must_err(decode_check_spec_json(input, a), "separator in check targets");
    assert_eq!(check.path(), Some("targets[0]"));
}

#[test]
fn typed_target_count_survives_cli_expansion() {
    let a = heap();
    let packed = r#"{"targets":["x86_64-unknown-linux-gnu,aarch64-unknown-linux-gnu"]}"#;
    let err = must_err(decode_build_spec_json(packed, a), "two targets in one element");
    assert_eq!(err.path(), Some("targets[0]"));
    let err = must_err(decode_check_spec_json(r#"{"targets":["native","  "]}"#, a), "empty target");
    assert_eq!(err.path(), Some("targets[1]"));

    let mut spec = must_ok(
        decode_build_spec_json(
            r#"{"targets":["native"],"emit":"bundle","out":"app"}"#, a,
        ),
        "one target",
    );
    spec.targets[0] = String::from_str_in("native,aarch64-unknown-linux-gnu", a);
    assert!(matches!(spec.validate(), Err(("targets", _))));

}

#[test]
fn test_check_and_run_specs_round_trip_and_validate() {
    let a = heap();

    let test_spec: TestSpec<_> = must_ok(
        decode_test_spec_json(
            r#"{"packages":["blaze-api","blaze-repl"],"filter":"dst","workers":4,"fail_fast":true}"#,
            a,
        ),
        "test spec",
    );
    assert_eq!(test_spec.filter.as_ref().map(|s| s.as_str()), Some("dst"));
    assert_eq!(test_spec.workers, Some(4));
    assert_eq!(test_spec.fail_fast, Some(true));
    let json = encoded(a, { encode_test_spec_json(&test_spec, a) });
    assert_eq!(must_ok(decode_test_spec_json(json.as_str(), a), "rt test json"), test_spec);

    let check_spec: CheckSpec<_> = must_ok(
        decode_check_spec_json(
            r#"{"packages":["blaze-api"],"allow_unsafe":false}"#,
            a,
        ),
        "check spec",
    );
    let check_json = encoded(a, { encode_check_spec_json(&check_spec, a) });
    assert_eq!(must_ok(decode_check_spec_json(check_json.as_str(), a), "rt check"), check_spec);

    let run_spec: RunSpec<_> = must_ok(
        decode_run_spec_json(
            r#"{"packages":["demo"],"bin":"app","args":["--port","8080"]}"#,
            a,
        ),
        "run spec",
    );
    let run_json = encoded(a, { encode_run_spec_json(&run_spec, a) });
    assert_eq!(must_ok(decode_run_spec_json(run_json.as_str(), a), "rt run"), run_spec);

    // Unknown field on TestSpec refused.
    let err = must_err(
        decode_test_spec_json(r#"{"filter":"dst","emit":"jit"}"#, a),
        "emit on TestSpec must be refused",
    );
    assert_eq!(err.shape(), Some(Shape::UnknownFields { count: 1 }));


}


#[test]
fn retired_certificate_options_are_rejected_by_json_specs() {
    let alloc = heap();
    for input in [r#"{"certify":true}"#, r#"{"matrix":"all_cfgs"}"#] {
        let error = must_err(decode_check_spec_json(input, alloc), "retired verification option");
        assert_eq!(error.shape(), Some(Shape::UnknownFields { count: 1 }));
    }
    let error = must_err(decode_check_spec_json(r#"{"debug":{"causal_parquet":true}}"#, alloc), "retired causal option");
    assert_eq!(error.path(), Some("debug"));
}
