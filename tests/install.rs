use std::fs;
use std::os::unix::fs::symlink;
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
        fs::create_dir_all(repo.join("rules")).unwrap();
        fs::write(repo.join("rules/AGENTS.md"), "Shared rules\n").unwrap();
        Self { root, home, repo }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.root.join("account"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file");
        command
    }

    fn installer(&self, options: &[&str]) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_kaizen"));
        command.arg("install").args(options).current_dir(&self.repo);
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
    success(
        fixture
            .installer(&[])
            .env("PATH", &fixture.root)
            .output()
            .unwrap(),
    );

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
fn plan_lists_changes_without_writing_or_running_git() {
    let fixture = Fixture::new();
    fixture.manifest(&format!("example/skills {PIN} packages/demo\n"));
    fs::create_dir(fixture.repo.join("skills/local")).unwrap();

    let plan = success(
        fixture
            .installer(&["--plan"])
            .env("PATH", &fixture.root)
            .output()
            .unwrap(),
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
