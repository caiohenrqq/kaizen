use std::process::Command;

#[test]
fn help_lists_the_available_options() {
    let output = Command::new(env!("CARGO_BIN_EXE_kaizen"))
        .arg("--help")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(output.stderr, b"");
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(include_str!("../README.md").contains(&format!("$ kaizen --help\n{help}```")));
    assert!(help.contains("Usage: kaizen [OPTIONS] [COMMAND]"));
    assert!(help.contains("--version"));
    assert!(help.contains("check <FILE>"));
    assert!(help.contains("install [--plan]"));
}

#[test]
fn version_matches_the_package_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_kaizen"))
        .arg("--version")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(output.stderr, b"");
    assert_eq!(
        output.stdout,
        concat!("kaizen ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
}

#[test]
fn unexpected_arguments_fail_with_usage_hint() {
    for args in [
        &["unknown"][..],
        &["--version", "extra"],
        &["check"],
        &["check", "--skills", "extra"],
        &["check", "rules/AGENTS.md", "extra"],
        &["install", "--unknown"],
        &["install", "--plan", "extra"],
        &["stats", "--weeks"],
        &["stats", "--weeks", "0"],
        &["stats", "--weeks", "-1"],
        &["stats", "--weeks", "2", "--weeks", "3"],
        &["stats", "--json", "--json"],
        &["stats", "--unknown"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kaizen"))
            .args(args)
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stdout, b"");
        assert!(String::from_utf8(output.stderr).unwrap().contains("--help"));
    }
}

#[test]
fn check_reports_the_file_and_line_on_failure() {
    let output = Command::new(env!("CARGO_BIN_EXE_kaizen"))
        .args(["check", "rules/probation.md"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("rules/probation.md:1: missing ## Core")
    );
}

#[test]
fn check_skills_accepts_the_repository_skills() {
    let output = Command::new(env!("CARGO_BIN_EXE_kaizen"))
        .args(["check", "--skills"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
