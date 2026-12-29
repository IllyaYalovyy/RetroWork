//! The demo executable: opens the workbench window on the demo platform.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

use std::{
    cell::Cell,
    os::unix::process::CommandExt as _,
    path::Path,
    process::{Command, ExitCode},
    rc::Rc,
};

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use retrowork_demo::{
    BUILD_INFO, Environment, Options, Start, USAGE, build_platform_on, own_log, start,
};
use retrowork_host::errands;
use retrowork_platform::{Tone, WindowSize, own_log::complain};
use retrowork_workbench::{automation, open_workbench};

fn main() -> ExitCode {
    if let Some(done) = errands::main() {
        return done;
    }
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
    let executable = std::env::current_exe().unwrap_or_default();
    options.find_installed_samples(&executable);
    let words_again = options.words_again();
    let remote = match options.remote(&executable) {
        Ok(remote) => remote,
        Err(message) => {
            complain(message);
            return ExitCode::FAILURE;
        }
    };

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
    let begins_again = Rc::new(Cell::new(false));
    let asked = Rc::clone(&begins_again);
    let application = gpui::application().with_assets(gpui::assets::AllAssets);
    application.run(move |cx| {
        retrowork_workbench::init(cx);
        let platform = build_platform_on(&options, remote);
        if let Some(window) = first {
            window.serve(&platform);
        }
        if let Some(report) = failure {
            let report = report.display();
            let message =
                format!("A part of RetroWork failed the last time. {report}:1 tells more");
            platform.shell().output().append(message, Tone::Error);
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
            Ok((window, workbench)) => cx.update(|cx| {
                let shown = workbench.clone();
                cx.on_app_quit(move |cx| {
                    let shell = shown.read(cx).platform().shell();
                    asked.set(shell.restart_requested());
                    std::future::ready(())
                })
                .detach();
                opened(&options, window, workbench, cx);
            }),
            Err(error) => {
                complain(format_args!("cannot open a window: {error:#}"));
                std::process::exit(1);
            }
        })
        .detach();
    });
    if begins_again.get() {
        return begin_again(&executable, &words_again);
    }
    ExitCode::SUCCESS
}

/// Becomes the program once more. Its file can be a newer one now. Comes back when that
/// fails.
#[expect(clippy::disallowed_types, reason = "there is no window any more")]
fn begin_again(program: &Path, words: &[String]) -> ExitCode {
    let error = Command::new(program).args(words).exec();
    complain(format_args!("cannot begin again: {error}"));
    ExitCode::FAILURE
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
