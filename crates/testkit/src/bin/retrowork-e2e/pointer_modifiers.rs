//! Exercises pointer gestures with modifiers held by the X server.

use super::*;
use x11rb::protocol::xproto::KeyButMask;

pub(super) const NAME: &str = "native-pointer-modifiers";
pub(super) const PROVES: &str = "clears stray Shift, Control, Alt and Super before clicks and drags and preserves an intentional Control click";
const CONTROL: &str = "stray-shift-click";
const PLAIN: &str = "shift=false control=false alt=false super=false";

/// Marks the latest event even when an input hasn't caused a new frame.
fn trace_mark(app: &mut App<'_>) -> Outcome<u64> {
    Ok(app.trace_since(0)?.last().map_or(0, |event| event.seq))
}

/// Waits for the actual mouse-down event, then returns its modifiers.
fn press_detail(app: &mut App<'_>, mark: u64, button: &str) -> Outcome<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(event) = app
            .trace_since(mark)?
            .into_iter()
            .find(|event| event.kind == "ui.mouse_down")
        {
            if !event.detail.contains(&format!("button={button} ")) {
                return Err(format!(
                    "expected a {button} mouse press, got {}",
                    event.detail
                ));
            }
            return Ok(event.detail);
        }
        if Instant::now() >= deadline {
            return Err("the application received no mouse press".into());
        }
        app.pause();
    }
}

fn expect_plain_press(detail: &str) -> Outcome {
    if detail.ends_with(PLAIN) {
        Ok(())
    } else {
        Err(format!("mouse press carried stray modifiers: {detail}"))
    }
}

/// Opens the File menu by clicking while a server modifier is held.
fn click_menu(app: &mut App<'_>, modifier: KeyButMask, omit_release: bool) -> Outcome<String> {
    let (x, y) = Ui::new(app)
        .visible("menu.file")?
        .visible
        .expect("visible menu")
        .center();
    let mark = trace_mark(app)?;
    let detail = app.with_stray_modifier(modifier, |app| {
        if omit_release {
            app.click_without_modifier_release(x, y)?;
        } else {
            app.pointer_click(x, y, 1)?;
        }
        press_detail(app, mark, "Left")
    })?;
    Ui::new(app).expect_present("menu.file.exit")?;
    Ok(detail)
}

fn exercise(app: &mut App<'_>) -> Outcome {
    for (modifier, name) in [
        (KeyButMask::SHIFT, "shift"),
        (KeyButMask::CONTROL, "control"),
        (KeyButMask::MOD1, "alt"),
        (KeyButMask::MOD4, "super"),
    ] {
        expect_plain_press(&click_menu(app, modifier, false)?)?;
        Ui::new(app).press("escape")?;
        Ui::new(app).expect_absent("menu.file.exit")?;

        let (x, y) = Ui::new(app).visible("menu.file")?.bounds.center();
        let mark = trace_mark(app)?;
        let detail = app.with_stray_modifier(modifier, |app| {
            app.pointer_right_click(x, y)?;
            press_detail(app, mark, "Right")
        })?;
        expect_plain_press(&detail)?;

        let dock = Ui::new(app).visible("dock.left")?.bounds;
        let from = (dock.x + dock.width, dock.y + dock.height / 2.);
        let to = (from.0 + 20., from.1);
        let mark = trace_mark(app)?;
        let detail = app.with_stray_modifier(modifier, |app| {
            app.pointer_drag(from, to)?;
            press_detail(app, mark, "Left")
        })?;
        expect_plain_press(&detail)?;
        Ui::new(app).expect_extent("dock.left", false, dock.width + 20.)?;
        app.screenshot(name)?;
    }

    let mark = trace_mark(app)?;
    let mut ui = Ui::new(app);
    let point = ui.visible("menu.file")?.bounds.center();
    ui.with_control(point, |ui| ui.click_at(point.0, point.1))?;
    ui.expect_present("menu.file.exit")?;
    let detail = press_detail(app, mark, "Left")?;
    if !detail.ends_with("shift=false control=true alt=false super=false") {
        return Err(format!(
            "intentional Control click lost its modifier: {detail}"
        ));
    }
    app.screenshot("intentional-control")?;
    Ok(())
}

pub(super) fn run(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(NAME);
    let mut evidence = Vec::new();
    let outcome = (|| {
        let mut app = App::launch(server, setup, &directory.join("state"), &directory, "app")?;
        let outcome = exercise(&mut app);
        let shot = app.screenshot(if outcome.is_ok() { "final" } else { "failure" });
        save_state(&mut app, &directory, "app", &mut evidence, coverage);
        evidence.extend(app.screenshots().iter().cloned());
        outcome.and(shot.map(drop))
    })();
    finish(NAME, PROVES, started, outcome, evidence, &directory)
}

/// Uses the same menu click and assertion with the release step omitted.
/// Only a delivered Shift click counts as detection.
pub(super) fn negative_control(server: &XServer, setup: &Setup, artifacts: &Path) -> ControlReport {
    let directory = artifacts.join("negative-controls").join(CONTROL);
    let result = (|| {
        let mut app = App::launch(server, setup, &directory.join("state"), &directory, "app")?;
        let detail = click_menu(&mut app, KeyButMask::SHIFT, true)?;
        app.screenshot("after")?;
        let failure = expect_plain_press(&detail).err();
        let detected =
            failure.is_some() && detail.ends_with("shift=true control=false alt=false super=false");
        Ok::<_, String>((detected, failure))
    })();
    let (detected, failure) = result.unwrap_or_else(|error| (false, Some(error)));
    println!(
        "  {} negative control {CONTROL}",
        if detected { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name: CONTROL,
        fault: "XTEST Shift held before a click without modifier release".into(),
        scenario: NAME,
        detected,
        failure,
    }
}
