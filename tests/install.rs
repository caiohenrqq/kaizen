use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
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

    fn install(&self, options: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kaizen"))
            .arg("install")
            .args(options)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.root.join("account"))
            .env("PATH", &self.root)
            .env("NPX_LOG", self.root.join("npx-arguments"))
            .output()
            .unwrap()
    }

    fn manifest(&self, contents: &str) {
        fs::create_dir_all(self.repo.join("skills")).unwrap();
        fs::write(self.repo.join("skills/upstream.txt"), contents).unwrap();
    }

    fn upstream(&self) {
        self.manifest(&format!("example/skills {PIN} demo\n"));
        let npx = self.root.join("npx");
        fs::write(
            &npx,
            concat!(
                "#!/bin/sh\n",
                "set -eu\n",
                "printf '%s\\n' \"$@\" >> \"$NPX_LOG\"\n",
                "/bin/mkdir -p \"$HOME/.agents/skills/demo\"\n",
                "printf '%s\\n' 'Upstream skill' > \"$HOME/.agents/skills/demo/SKILL.md\"\n"
            ),
        )
        .unwrap();
        fs::set_permissions(npx, fs::Permissions::from_mode(0o755)).unwrap();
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
fn plan_lists_changes_without_writing_or_running_npx() {
    let fixture = Fixture::new();
    fixture.upstream();
    fs::create_dir(fixture.repo.join("skills/local")).unwrap();

    let plan = success(fixture.install(&["--plan"]));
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
    assert!(!fixture.root.join("npx-arguments").exists());
}

#[test]
fn foreign_file_or_dangling_link_blocks_install_before_any_changes() {
    let fixture = Fixture::new();
    fixture.upstream();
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
    assert!(!fixture.root.join("npx-arguments").exists());

    fs::remove_file(&target).unwrap();
    symlink("missing", &target).unwrap();
    assert_eq!(fixture.install(&[]).status.code(), Some(1));
    assert_eq!(fs::read_link(target).unwrap(), Path::new("missing"));
}

#[test]
fn installs_a_pinned_upstream_skill_only_once() {
    let fixture = Fixture::new();
    fixture.upstream();
    success(fixture.install(&[]));

    for dir in [".claude/skills", ".agents/skills"] {
        let skill = fixture.home.join(dir).join("demo/SKILL.md");
        assert_eq!(fs::read_to_string(skill).unwrap(), "Upstream skill\n");
    }
    assert!(success(fixture.install(&[])).contains("No changes"));
    assert_eq!(
        fs::read_to_string(fixture.root.join("npx-arguments")).unwrap(),
        format!(
            "skills\nadd\nexample/skills@{PIN}\n-g\n-a\nclaude-code\ncodex\n--skill\ndemo\n-y\n"
        )
    );
}
