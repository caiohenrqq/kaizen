use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const PIN: &str = "0123456789012345678901234567890123456789";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let candidate = std::env::temp_dir().join(format!(
                "kaizen-install-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate.canonicalize().unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        };
        let home = root.join("home");
        let repo = root.join("checkout");
        fs::create_dir(&home).unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        for program in ["git", "env", "rm", "sha256sum", "timeout"] {
            let source = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join(program))
                .find(|path| path.is_file())
                .unwrap();
            symlink(source, bin.join(program)).unwrap();
        }
        let gh = bin.join("gh");
        fs::write(&gh, include_str!("fixtures/release-gh")).unwrap();
        fs::set_permissions(gh, fs::Permissions::from_mode(0o755)).unwrap();
        let systemctl = bin.join("systemctl");
        fs::write(
            &systemctl,
            r#"#!/bin/sh
set -eu
[ "$1" = --user ] || exit 2
printf '%s\n' "$*" >> "$HOME/systemctl.log"
case "$2" in
    daemon-reload) ;;
    enable|disable)
        [ "$3" = --now ]
        action=$2
        shift 3
        for unit do
            case "$unit" in
                kaizen-retro.timer|kaizen-retro-daily.timer|kaizen-baseline.timer) ;;
                *) exit 2 ;;
            esac
            if [ "$action" = enable ]; then
                : > "$HOME/$unit-enabled"
            else
                rm -f "$HOME/$unit-enabled"
            fi
        done
        ;;
    is-active|is-enabled) [ -f "$HOME/$4-enabled" ] ;;
    *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(systemctl, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(repo.join("rules")).unwrap();
        fs::write(repo.join("rules/AGENTS.md"), "Shared rules\n").unwrap();
        Self { root, home, repo }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("HOME", &self.home)
            .env("FIXTURE_ROOT", &self.root)
            .env("FIXTURE_VERSION", env!("CARGO_PKG_VERSION"))
            .env("FIXTURE_REPOSITORY", env!("CARGO_PKG_REPOSITORY"))
            .env("XDG_CONFIG_HOME", "")
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("TMPDIR", &self.root)
            .env("CODEX_HOME", self.root.join("account"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file");
        command
    }

    fn installer(&self, options: &[&str]) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_kaizen"));
        command
            .arg("install")
            .args(options)
            .current_dir(&self.repo)
            .env("PATH", self.root.join("bin"));
        command
    }

    fn install(&self, options: &[&str]) -> Output {
        self.installer(options).output().unwrap()
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        success(
            self.command("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap(),
        )
    }

    fn manifest(&self, contents: &str) {
        fs::create_dir_all(self.repo.join("skills")).unwrap();
        fs::write(self.repo.join("skills/upstream.txt"), contents).unwrap();
    }

    fn route_upstream_locally(&self) -> PathBuf {
        let remotes = self.root.join("remotes");
        fs::create_dir_all(remotes.join("example")).unwrap();
        // Exercise the actual fetch using Git's URL rewriting in the fixture config.
        self.git(
            &self.root,
            &[
                "config",
                "--global",
                &format!("url.file://{}/.insteadOf", remotes.display()),
                "https://github.com/",
            ],
        );
        remotes.join("example/skills")
    }

    fn upstream(&self) -> (String, PathBuf) {
        let bare = self.route_upstream_locally();
        let source = self.root.join("upstream");
        fs::create_dir(&source).unwrap();
        self.git(&source, &["init", "--object-format=sha1"]);
        for name in ["demo", "other"] {
            let skill = source.join("packages").join(name);
            fs::create_dir_all(&skill).unwrap();
            fs::write(skill.join("SKILL.md"), "Pinned skill\n").unwrap();
        }
        self.git(&source, &["add", "."]);
        self.commit(&source);
        let commit = self.git(&source, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::write(source.join("packages/demo/SKILL.md"), "Newer skill\n").unwrap();
        self.commit(&source);
        self.git(&source, &["clone", "--bare", ".", bare.to_str().unwrap()]);

        self.manifest(&format!(
            "example/skills {commit} packages/demo\nexample/skills {commit} packages/other\n"
        ));
        (commit, bare)
    }

    fn commit(&self, source: &Path) {
        self.git(
            source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-am",
                "Update skills",
            ],
        );
    }

    fn store(&self, commit: &str) -> PathBuf {
        self.home
            .join(".local/share/kaizen/upstream/example/skills")
            .join(commit)
    }

    fn assert_link(&self, target: &str, source: &Path) {
        assert_eq!(fs::read_link(self.home.join(target)).unwrap(), source);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn installs_rules_when_skills_are_missing() {
    let fixture = Fixture::new();
    success(fixture.install(&[]));

    let rules = fixture.repo.join("rules/AGENTS.md");
    fixture.assert_link(".claude/CLAUDE.md", &rules);
    fixture.assert_link(".codex/AGENTS.md", &rules);
    assert!(!fixture.home.join(".agents").exists());
    assert!(!fixture.root.join("account").exists());
}

#[test]
fn links_local_skills_and_reports_no_changes_on_second_run() {
    let fixture = Fixture::new();
    fixture.manifest("# no upstream skills\n");
    let skill = fixture.repo.join("skills/local");
    fs::create_dir(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "Local skill").unwrap();

    success(fixture.install(&[]));
    fixture.assert_link(".claude/skills/local", &skill);
    fixture.assert_link(".agents/skills/local", &skill);
    assert!(success(fixture.install(&[])).contains("No changes"));
}

#[test]
fn plan_lists_changes_without_writing_or_downloading_assets() {
    let fixture = Fixture::new();
    fixture.manifest(&format!("example/skills {PIN} packages/demo\n"));
    fs::create_dir(fixture.repo.join("skills/local")).unwrap();

    let plan = success(fixture.install(&["--plan"]));
    let version = env!("CARGO_PKG_VERSION");
    assert!(plan.contains(&format!(
        "Install kaizen v{version} from the release at ~/.local/bin/kaizen"
    )));
    assert!(
        !fs::read_to_string(fixture.root.join("release.log"))
            .unwrap()
            .contains("download")
    );
    for entry in [
        ".claude/CLAUDE.md",
        ".codex/AGENTS.md",
        ".claude/skills/local",
        ".agents/skills/local",
        ".claude/skills/demo",
        ".agents/skills/demo",
        &format!("example/skills@{PIN}"),
    ] {
        assert!(plan.contains(entry), "{plan}");
    }
    assert!(fs::read_dir(&fixture.home).unwrap().next().is_none());
}

#[test]
fn foreign_file_or_dangling_link_blocks_install_before_any_changes() {
    let fixture = Fixture::new();
    fixture.manifest(&format!("example/skills {PIN} packages/demo\n"));
    fs::create_dir(fixture.home.join(".codex")).unwrap();
    let target = fixture.home.join(".codex/AGENTS.md");
    fs::write(&target, "Foreign rules").unwrap();

    let output = fixture.install(&[]);
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(target.to_str().unwrap()));
    assert!(error.contains("Move it aside"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "Foreign rules");
    assert!(!fixture.home.join(".claude").exists());
    assert!(!fixture.store(PIN).exists());

    fs::remove_file(&target).unwrap();
    symlink("missing", &target).unwrap();
    assert_eq!(fixture.install(&[]).status.code(), Some(1));
    assert_eq!(fs::read_link(target).unwrap(), Path::new("missing"));
}

#[test]
fn fetches_the_pin_once_for_multiple_skills() {
    let fixture = Fixture::new();
    let (commit, remote) = fixture.upstream();
    let foreign_index = fixture.root.join("foreign-index");
    fs::write(&foreign_index, "Foreign file").unwrap();
    let output = success(
        fixture
            .installer(&[])
            .env("GIT_INDEX_FILE", &foreign_index)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read_to_string(foreign_index).unwrap(), "Foreign file");
    assert_eq!(output.matches("Fetch ").count(), 1);

    let store = fixture.store(&commit);
    assert_eq!(
        fs::read_to_string(store.join(".git/HEAD")).unwrap().trim(),
        commit
    );
    assert_eq!(
        fs::read_to_string(store.join(".git/shallow"))
            .unwrap()
            .trim(),
        commit
    );
    for dir in [".claude/skills", ".agents/skills"] {
        for name in ["demo", "other"] {
            let target = format!("{dir}/{name}");
            fixture.assert_link(&target, &store.join("packages").join(name));
            let skill = fixture.home.join(target).join("SKILL.md");
            assert_eq!(fs::read_to_string(skill).unwrap(), "Pinned skill\n");
        }
    }
    fs::rename(remote, fixture.root.join("offline")).unwrap();
    assert!(success(fixture.install(&[])).contains("No changes"));
}

#[test]
fn failed_fetch_removes_the_new_checkout_and_preserves_foreign_directories() {
    let fixture = Fixture::new();
    fixture.route_upstream_locally();
    fixture.manifest(&format!("example/skills {PIN} packages/demo\n"));
    let store = fixture.store(PIN);

    fs::create_dir_all(&store).unwrap();
    let foreign = store.join("keep");
    fs::write(&foreign, "Foreign file").unwrap();
    let output = fixture.install(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("Move it aside")
    );
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "Foreign file");

    fs::rename(&store, fixture.root.join("saved")).unwrap();
    let output = fixture.install(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("git fetch failed")
    );
    assert!(!store.exists());
    assert!(!fixture.home.join(".claude").exists());
}

#[test]
fn rejects_a_missing_skill_file_before_linking() {
    let fixture = Fixture::new();
    let (commit, _) = fixture.upstream();
    fixture.manifest(&format!("example/skills {commit} packages\n"));

    let output = fixture.install(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("packages/SKILL.md")
    );
    assert!(!fixture.home.join(".claude").exists());
}

#[test]
fn rejects_paths_outside_the_pin_before_writing() {
    let fixture = Fixture::new();
    for path in ["/demo", "packages/../demo"] {
        fixture.manifest(&format!("example/skills {PIN} {path}\n"));
        let output = fixture.install(&["--plan"]);
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("upstream.txt:1")
        );
    }
    assert!(fs::read_dir(&fixture.home).unwrap().next().is_none());
}

const EVENTS: [(&str, &str); 4] = [
    ("SessionStart", "session_start:1:0"),
    ("UserPromptSubmit", "user_prompt_submit:0:0"),
    ("PreCompact", "pre_compact:0:0"),
    ("SessionEnd", "session_end:0:0"),
];

fn fake_codex(fixture: &Fixture, hook_exe: &Path, fake_hash: &str) {
    let bin = fixture.root.join("bin/codex");
    let items: Vec<_> = EVENTS
        .iter()
        .map(|(event, key)| {
            serde_json::json!({
                "key": format!("PROBE/hooks.json:{key}"),
                "sourcePath": "PROBE/hooks.json",
                "handlerType": "command",
                "command": format!("'{}' hook codex:{event}", hook_exe.display()),
                "currentHash": fake_hash,
            })
        })
        .collect();
    let response = serde_json::json!({"id":2, "result":{"data":[{"hooks":items}]}});
    let shell_json = response
        .to_string()
        .replace('\'', "'\\''")
        .replace("PROBE", "'\"$CODEX_HOME\"'");
    fs::write(&bin, format!("#!/bin/sh\n[ \"$1\" = app-server ] || exit 2\nread -r first\nread -r ready\nread -r request\ncase \"$request\" in *hooks/list*) ;; *) exit 3 ;; esac\nprintf '%s\\n' '{shell_json}'\n")).unwrap();
    fs::set_permissions(bin, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn merges_existing_hooks_and_trust_without_reformatting_or_duplicating() {
    let fixture = Fixture::new();
    let claude = fixture.home.join(".claude/settings.json");
    let codex = fixture.home.join(".codex/hooks.json");
    let config = fixture.home.join(".codex/config.toml");
    let mut directories = vec![fixture.home.join(".codex")];
    for name in ["sample-a", "sample-b"] {
        let account = fixture
            .home
            .join(".local/share/codex-cli-accounts")
            .join(name);
        fs::create_dir_all(&account).unwrap();
        symlink(&codex, account.join("hooks.json")).unwrap();
        symlink(&config, account.join("config.toml")).unwrap();
        directories.push(account);
    }
    let foreign = r#"{ "hooks" : [{"type":"command","command":"printf sample"}] }"#;
    let claude_original = format!(
        "{{\n\t\"z\" : [1,  2],\n\t\"hooks\" : {{\"SessionStart\" : [{foreign}]}},\n\t\"a\":true\n}}\n"
    );
    let codex_original = format!(
        "{{\n    \"hooks\": {{\n        \"SessionStart\": [\n            {foreign}\n        ]\n    }}\n}}\n"
    );
    let config_original = "# Settings\n[hooks.state]\n\"sample:session_start:0:0\" = { enabled = false } # Keep this\n";
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    fs::write(&claude, &claude_original).unwrap();
    fs::write(&codex, &codex_original).unwrap();
    fs::write(&config, config_original).unwrap();

    let hook_exe = fixture.home.join(".local/bin/kaizen");
    let fake_hash = format!("sha256:{}", "0".repeat(64));
    fake_codex(&fixture, &hook_exe, &fake_hash);

    let plan = success(fixture.install(&["--plan"]));
    assert!(plan.contains("Merge hooks"));
    assert!(plan.contains("Record Codex hook trust"));
    assert_eq!(fs::read_to_string(&claude).unwrap(), claude_original);
    assert_eq!(fs::read_to_string(&codex).unwrap(), codex_original);
    assert_eq!(fs::read_to_string(&config).unwrap(), config_original);
    assert!(!hook_exe.exists());
    assert!(!claude.with_added_extension("kaizen.bak").exists());

    success(fixture.install(&[]));
    for (target, original) in [
        (&claude, claude_original.as_str()),
        (&codex, codex_original.as_str()),
        (&config, config_original),
    ] {
        assert_eq!(
            fs::read_to_string(target.with_added_extension("kaizen.bak")).unwrap(),
            original
        );
    }
    let merged_claude = fs::read_to_string(&claude).unwrap();
    let merged_codex = fs::read_to_string(&codex).unwrap();
    let merged_config = fs::read_to_string(&config).unwrap();
    assert!(merged_claude.contains(foreign));
    assert!(merged_claude.contains("\n\t\"z\" : [1,  2],\n\t\"hooks\" : "));
    assert!(merged_claude.contains("\n\t\"a\":true\n"));
    assert!(merged_codex.contains(foreign));
    assert!(merged_config.starts_with(config_original));
    let settings: serde_json::Value = serde_json::from_str(&merged_claude).unwrap();
    let hooks = &settings["hooks"];
    assert_eq!(hooks["PostToolUse"][0]["matcher"], "Bash");
    assert_eq!(hooks["PostToolUseFailure"][0]["matcher"], "Bash");
    let config = merged_config.parse::<toml_edit::DocumentMut>().unwrap();
    for directory in &directories {
        for (_, key) in EVENTS {
            let expected = format!("{}:{key}", directory.join("hooks.json").display());
            assert_eq!(
                config["hooks"]["state"][&expected]["trusted_hash"].as_str(),
                Some(fake_hash.as_str())
            );
        }
        if *directory != fixture.home.join(".codex") {
            assert!(directory.join("config.toml").is_symlink());
            assert!(directory.join("hooks.json").is_symlink());
        }
    }
    assert_eq!(config["hooks"]["state"].as_table().unwrap().len(), 13);
    assert!(success(fixture.install(&[])).contains("No changes"));
    assert_eq!(fs::read_to_string(&claude).unwrap(), merged_claude);
    assert_eq!(fs::read_to_string(&codex).unwrap(), merged_codex);
    assert_eq!(
        fs::read_to_string(fixture.home.join(".codex/config.toml")).unwrap(),
        merged_config
    );
}

#[test]
fn refuses_to_replace_malformed_settings() {
    let fixture = Fixture::new();
    let settings = fixture.home.join(".claude/settings.json");
    fs::create_dir(settings.parent().unwrap()).unwrap();
    fs::write(&settings, r#"{"hooks":[]}"#).unwrap();
    let output = fixture.install(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&settings).unwrap(), r#"{"hooks":[]}"#);
    assert!(!fixture.home.join(".codex").exists());
    assert!(!fixture.home.join(".local/bin/kaizen").exists());
}

#[test]
fn plans_and_installs_retro_and_baseline_timers() {
    let fixture = Fixture::new();
    let units = fixture.home.join(".config/systemd/user");
    let service = units.join("kaizen-retro.service");
    let timer = units.join("kaizen-retro.timer");
    let daily_service = units.join("kaizen-retro-daily.service");
    let daily_timer = units.join("kaizen-retro-daily.timer");
    let plan = success(fixture.install(&["--plan"]));
    assert!(plan.contains("kaizen-retro.service"));
    assert!(plan.contains("kaizen-retro.timer (Fri *-*-* 17:00:00, persistent)"));
    assert!(plan.contains("kaizen-retro-daily.service"));
    assert!(plan.contains("kaizen-retro-daily.timer (*-*-* 18:00:00, persistent)"));
    assert!(plan.contains("kaizen-baseline.timer (Sat *-*-* 17:00:00 UTC, persistent)"));
    assert!(!units.exists());
    assert!(!fixture.home.join("systemctl.log").exists());

    fs::create_dir_all(&units).unwrap();
    fs::write(&timer, "Foreign timer").unwrap();
    assert!(!fixture.install(&[]).status.success());
    assert_eq!(fs::read_to_string(&timer).unwrap(), "Foreign timer");
    assert!(!service.exists());
    fs::remove_file(&timer).unwrap();

    success(fixture.install(&[]));
    let unit = fs::read_to_string(&service).unwrap();
    assert!(unit.contains(&format!("WorkingDirectory={}\n", fixture.repo.display())));
    assert!(unit.contains("ExecStart=%h/.local/bin/kaizen retro\n"));
    assert!(
        fs::read_to_string(&timer)
            .unwrap()
            .contains("OnCalendar=Fri *-*-* 17:00:00\nPersistent=true\n")
    );
    assert!(
        fs::read_to_string(&daily_service)
            .unwrap()
            .contains("ExecStart=%h/.local/bin/kaizen retro --daily\n")
    );
    assert!(
        fs::read_to_string(&daily_timer)
            .unwrap()
            .contains("OnCalendar=*-*-* 18:00:00\nPersistent=true\n")
    );
    assert!(
        fs::read_to_string(units.join("kaizen-baseline.service"))
            .unwrap()
            .contains("ExecStart=%h/.local/bin/kaizen eval --baseline --scheduled\n")
    );
    assert!(
        fs::read_to_string(units.join("kaizen-baseline.timer"))
            .unwrap()
            .contains("OnCalendar=Sat *-*-* 17:00:00 UTC\nPersistent=true\n")
    );
    assert!(success(fixture.install(&[])).contains("No changes"));
    let calls = fs::read_to_string(fixture.home.join("systemctl.log")).unwrap();
    assert_eq!(calls.matches("--user daemon-reload").count(), 1);
    assert_eq!(
        calls
            .matches("--user enable --now kaizen-retro.timer kaizen-retro-daily.timer kaizen-baseline.timer")
            .count(),
        1
    );
}

#[test]
fn installs_timer_in_the_xdg_config_home() {
    let fixture = Fixture::new();
    let config = fixture.root.join("custom");
    let units = config.join("systemd/user");
    for args in [&["--plan"][..], &[]] {
        let output = success(
            fixture
                .installer(args)
                .env("XDG_CONFIG_HOME", &config)
                .output()
                .unwrap(),
        );
        assert!(output.contains(units.to_str().unwrap()));
        for unit in [
            "kaizen-retro.service",
            "kaizen-retro.timer",
            "kaizen-retro-daily.service",
            "kaizen-retro-daily.timer",
            "kaizen-baseline.service",
            "kaizen-baseline.timer",
        ] {
            assert_eq!(units.join(unit).is_file(), args.is_empty());
        }
    }
    assert!(!fixture.home.join(".config/systemd/user").exists());
}

#[test]
fn installs_opt_in_claude_advisories_once_and_keeps_existing_hooks() {
    let fixture = Fixture::new();
    let claude = fixture.home.join(".claude/settings.json");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    let foreign = r#"{"hooks": [{"type":"command","command":"printf sample"}]}"#;
    fs::write(&claude, format!(r#"{{"hooks":{{"Stop":[{foreign}]}}}}"#)).unwrap();
    success(fixture.install(&[]));
    let default = fs::read_to_string(&claude).unwrap();
    assert!(default.contains(foreign));
    assert!(!default.contains("claude:advisory:"));

    let config = fixture.home.join(".config/kaizen/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "advisory = [\"who-implements\"]\n").unwrap();
    success(fixture.install(&[]));
    let prompt_only = fs::read_to_string(&claude).unwrap();
    assert!(prompt_only.contains("claude:advisory:who-implements"));
    assert!(!prompt_only.contains("claude:advisory:stop-continue"));

    fs::write(
        &config,
        "advisory = [\"stop-continue\", \"who-implements\"]\n",
    )
    .unwrap();
    success(fixture.install(&[]));
    let installed = fs::read_to_string(&claude).unwrap();
    assert!(installed.contains(foreign));
    let settings: serde_json::Value = serde_json::from_str(&installed).unwrap();
    let hooks = &settings["hooks"];
    for (event, name) in [
        ("Stop", "stop-continue"),
        ("UserPromptSubmit", "who-implements"),
    ] {
        let groups = hooks[event].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        let command = groups[1]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.ends_with(&format!(" hook claude:advisory:{name}")));
    }
    assert!(
        hooks["UserPromptSubmit"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook claude:UserPromptSubmit")
    );
    let codex = fs::read_to_string(fixture.home.join(".codex/hooks.json")).unwrap();
    assert!(!codex.contains("advisory"));
    success(fixture.install(&[]));
    assert_eq!(fs::read_to_string(claude).unwrap(), installed);
}

#[test]
fn replaces_a_build_symlink_with_a_verified_executable_for_both_hooks() {
    let f = Fixture::new();
    let target = f.home.join(".local/bin/kaizen");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let build = f.root.join("build");
    fs::write(&build, "local build").unwrap();
    symlink(&build, &target).unwrap();

    success(f.install(&[]));
    let meta = target.symlink_metadata().unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.mode() & 0o777, 0o755);
    assert!(f.root.join("version-checked").exists());
    assert!(!target.with_extension("previous").exists());
    assert_eq!(fs::read_to_string(&build).unwrap(), "local build");
    let installed = fs::read(&target).unwrap();
    fs::write(build, "unfinished build").unwrap();
    assert_eq!(fs::read(&target).unwrap(), installed);
    for settings in [".claude/settings.json", ".codex/hooks.json"] {
        let json = fs::read_to_string(f.home.join(settings)).unwrap();
        assert!(json.contains(&format!("'{}' hook ", target.display())));
    }
}

#[test]
fn failed_updates_preserve_the_binary_and_clean_up_staging() {
    for (marker, reason) in [
        ("missing-asset", "checksum assets"),
        ("failed-download", "gh release download"),
        ("bad-checksum", "SHA-256 mismatch"),
        ("failed-attestation", "gh attestation verify"),
        ("bad-version", "--version does not match"),
    ] {
        let f = Fixture::new();
        let dir = f.home.join(".local/bin");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("kaizen");
        fs::write(&target, "original").unwrap();
        fs::write(f.root.join(marker), "").unwrap();
        let output = f.install(&[]);
        assert!(!output.status.success(), "{marker}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(reason), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(dir.join(".kaizen-install.lock").is_file());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
        assert_eq!(
            f.root.join("version-checked").exists(),
            marker == "bad-version"
        );
        if marker == "bad-checksum" {
            assert!(
                !fs::read_to_string(f.root.join("release.log"))
                    .unwrap()
                    .contains("attestation")
            );
        }
    }
}

#[test]
fn backs_up_the_previous_binary_and_leaves_a_current_install_untouched() {
    let f = Fixture::new();
    let target = f.home.join(".local/bin/kaizen");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let previous = target.with_extension("previous");
    fs::write(&previous, "oldest").unwrap();
    fs::write(&target, "previous").unwrap();
    success(f.install(&[]));
    assert_eq!(fs::read(&previous).unwrap(), b"previous");
    let ino = target.metadata().unwrap().ino();
    for args in [&["--plan"][..], &[]] {
        let output = success(f.install(args));
        assert!(output.contains(&format!("kaizen v{} is current", env!("CARGO_PKG_VERSION"))));
        assert_eq!(target.metadata().unwrap().ino(), ino);
        assert_eq!(fs::read(&previous).unwrap(), b"previous");
    }
    let log = fs::read_to_string(f.root.join("release.log")).unwrap();
    assert_eq!(log.matches("attestation verify").count(), 3);
    assert_eq!(
        log.matches(&format!("attestation verify {} ", target.display()))
            .count(),
        2
    );
    assert_eq!(log.matches("--output /").count(), 1);
}

#[test]
fn release_trust_ignores_a_fork_and_needs_no_origin() {
    let f = Fixture::new();
    f.git(&f.repo, &["init"]);
    f.git(
        &f.repo,
        &["remote", "add", "origin", "git@github.com:example/fork.git"],
    );
    success(f.install(&[]));
    f.git(&f.repo, &["remote", "remove", "origin"]);
    assert!(success(f.install(&["--plan"])).contains("is current"));
    let log = fs::read_to_string(f.root.join("release.log")).unwrap();
    let repo = env!("CARGO_PKG_REPOSITORY")
        .strip_prefix("https://github.com/")
        .unwrap();
    assert!(
        log.lines()
            .all(|line| line.contains(&format!("--repo {repo} ")))
    );
    assert!(log.contains(&format!(
        "--signer-workflow {repo}/.github/workflows/release.yml"
    )));
}

#[test]
fn refuses_to_report_current_when_installed_attestation_fails() {
    let f = Fixture::new();
    success(f.install(&[]));
    let target = f.home.join(".local/bin/kaizen");
    let ino = target.metadata().unwrap().ino();
    fs::write(f.root.join("failed-attestation"), "").unwrap();
    for args in [&["--plan"][..], &[]] {
        let output = f.install(args);
        assert!(!output.status.success());
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("gh attestation verify")
        );
        assert!(
            !String::from_utf8(output.stdout)
                .unwrap()
                .contains("is current")
        );
        assert_eq!(target.metadata().unwrap().ino(), ino);
        assert!(!target.with_extension("previous").exists());
    }
}

#[test]
fn reinstalls_a_matching_binary_without_owner_execute_permission() {
    let f = Fixture::new();
    success(f.install(&[]));
    let target = f.home.join(".local/bin/kaizen");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o655)).unwrap();
    let ino = target.metadata().unwrap().ino();
    assert!(success(f.install(&["--plan"])).contains("Install kaizen"));
    assert_eq!(target.metadata().unwrap().mode() & 0o777, 0o655);
    success(f.install(&[]));
    assert_eq!(target.metadata().unwrap().mode() & 0o777, 0o755);
    assert_eq!(
        target.with_extension("previous").metadata().unwrap().ino(),
        ino
    );
}

#[test]
fn rejects_group_or_world_writable_bin_before_creating_the_lock() {
    let f = Fixture::new();
    let dir = f.home.join(".local/bin");
    fs::create_dir_all(&dir).unwrap();
    for mode in [0o775, 0o757] {
        fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        let output = f.install(&[]);
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(dir.to_str().unwrap()), "{error}");
        assert!(error.contains("writable by group or others"), "{error}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[test]
fn bounds_all_release_commands_and_reports_timeouts() {
    let f = Fixture::new();
    let timeout = f.root.join("bin/timeout");
    fs::remove_file(&timeout).unwrap();
    fs::write(
        &timeout,
        r#"#!/bin/sh
set -eu
[ "$1 $2" = "-s KILL" ]
printf '%s\n' "$*" >> "$FIXTURE_ROOT/timeout.log"
if [ -e "$FIXTURE_ROOT/expire" ]; then exit 124; fi
shift 3
exec "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(timeout, fs::Permissions::from_mode(0o755)).unwrap();
    success(f.install(&[]));
    let log = fs::read_to_string(f.root.join("timeout.log")).unwrap();
    assert_eq!(log.matches("-s KILL 30 gh release view").count(), 1);
    assert_eq!(log.matches("-s KILL 120 gh release download").count(), 2);
    assert_eq!(log.matches("-s KILL 120 gh attestation verify").count(), 1);
    assert_eq!(log.matches("-s KILL 30 sha256sum").count(), 1);
    assert!(
        log.lines()
            .any(|line| line.starts_with("-s KILL 30 /") && line.ends_with(" --version"))
    );
    fs::write(f.root.join("expire"), "").unwrap();
    let output = f.install(&[]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("gh release view timed out after 30 s")
    );
}

#[test]
fn waits_for_the_install_lock_before_checking_the_current_binary() {
    let f = Fixture::new();
    success(f.install(&[]));
    let dir = f.home.join(".local/bin");
    let lock = fs::File::open(dir.join(".kaizen-install.lock")).unwrap();
    lock.lock().unwrap();
    fs::remove_file(f.root.join("release.log")).unwrap();
    let mut child = f
        .installer(&[])
        .stdout(process::Stdio::piped())
        .stderr(process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert!(
        line.contains("Waiting for another kaizen install"),
        "{line}"
    );
    assert!(!f.root.join("release.log").exists());
    assert!(child.try_wait().unwrap().is_none());
    fs::write(dir.join("kaizen"), "intervening change").unwrap();
    drop(lock);
    success(child.wait_with_output().unwrap());
    assert_eq!(
        fs::read(dir.join("kaizen.previous")).unwrap(),
        b"intervening change"
    );
}
