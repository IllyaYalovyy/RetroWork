//! The demo executable: opens the workbench window on the demo platform.

use std::process::ExitCode;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use retrowork_demo::{
    BUILD_INFO, Environment, Options, Start, USAGE, build_platform, own_log, start,
};
use retrowork_platform::{Tone, WindowSize, own_log::complain};
use retrowork_workbench::{automation, open_workbench};

fn main() -> ExitCode {
    if let Some(served) = retrowork_assistant::serve_files(std::env::args().skip(1)) {
        return served;
    }
    let mut options = match Options::parse(std::env::args().skip(1), &Environment::from_process()) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("retrowork: {message}\nTry `retrowork --help`.");
            return ExitCode::from(2);
        }
    };
    if options.help {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if options.version {
        println!("{BUILD_INFO}");
        return ExitCode::SUCCESS;
    }
    if let Ok(executable) = std::env::current_exe() {
        options.find_installed_samples(&executable);
    }

    let (mut first, mut failure) = (None, None);
    if let Some(state) = &options.state_dir {
        match start(state, &options.open) {
            Ok(Start::First(window)) => first = Some(window),
            Ok(Start::GivenAway) => return ExitCode::SUCCESS,
            Err(error) => {
                complain(format_args!(
                    "the window that is open does not answer: {error}"
                ));
                return ExitCode::FAILURE;
            }
        }
        match own_log::start(state) {
            Ok(earlier) => failure = earlier,
            Err(error) => complain(format_args!("there is no log: {error}")),
        }
    }

    // The toolkit would go on with a window that nobody can see.
    #[cfg(target_os = "linux")]
    if gpui::guess_compositor() == "headless" {
        complain("there is no display; WAYLAND_DISPLAY and DISPLAY are not set");
        return ExitCode::FAILURE;
    }
    let application = gpui::application().with_assets(gpui::assets::AllAssets);
    application.run(move |cx| {
        retrowork_workbench::init(cx);
        let mut platform = build_platform(&options);
        if let Some(window) = first {
            window.serve(&platform);
        }
        if let Some(report) = failure {
            let report = report.display();
            let message =
                format!("A part of RetroWork failed the last time. {report}:1 tells more");
            platform.shell().output().append(message, Tone::Error);
        }
        if options.automation_socket.is_some()
            && let Some(marker) = std::env::var_os("RETROWORK_TEST_PAUSE_WORKSPACE_EDIT")
        {
            pause_workspace_edit(platform.shell_mut(), marker.into());
        }
        if options.automation_socket.is_some()
            && let Some(marker) = std::env::var_os("RETROWORK_TEST_PAUSE_WORKSPACE_CHECK")
        {
            pause_workspace_check(platform.shell_mut(), marker.into());
        }
        let last_size = platform.shell().window_size();
        let window_options = WindowOptions {
            window_bounds: Some(window_bounds(options.window_size, last_size, cx)),
            titlebar: Some(TitlebarOptions {
                title: Some("RetroWork".into()),
                ..Default::default()
            }),
            app_id: Some("io.github.yalovyy.RetroWork".into()),
            ..Default::default()
        };
        let opening = open_workbench(platform, window_options, cx);
        cx.spawn(async move |cx| match opening.await {
            Ok((window, workbench)) => cx.update(|cx| opened(&options, window, workbench, cx)),
            Err(error) => {
                complain(format_args!("cannot open a window: {error:#}"));
                std::process::exit(1);
            }
        })
        .detach();
    });
    ExitCode::SUCCESS
}

/// How large the window opens: as `asked` on the command line, else as the
/// `last` session left it, else with room to spare on the screen.
fn window_bounds(asked: Option<(f32, f32)>, last: Option<WindowSize>, cx: &App) -> WindowBounds {
    let last = last.filter(|last| last.width >= 200. && last.height >= 200.);
    let (width, height) = asked
        .or_else(|| last.map(|last| (last.width, last.height)))
        .unwrap_or_else(|| first_size(cx));
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    if asked.is_none() && last.is_some_and(|last| last.maximized) {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

/// The size of the very first window.
fn first_size(cx: &App) -> (f32, f32) {
    const SHARE_OF_SCREEN: f32 = 0.85;
    let screen = (cx.displays().first()).map(|display| display.visible_bounds().size);
    screen.map_or((1200., 780.), |screen| {
        [screen.width, screen.height]
            .map(|length| f32::from(length) * SHARE_OF_SCREEN)
            .into()
    })
}

/// Starts what `options` asked for once the window is open.
fn opened(
    options: &Options,
    window: gpui::AnyWindowHandle,
    workbench: gpui::Entity<retrowork_workbench::Workbench>,
    cx: &mut App,
) {
    let _ = window.update(cx, |_, window, _| {
        let (size, scale) = (window.viewport_size(), window.scale_factor());
        tracing::info!("The window has {size:?} at a scale of {scale}");
    });
    if let Some(path) = &options.exit_report {
        automation::write_exit_report_on_quit(path.clone(), workbench.clone(), cx);
    }
    if let Some(socket) = &options.automation_socket
        && let Err(error) = automation::serve(socket, window, workbench, cx)
    {
        // A test run that asked for automation must not continue without it.
        eprintln!(
            "retrowork: cannot serve automation on {}: {error}",
            socket.display()
        );
        std::process::exit(1);
    }
    cx.activate(true);
}

/// Lets a native test hold the worker before it checks the search baselines.
fn pause_workspace_check(shell: &mut retrowork_platform::Shell, marker: std::path::PathBuf) {
    use std::{
        fs, io, thread,
        time::{Duration, Instant},
    };

    shell.before_workspace_check(move |_| {
        if !marker.try_exists()? {
            return Ok(());
        }
        fs::write(&marker, "checking")?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while marker.try_exists()? {
            if Instant::now() >= deadline {
                return Err(io::Error::other("workspace check gate was never released"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    });
}

/// Gives the native runner a stable interruption point between disk writes.
fn pause_workspace_edit(shell: &mut retrowork_platform::Shell, marker: std::path::PathBuf) {
    use std::{
        io,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    let writes = AtomicUsize::new(0);
    shell.before_workspace_write(move |path| {
        if writes.fetch_add(1, Ordering::Relaxed) != 1 {
            return Ok(());
        }
        std::fs::write(&marker, path.as_os_str().as_encoded_bytes())?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while marker.try_exists()? && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::other(
            "native test interrupted before the second workspace write",
        ))
    });
}
