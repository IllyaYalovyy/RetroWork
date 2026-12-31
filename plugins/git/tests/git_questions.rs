//! Git asks the user for what the programs that it runs need to know.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use retrowork_git::GitModule;
use retrowork_host::{errands::Errands, work::Works};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Module, ModuleManifest, NameRequest, Platform,
    ViewContent, ViewEvent, ViewId, ViewTarget, here,
};
use retrowork_projects::{ProjectWorkspace, ProjectsModule, VIEW_TREE, config::ProjectConfig};
use semver::Version;

const LIMIT: Duration = Duration::from_secs(30);

/// Shares the program that passes questions on, as the application does.
struct ErrandsModule;

impl Module for ErrandsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.errands", "Errands", Version::new(1, 0, 0))
    }

    fn works(&self, works: &mut Works) {
        works.share(Errands(env!("CARGO_BIN_EXE_retrowork-git-errands").into()));
    }

    fn activate(&self, _: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        Ok(())
    }
}

/// A folder with a project in `work`, which is a repository with one commit.
struct Fixture {
    folder: tempfile::TempDir,
    root: PathBuf,
    platform: Platform,
}

impl Fixture {
    /// `prepare` gets the folder of the repository before it is opened.
    fn new(prepare: impl FnOnce(&Path)) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("work");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.org"]);
        ProjectConfig::new("work".into(), "projects.files".into(), Vec::new())
            .create(here().files(), &root)
            .unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "Begin"]);
        prepare(&root);
        let mut platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(GitModule)
            .module(ErrandsModule)
            .build();
        platform.shell_mut().show_view(ViewId::literal(VIEW_TREE));
        platform.flush_requests().unwrap();
        let open = ViewEvent::InputSubmitted(root.display().to_string());
        platform.view_event(&view(VIEW_TREE), open).unwrap();
        let mut fixture = Self {
            folder,
            root,
            platform,
        };
        fixture.settle("the project is open", |platform| {
            let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
            workspace.project().is_some() && !workspace.is_discovering()
        });
        fixture
    }

    #[track_caller]
    fn settle(&mut self, what: &str, is_so: impl Fn(&Platform) -> bool) {
        let end = Instant::now() + LIMIT;
        while !is_so(&self.platform) {
            let status = self.platform.shell().status().to_owned();
            assert!(Instant::now() < end, "{what}: {status}");
            self.platform.wait(Duration::from_millis(10));
            self.platform.pump();
        }
    }

    /// Waits for a question of a program.
    #[track_caller]
    fn asked(&mut self) -> NameRequest {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(request) = self.platform.program_question() {
                return request;
            }
            let status = self.platform.shell().status().to_owned();
            assert!(Instant::now() < end, "no question: {status}");
            self.platform.wait(Duration::from_millis(10));
            self.platform.pump();
        }
    }

    /// Waits until a command can be used, and runs it.
    fn execute(&mut self, command: &'static str) {
        let command = CommandId::literal(command);
        self.settle("the command can be used", |platform| {
            platform.command_disabled_reason(&command, None).is_none()
        });
        self.platform.execute(&command, None).unwrap();
    }
}

fn view(view: &'static str) -> ViewTarget {
    ViewTarget::View(ViewId::literal(view))
}

fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output();
    let output = output.unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_commit_is_signed_with_a_key_that_has_a_passphrase() {
    let mut fixture = Fixture::new(|root| {
        let key = root.parent().unwrap().join("key");
        let made = Command::new("ssh-keygen")
            .args([
                "-q", "-t", "ed25519", "-a", "1", "-C", "", "-N", "a secret", "-f",
            ])
            .arg(&key)
            .status();
        assert!(made.unwrap().success());
        git(root, &["config", "gpg.format", "ssh"]);
        git(root, &["config", "user.signingkey", key.to_str().unwrap()]);
        git(root, &["config", "commit.gpgsign", "true"]);
        fs::write(root.join("a.txt"), "two\n").unwrap();
        git(root, &["add", "a.txt"]);
    });
    let changes = ViewId::literal("git.changes");
    (fixture.platform).shell_mut().show_view(changes.clone());
    fixture.settle("the file can be committed", |platform| {
        match platform.view_content(&changes) {
            Some(ViewContent::Tree(tree)) => {
                (tree.input).is_some_and(|input| input.actions[0].enabled)
            }
            _ => false,
        }
    });
    let submit = ViewEvent::InputSubmitted("Sign it".into());
    let changes = ViewTarget::View(changes);
    fixture.platform.view_event(&changes, submit).unwrap();
    let asked = fixture.asked();
    assert!(
        asked.is_secret && asked.detail.contains("passphrase"),
        "{asked:?}"
    );
    fixture.platform.answer_name(asked, "a secret".into());
    fixture.settle("the commit is there", |platform| {
        platform.shell().status().starts_with("Created commit")
    });
    let commit = git(&fixture.root, &["cat-file", "commit", "HEAD"]);
    assert!(
        commit.contains("BEGIN SSH SIGNATURE") && commit.contains("Sign it"),
        "{commit}"
    );
}

#[test]
fn a_fetch_asks_for_a_password_and_fails_without_one() {
    let mut fixture = Fixture::new(|root| {
        // Another repository has one commit more.
        let folder = root.parent().unwrap();
        git(folder, &["clone", "-q", "work", "origin"]);
        let origin = folder.join("origin");
        git(&origin, &["config", "user.name", "Test"]);
        git(&origin, &["config", "user.email", "test@example.org"]);
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "Go on"]);
        // This stands for `ssh`. It asks as that does, and then runs the program here.
        let ssh = folder.join("ssh");
        let script = "answer=$(\"$SSH_ASKPASS\" \"$1's password: \") || exit 5\n\
                      [ \"$answer\" = sesame ] && exec sh -c \"$2\"\n";
        fs::write(&ssh, script).unwrap();
        let ssh = format!("sh '{}'", ssh.display());
        git(root, &["config", "core.sshCommand", &ssh]);
        git(root, &["config", "ssh.variant", "simple"]);
        let url = format!("ssh://computer{}", origin.display());
        git(root, &["remote", "add", "origin", &url]);
        git(root, &["config", "branch.main.remote", "origin"]);
        git(root, &["config", "branch.main.merge", "refs/heads/main"]);
    });
    let theirs = git(
        &fixture.folder.path().join("origin"),
        &["rev-parse", "HEAD"],
    );
    let known = |fixture: &Fixture| {
        git(
            &fixture.root,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/remotes/origin/main",
            ],
        )
    };

    fixture.execute("git.fetch");
    let asked = fixture.asked();
    assert_eq!(asked.detail.trim(), "computer's password:");
    assert!(asked.is_secret);
    fixture.platform.refuse_name(asked);
    let fetch = CommandId::literal("git.fetch");
    fixture.settle("Git gives up", |platform| {
        platform.command_disabled_reason(&fetch, None).is_none()
    });
    assert_eq!(known(&fixture), "");

    fixture.execute("git.fetch");
    let asked = fixture.asked();
    fixture.platform.answer_name(asked, "sesame".into());
    fixture.settle("Git is done", |platform| {
        platform.command_disabled_reason(&fetch, None).is_none()
    });
    assert_eq!(known(&fixture), theirs);
}
