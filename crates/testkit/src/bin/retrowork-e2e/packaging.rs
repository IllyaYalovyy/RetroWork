//! Native runs of an actual Linux installation and independent example packages.

use std::process::Command;

use super::*;
use retrowork_testkit::scenarios::{DROPPED_ABOUT, INSTALLED_APP, open_about_dialog};

const DESKTOP: &str = "share/applications/io.github.yalovyy.RetroWork.desktop";
const ICON: &str = "share/icons/hicolor/scalable/apps/io.github.yalovyy.RetroWork.svg";
const EXECUTABLE: &str = "bin/retrowork";
const UNINSTALLER: &str = "bin/retrowork-uninstall";
const WRAPPER: &str = "#!/bin/sh\nprintf 'user wrapper\\n'\n";
const INVENTORY: &str = "share/retrowork/third-party-licenses.html";
const SAMPLE_INVENTORY: &str = "share/retrowork/sample-plugin-licenses.html";

fn prefix(setup: &Setup) -> PathBuf {
    setup.sockets.join("install prefix")
}

fn installer(action: &str, setup: &Setup) -> Command {
    let mut command = Command::new("bash");
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install.sh"))
        .arg(action)
        .arg("--prefix")
        .arg(prefix(setup));
    command
}

fn examples(setup: &Setup) -> PathBuf {
    setup.sockets.join("author examples")
}

/// Confirms neither entry point takes ownership of a pre-existing wrapper.
fn preserve_wrapper(setup: &Setup, evidence: &Path) -> Outcome {
    let prefix = prefix(setup);
    let wrapper = prefix.join(EXECUTABLE);
    io(
        fs::create_dir_all(prefix.join("bin")),
        "create wrapper directory",
    )?;
    io(fs::write(&wrapper, WRAPPER), "seed user wrapper")?;
    let install = io(
        installer("install", setup).output(),
        "install over a wrapper",
    )?;
    let uninstall = io(
        installer("uninstall", setup).output(),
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
    let details = serde_json::json!({
        "install_refusal": reason.trim(),
        "uninstall": "Left the pre-existing wrapper intact"
    });
    io(
        fs::write(evidence.join("unowned-wrapper.json"), details.to_string()),
        "record wrapper protection",
    )
}

/// Builds and installs the application, then copies the examples to their own package directory.
fn prepare(setup: &Setup, evidence: &Path) -> Outcome {
    preserve_wrapper(setup, evidence)?;
    let status = io(installer("install", setup).status(), "run the installer")?;
    if !status.success() {
        return Err(format!("installer exited with {status}"));
    }
    let prefix = prefix(setup);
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
    let outside = setup.sockets.join("outside");
    io(fs::create_dir(&outside), "create working directory")?;
    let version = io(
        Command::new(prefix.join(EXECUTABLE))
            .arg("--version")
            .current_dir(outside)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output(),
        "query the installed version outside the checkout",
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
    io(
        fs::write(
            evidence.join("installed-version.json"),
            serde_json::to_string(version_text.as_ref()).map_err(|error| error.to_string())?,
        ),
        "record installed version",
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
        fixtures: PathBuf::new(),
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
        let mut bundled = launch(server, setup, &directory, false)?;
        scenarios::run_process_sample(&mut Ui::new(&mut bundled))?;
        bundled.screenshot("bundled-plugin-output")?;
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
