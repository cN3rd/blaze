//! Strict inline command specs, decoded into the same argv as ordinary CLI options.

pub(super) fn expand(words: &[String]) -> Result<Vec<String>, (&str, String)> {
    let Some(sub) = words.get(1).map(String::as_str) else { return Ok(words.to_vec()) };
    if !matches!(sub, "build" | "test" | "run" | "check")
        || !words.get(2).is_some_and(|word| word.trim_start().starts_with('{'))
    {
        return Ok(words.to_vec());
    }
    if words.len() != 3 {
        return Err((sub, "inline JSON spec cannot be mixed with extra CLI flags; put all options inside the JSON object".into()));
    }
    let input = words[2].trim_start();
    serde_json::from_str::<serde_json::Value>(input).map_err(|error| (sub, error.to_string()))?;
    let alloc = blaze_own::Heap::process().alloc();
    let argv =
        match sub {
            "build" => blaze_api::decode_build_spec_json(input, alloc)
                .map(|spec| spec.to_cli_argv_in(alloc)),
            "test" => blaze_api::decode_test_spec_json(input, alloc)
                .map(|spec| spec.to_cli_argv_in(alloc)),
            "run" => {
                blaze_api::decode_run_spec_json(input, alloc).map(|spec| spec.to_cli_argv_in(alloc))
            }
            "check" => blaze_api::decode_check_spec_json(input, alloc)
                .map(|spec| spec.to_cli_argv_in(alloc)),
            _ => unreachable!(),
        }
        .map_err(|error| (sub, error.to_string()))?;
    if argv.iter().any(|arg| arg.as_str().contains('\0')) {
        return Err((sub, "inline JSON arguments cannot contain NUL bytes".into()));
    }
    Ok(argv.iter().map(|arg| arg.as_str().to_owned()).collect())
}

pub(super) fn render_error(sub: &str, detail: &str, caps: blaze_report::frame::Caps) -> String {
    use blaze_report::frame::{FixBox, FixOption, fix_box, message};

    let example_json = match sub {
        "build" => {
            r#"blaze build '{"packages":["blaze-api"],"emit":"precompiled","profile":"release"}'"#
        }
        "test" => r#"blaze test '{"packages":["blaze-api"],"filter":"dst"}'"#,
        "run" => r#"blaze run '{"packages":["demo"],"bin":"app","args":["--help"]}'"#,
        _ => r#"blaze check '{"packages":["blaze-api"]}'"#,
    };
    let example_cli = match sub {
        "build" => "blaze build -p blaze-api --emit=precompiled --release",
        "test" => "blaze test -p blaze-api -- dst",
        "run" => "blaze run -p demo --bin app -- --help",
        _ => "blaze check -p blaze-api",
    };
    let options = [
        FixOption {
            label: "Pass a valid JSON spec",
            file_hint: "",
            command: example_json,
            code_lines: &[],
        },
        FixOption {
            label: "Or pass the arguments directly",
            file_hint: "",
            command: example_cli,
            code_lines: &[],
        },
    ];
    let alloc = blaze_own::Heap::process().alloc();
    let mut rendered = blaze_own::cap::String::new();
    message(
        &mut rendered,
        blaze_report::Severity::Error,
        &format!("invalid `{sub}` JSON spec: {detail}"),
        &[],
        caps,
        alloc,
    );
    fix_box(&mut rendered, &FixBox { title: "fix", options: &options }, caps, alloc);
    rendered.as_str().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).into()).collect()
    }

    #[test]
    fn cli_emit_shorthand_and_inline_json_build_spec_with_fix_box() {
        let valid = expand(&args(&[
            "blaze",
            "build",
            r#"{"packages":["blaze-api","blaze-repl"],"emit":"precompiled","profile":"release"}"#,
        ]))
        .unwrap();
        assert_eq!(valid[0..2], ["blaze", "build"]);
        assert!(valid.windows(2).any(|pair| pair == ["-p", "blaze-api"]));
        assert!(valid.windows(2).any(|pair| pair == ["--emit", "precompiled"]));
        assert!(valid.contains(&"--release".into()));
        let standalone = expand(&args(&[
            "blaze",
            "build",
            r#"{"emit":{"standalone":{"link":"full","lto":"full"}},"profile":"release"}"#,
        ]))
        .unwrap();
        assert!(standalone.windows(2).any(|pair| pair == ["--lto", "full"]));
        let invalid = args(&["blaze", "build", r#"{"emit":"lazy","bogus":1}"#]);
        let (sub, error) = expand(&invalid).unwrap_err();
        let rendered = render_error(sub, &error, blaze_report::frame::Caps::LINES);
        assert!(
            rendered.contains("invalid `build` JSON spec")
                && rendered.contains("blaze build -p blaze-api"),
            "{rendered}"
        );
        assert!(
            expand(&args(&["blaze", "build", "{}", "--release"]))
                .unwrap_err()
                .1
                .contains("cannot be mixed")
        );
        assert_eq!(
            expand(&args(&["blaze", "build", "-p", "app"])).unwrap(),
            args(&["blaze", "build", "-p", "app"])
        );
    }
}
