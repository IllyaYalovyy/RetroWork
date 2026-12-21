//! Native runs of an actual Linux installation and independent example packages.

use std::{ffi::OsStr, process::Command};

use super::*;
use retrowork_testkit::scenarios::{DROPPED_ABOUT, INSTALLED_APP, open_about_dialog};

const DESKTOP: &str = "share/applications/io.github.yalovyy.RetroWork.desktop";
const ICON: &str = "share/icons/hicolor/scalable/apps/io.github.yalovyy.RetroWork.svg";
const EXECUTABLE: &str = "bin/retrowork";
const UNINSTALLER: &str = "bin/retrowork-uninstall";
const WRAPPER: &str = "#!/bin/sh\nprintf 'user wrapper\\n'\n";
const INVENTORY: &str = "share/retrowork/third-party-licenses.html";
const SAMPLE_INVENTORY: &str = "share/retrowork/sample-plugin-licenses.html";
/// The worker that earlier releases installed beside the application.
const RETIRED_WORKER: &str = "share/retrowork/retrowork-module-analysis";

fn prefix(setup: &Setup) -> PathBuf {
    install_home(setup).join(".local")
}

fn install_home(setup: &Setup) -> PathBuf {
    setup.sockets.join("install home")
}

fn path_bin(setup: &Setup) -> PathBuf {
    install_home(setup).join("commands")
}

/// Keeps build tools in search order while hiding any host installation of RetroWork.
fn installer_path(setup: &Setup, inherited_path: &OsStr) -> Outcome<std::ffi::OsString> {
    let home = install_home(setup);
    io(
        fs::create_dir_all(home.join("unreachable-bin")),
        "create the directory behind an unreachable PATH entry",
    )?;
    io(
        fs::create_dir(path_bin(setup)),
        "create a user PATH directory",
    )?;
    let mut directories = vec![home.join("missing/../unreachable-bin"), path_bin(setup)];
    for (index, source) in std::env::split_paths(inherited_path).enumerate() {
        let Ok(source) = source.canonicalize() else {
            continue;
        };
        if !source.is_dir() || source == prefix(setup).join("bin") {
            continue;
        }
        if source.join("retrowork").symlink_metadata().is_err() {
            directories.push(source);
            continue;
        }
        let tools = setup.sockets.join(format!("install tools {index}"));
        io(fs::create_dir(&tools), "isolate tools from host RetroWork")?;
        for entry in io(fs::read_dir(source), "list the host tool directory")? {
            let entry = io(entry, "read the host tool entry")?;
            if entry.file_name() != "retrowork" && entry.path().is_file() {
                io(
                    std::os::unix::fs::symlink(entry.path(), tools.join(entry.file_name())),
                    "expose a host build tool to the installer",
                )?;
            }
        }
        directories.push(tools);
    }
    std::env::join_paths(directories)
        .map_err(|error| format!("cannot set the install test PATH: {error}"))
}

fn installer(action: &str, setup: &Setup) -> Command {
    let mut command = Command::new("bash");
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install.sh"))
        .arg(action)
        .env("HOME", install_home(setup));
    if let Some(home) = std::env::var_os("HOME") {
        for (variable, directory) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            if std::env::var_os(variable).is_none() {
                command.env(variable, Path::new(&home).join(directory));
            }
        }
    }
    command
}

fn examples(setup: &Setup) -> PathBuf {
    setup.sockets.join("author examples")
}

/// Confirms neither entry point takes ownership of a pre-existing wrapper.
fn preserve_wrapper(setup: &Setup, evidence: &Path, path: &OsStr) -> Outcome {
    let prefix = prefix(setup);
    let wrapper = prefix.join(EXECUTABLE);
    io(
        fs::create_dir_all(prefix.join("bin")),
        "create wrapper directory",
    )?;
    io(fs::write(&wrapper, WRAPPER), "seed user wrapper")?;
    let install = io(
        installer("install", setup).env("PATH", path).output(),
        "install over a wrapper",
    )?;
    let uninstall = io(
        installer("uninstall", setup).env("PATH", path).output(),
        "uninstall without an install record",
    )?;
    let reason = String::from_utf8_lossy(&install.stderr);
    if install.status.success()
        || !reason.contains("destination is not owned by RetroWork")
        || !reason.contains(EXECUTABLE)
        || !uninstall.status.success()
        || io(fs::read_to_string(&wrapper), "read the user wrapper")? != WRAPPER
        || prefix.join(UNINSTALLER).exists()
        || prefix.join(DESKTOP).exists()
    {
        return Err(format!(
            "installer did not preserve the wrapper: {install:?} {uninstall:?}"
        ));
    }
    io(fs::remove_file(wrapper), "remove the wrapper fixture")?;
    let wrapper = path_bin(setup).join("retrowork");
    io(fs::write(&wrapper, WRAPPER), "seed a PATH command")?;
    io(
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)),
        "make the PATH command executable",
    )?;
    let conflict = io(
        installer("install", setup).env("PATH", path).output(),
        "install with a PATH conflict",
    )?;
    let path_reason = String::from_utf8_lossy(&conflict.stderr);
    if conflict.status.success()
        || !path_reason.contains("retrowork already on PATH:")
        || io(fs::read_to_string(&wrapper), "read the PATH command")? != WRAPPER
        || prefix.join(EXECUTABLE).exists()
    {
        return Err(format!(
            "installer did not preserve the PATH command: {conflict:?}"
        ));
    }
    io(fs::remove_file(wrapper), "remove the PATH command fixture")?;
    let details = serde_json::json!({
        "install_refusal": reason.trim(),
        "path_conflict": path_reason.trim(),
        "uninstall": "Left the pre-existing wrapper intact"
    });
    io(
        fs::write(evidence.join("unowned-wrapper.json"), details.to_string()),
        "record wrapper protection",
    )
}

/// Rejects an update before replacing any prefix files when PATH resolves to a hard link.
fn preserve_hard_link(setup: &Setup, outside: &Path, path: &OsStr) -> Outcome<String> {
    use std::os::unix::fs::MetadataExt;

    let executable = prefix(setup).join(EXECUTABLE);
    let launcher = path_bin(setup).join("retrowork");
    let saved_launcher = setup.sockets.join("saved PATH launcher");
    io(
        fs::rename(&launcher, &saved_launcher),
        "save the managed launcher",
    )?;
    io(
        fs::hard_link(&executable, &launcher),
        "seed the hard-linked command",
    )?;
    let update = io(
        installer("install", setup)
            .current_dir(outside)
            .env("PATH", path)
            .output(),
        "update with a hard-linked PATH command",
    )?;
    let reason = String::from_utf8_lossy(&update.stderr);
    if update.status.success()
        || !reason.contains("retrowork already on PATH:")
        || io(
            fs::metadata(&executable),
            "read the executable inode after refusal",
        )?
        .ino()
            != io(
                fs::metadata(&launcher),
                "read the hard-link inode after refusal",
            )?
            .ino()
    {
        return Err(format!(
            "update changed an installation with a hard-linked command: {update:?}"
        ));
    }
    io(
        fs::rename(saved_launcher, launcher),
        "restore the managed launcher",
    )?;
    Ok(reason.trim().to_owned())
}

fn installed_version(outside: &Path, path: &OsStr) -> Outcome<String> {
    let version = io(
        Command::new("retrowork")
            .arg("--version")
            .current_dir(outside)
            .env("PATH", path)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output(),
        "query the installed version via PATH outside the checkout",
    )?;
    let version_text = String::from_utf8_lossy(&version.stdout);
    if !version.status.success()
        || !version_text.starts_with(concat!("RetroWork ", env!("CARGO_PKG_VERSION"), "\n"))
        || !version_text.contains("\nBuild profile: release\n")
        || !version_text.contains("\nTarget: ")
        || !version_text.contains("\nCompiler: rustc ")
    {
        return Err(format!("unexpected installed version output: {version:?}"));
    }
    Ok(version_text.into_owned())
}

/// Installs into a fresh home whose PATH reaches the default bin through a symlink.
fn install_through_bin_alias(setup: &Setup, outside: &Path, tools: &OsStr) -> Outcome<String> {
    let home = setup.sockets.join("alias home");
    let prefix = home.join(".local");
    let alias = home.join("on-path");
    io(
        fs::create_dir(&home),
        "create a fresh home for the PATH alias",
    )?;
    io(
        std::os::unix::fs::symlink(".local/bin", &alias),
        "put a dangling symlink on PATH",
    )?;
    let path = std::env::join_paths(std::iter::once(alias).chain(std::env::split_paths(tools)))
        .map_err(|error| format!("cannot set the alias test PATH: {error}"))?;
    let status = io(
        installer("install", setup)
            .env("HOME", &home)
            .env("PATH", &path)
            .current_dir(outside)
            .status(),
        "install with a symlink to the missing default bin directory",
    )?;
    if !status.success()
        || prefix
            .join(".retrowork-install-v1/path-launcher")
            .symlink_metadata()
            .is_ok()
    {
        return Err(format!(
            "the PATH alias install did not use the default bin directory: {status}"
        ));
    }
    let version = installed_version(outside, &path)?;
    let retired = prefix.join(RETIRED_WORKER);
    io(fs::write(&retired, ""), "seed an earlier release's worker")?;
    io(
        fs::hard_link(
            &retired,
            (prefix.join(".retrowork-install-v1")).join(RETIRED_WORKER.replace('/', ":")),
        ),
        "record the earlier worker",
    )?;
    let status = io(
        Command::new(prefix.join(UNINSTALLER))
            .env("PATH", path)
            .current_dir(outside)
            .status(),
        "uninstall the PATH alias fixture",
    )?;
    if !status.success()
        || retired.exists()
        || !home.join("on-path").is_symlink()
        || home.join("on-path/retrowork").exists()
    {
        return Err(format!(
            "uninstall did not preserve the PATH alias and remove the command: {status}"
        ));
    }
    Ok(version)
}

/// Builds and installs the application, then copies the examples to their own package directory.
fn prepare(setup: &Setup, evidence: &Path) -> Outcome {
    let bin = path_bin(setup);
    let prefix = prefix(setup);
    let path = installer_path(setup, &std::env::var_os("PATH").unwrap_or_default())?;
    preserve_wrapper(setup, evidence, &path)?;
    let outside = setup.sockets.join("outside");
    io(fs::create_dir(&outside), "create working directory")?;
    let alias_version = install_through_bin_alias(setup, &outside, &path)?;
    let status = io(
        installer("install", setup)
            .current_dir(&outside)
            .env("PATH", &path)
            .status(),
        "run the default installer outside the checkout",
    )?;
    if !status.success() {
        return Err(format!("installer exited with {status}"));
    }
    if install_home(setup)
        .join("unreachable-bin/retrowork")
        .symlink_metadata()
        .is_ok()
        || io(
            fs::read_link(bin.join("retrowork")),
            "read the PATH launcher",
        )? != prefix.join(EXECUTABLE)
    {
        return Err(
            "the installer did not publish the launcher in the reachable PATH directory".to_owned(),
        );
    }
    for (file, expected) in [
        (DESKTOP, "Exec=\""),
        (ICON, "<svg"),
        (INVENTORY, "gpui-kit "),
        (SAMPLE_INVENTORY, "serde_json "),
    ] {
        let contents = io(fs::read_to_string(prefix.join(file)), file)?;
        if !contents.contains(expected) {
            return Err(format!("installed file {file} lacks {expected:?}"));
        }
    }
    let hard_link_refusal = preserve_hard_link(setup, &outside, &path)?;
    let version_text = installed_version(&outside, &path)?;
    io(
        fs::write(
            evidence.join("installed-version.json"),
            serde_json::to_string(&version_text).map_err(|error| error.to_string())?,
        ),
        "record installed version",
    )?;
    io(
        fs::write(
            evidence.join("path-updates.json"),
            serde_json::json!({
                "hard_link_refusal": hard_link_refusal,
                "unreachable_entry": "Skipped the missing parent and used the next PATH directory",
                "default_bin_alias_version": alias_version
            })
            .to_string(),
        ),
        "record PATH selection and update protection",
    )?;
    for name in ["sample-workspace", "sample-top-components"] {
        copy_dir(&setup.packages.join(name), &examples(setup).join(name))?;
    }
    let plugin = "sample-top-components/retrowork-plugin-sample";
    io(
        fs::copy(
            prefix.join("share/retrowork/packages").join(plugin),
            examples(setup).join(plugin),
        ),
        "copy the built process plugin into its example package",
    )?;
    Ok(())
}

/// Starts RetroWork from a working directory outside the checkout and package trees.
fn launch<'a>(
    server: &'a XServer,
    setup: &Setup,
    directory: &Path,
    external: bool,
) -> Outcome<App<'a>> {
    let installed = Setup {
        demo: prefix(setup).join(EXECUTABLE),
        packages: if external {
            examples(setup)
        } else {
            PathBuf::new()
        },
        input: setup.input,
        sockets: setup.sockets.clone(),
        fixtures: setup.fixtures.clone(),
    };
    let tag = if external { "external" } else { "bundled" };
    App::launch_configured(
        server,
        &installed,
        &directory.join(format!("{tag}-state")),
        directory,
        tag,
        |command| {
            command.current_dir(setup.sockets.join("outside"));
        },
    )
}

/// Exercises discovery of shipped packages, then the externally located examples.
pub(super) fn run(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &Scenario,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(scenario.name);
    let mut evidence = Vec::new();
    let outcome = (|| {
        io(
            fs::create_dir(&directory),
            "create installation evidence directory",
        )?;
        prepare(setup, &directory)?;
        evidence.push("unowned-wrapper.json".to_owned());
        evidence.push("installed-version.json".to_owned());
        evidence.push("path-updates.json".to_owned());
        let mut bundled = launch(server, setup, &directory, false)?;
        scenarios::run_process_sample(&mut Ui::new(&mut bundled))?;
        bundled.screenshot("bundled-plugin-output")?;
        scenarios::browse_installed_modules(&mut Ui::new(&mut bundled))?;
        evidence.extend(bundled.screenshots().iter().cloned());
        drop(bundled);

        let mut app = launch(server, setup, &directory, true)?;
        let outcome = (scenario.run)(&mut Ui::new(&mut app));
        let last = if outcome.is_ok() { "final" } else { "failure" };
        let shot = app.screenshot(last);
        save_state(&mut app, &directory, "external", &mut evidence, coverage);
        evidence.extend(app.screenshots().iter().cloned());
        outcome.and(shot.map(drop))
    })();
    finish(
        scenario.name,
        scenario.proves,
        started,
        outcome,
        evidence,
        &directory,
    )
}

/// Exercises replacement files, interrupted removal and explicit purge.
pub(super) fn remove(setup: &Setup, evidence: &Path) -> Outcome {
    let prefix = prefix(setup);
    let config = setup.sockets.join("config");
    let state = setup.sockets.join("state");
    let settings = config.join("retrowork-demo/settings.toml");
    let recovery = state.join("retrowork-demo/recovery");
    let unrelated = prefix.join("share/user-file");
    for path in [&settings, &recovery, &unrelated] {
        io(
            fs::create_dir_all(path.parent().unwrap()),
            "create data directory",
        )?;
        io(fs::write(path, "keep"), "seed data")?;
    }
    let uninstall = |installed| {
        let mut command = if installed {
            Command::new(prefix.join(UNINSTALLER))
        } else {
            installer("uninstall", setup)
        };
        command
            .current_dir(setup.sockets.join("outside"))
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", &state);
        command
    };
    // Editors can replace the launcher inode when saving a customization.
    let desktop = prefix.join(DESKTOP);
    let custom_desktop = "[Desktop Entry]\nType=Application\nName=My RetroWork\nExec=retrowork\n";
    let edited = desktop.with_extension("new");
    io(
        fs::write(&edited, custom_desktop),
        "write a custom desktop entry",
    )?;
    io(
        fs::rename(edited, &desktop),
        "replace the installed desktop entry",
    )?;

    let records = prefix.join(".retrowork-install-v1");
    let executable_record = records.join(EXECUTABLE.replace('/', ":"));
    let old_executable_record = setup.sockets.join("previous-executable-record");
    io(
        fs::hard_link(&executable_record, &old_executable_record),
        "save the executable record for the interruption fixture",
    )?;
    // Obstruct the icon's record so removal stops after processing the launchers.
    let icon_record = records.join(ICON.replace('/', ":"));
    let saved_icon_record = setup.sockets.join("previous-icon-record");
    io(
        fs::rename(&icon_record, &saved_icon_record),
        "move the icon record aside",
    )?;
    io(fs::create_dir(&icon_record), "block icon record removal")?;
    let blocked = io(uninstall(true).output(), "run obstructed uninstall")?;
    if blocked.status.success()
        || !String::from_utf8_lossy(&blocked.stderr).contains(&ICON.replace('/', ":"))
        || io(
            fs::read_to_string(&desktop),
            "read the replacement desktop entry",
        )? != custom_desktop
        || prefix.join(EXECUTABLE).exists()
        || path_bin(setup).join("retrowork").symlink_metadata().is_ok()
        || !prefix.join(UNINSTALLER).is_file()
        || !prefix.join(ICON).is_file()
        || !prefix.join("share/retrowork/packages").exists()
    {
        return Err(format!(
            "uninstall did not stop at the obstructed icon: {blocked:?}"
        ));
    }
    io(
        fs::remove_dir(&icon_record),
        "clear the uninstall obstruction",
    )?;
    io(
        fs::rename(saved_icon_record, icon_record),
        "restore the icon record",
    )?;
    // Model a stop between unlinking the executable and clearing its record.
    io(
        fs::rename(old_executable_record, executable_record),
        "restore the stale executable record",
    )?;
    let wrapper = prefix.join(EXECUTABLE);
    io(
        fs::write(&wrapper, WRAPPER),
        "replace the removed executable with a user wrapper",
    )?;
    for installed in [true, false] {
        if !io(uninstall(installed).status(), "retry uninstall")?.success() {
            return Err("uninstall retry failed".to_owned());
        }
    }
    if prefix.join("share/retrowork").exists()
        || prefix.join(UNINSTALLER).exists()
        || prefix.join(ICON).exists()
        || records.exists()
        || io(
            fs::read_to_string(&desktop),
            "read the desktop entry after retry",
        )? != custom_desktop
        || io(fs::read_to_string(wrapper), "read the wrapper after retry")? != WRAPPER
        || [&settings, &recovery, &unrelated]
            .iter()
            .any(|path| fs::read_to_string(path).as_deref().ok() != Some("keep"))
    {
        return Err(
            "uninstall left installed data or changed data outside its ownership".to_owned(),
        );
    }
    if !io(
        uninstall(false).arg("--purge").status(),
        "purge test user data",
    )?
    .success()
        || settings.exists()
        || recovery.exists()
        || !unrelated.is_file()
    {
        return Err("explicit purge did not remove only the test user's data".to_owned());
    }
    let details = serde_json::json!({
        "interruption": String::from_utf8_lossy(&blocked.stderr),
        "replacement": "Preserved the atomically replaced desktop entry and continued removal",
        "retry": "Retired the stale executable record, preserved the new wrapper, settings, recovery and unrelated data, and removed the remaining owned files",
        "purge": "Removed settings and recovery and retained unrelated data"
    });
    io(
        fs::write(evidence.join("uninstall-retry.json"), details.to_string()),
        "record uninstall retry",
    )
}

/// A working Help menu followed by an undelivered click must leave About closed.
pub(super) fn negative_control(server: &XServer, setup: &Setup, artifacts: &Path) -> ControlReport {
    let directory = artifacts.join("negative-controls").join(DROPPED_ABOUT);
    let result = (|| {
        let mut app = launch(server, setup, &directory, true)?;
        Ui::new(&mut app).click("menu.help")?;
        let outcome = {
            let mut broken =
                Sabotage::new(&mut app, Fault::DropPointer, Duration::from_millis(1500));
            open_about_dialog(&mut Ui::new(&mut broken))
        };
        Ui::new(&mut app).expect_absent("dialog.retrowork.about.close")?;
        app.screenshot("after")?;
        Ok::<_, String>(outcome)
    })();
    let (detected, failure) = match result {
        Ok(Err(error)) => (
            error.starts_with("timed out waiting for `dialog.retrowork.about.close`"),
            error.lines().next().map(str::to_owned),
        ),
        Ok(Ok(())) => (false, None),
        Err(error) => (false, Some(format!("could not run: {error}"))),
    };
    println!(
        "  {} negative control {DROPPED_ABOUT}",
        if detected { "PASS" } else { "FAIL" },
    );
    ControlReport {
        name: DROPPED_ABOUT,
        fault: format!("{:?}", Fault::DropPointer),
        scenario: INSTALLED_APP,
        detected,
        failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_path_hides_host_retrowork_but_keeps_neighboring_tools() {
        let scratch = tempfile::tempdir().unwrap();
        let host = scratch.path().join("host-bin");
        fs::create_dir(&host).unwrap();
        for name in ["retrowork", "cargo-about"] {
            let tool = host.join(name);
            fs::write(&tool, WRAPPER).unwrap();
            fs::set_permissions(tool, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let setup = Setup {
            demo: PathBuf::new(),
            packages: PathBuf::new(),
            input: InputBackend::XTest,
            sockets: scratch.path().join("fixture"),
            fixtures: PathBuf::new(),
        };
        let path = installer_path(&setup, host.as_os_str()).unwrap();
        let output = Command::new("cargo-about")
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"user wrapper\n");
        assert!(
            Command::new("retrowork")
                .env("PATH", &path)
                .output()
                .is_err()
        );
        assert_eq!(fs::read_to_string(host.join("retrowork")).unwrap(), WRAPPER);
    }
}
