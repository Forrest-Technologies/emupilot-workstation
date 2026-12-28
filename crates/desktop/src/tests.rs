use super::*;

fn frame(app: &mut Desktop, ctx: &Context, events: Vec<Event>) {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1180., 780.))),
        events,
        ..Default::default()
    };
    let output = ctx.run(input, |ctx| app.draw(ctx));
    assert!(!output.shapes.is_empty());
}
fn click(app: &mut Desktop, ctx: &Context, pos: Pos2) {
    frame(app, ctx, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }],
        );
    }
}
fn desktop() -> (Desktop, Context) {
    let ctx = Context::default();
    theme(&ctx);
    let root = std::env::temp_dir().join(format!("ep-test-{}", Uuid::new_v4()));
    let mut app = Desktop::new(root).unwrap();
    frame(&mut app, &ctx, vec![]);
    (app, ctx)
}
#[test]
fn workspace_cards_and_navigation() {
    let (mut app, ctx) = desktop();
    click(&mut app, &ctx, pos2(370., 210.));
    assert!(app.page == Page::Create);
    app.select(None);
    frame(&mut app, &ctx, vec![]);
    click(&mut app, &ctx, pos2(370., 450.));
    assert!(app.page == Page::Agents);
    app.page = Page::Preferences;
    frame(&mut app, &ctx, vec![]);
    fs::remove_dir(&app.root).unwrap();
}
#[test]
fn library_matches_the_console_depth() -> Result<()> {
    let (app, _) = desktop();
    let root = &app.root;
    fs::create_dir_all(root.join("guest/data"))?;
    for path in ["one.ftvm", "guest/two.ftvm", "guest/data/ignored.ftvm", "guest/disk.qcow2"] {
        fs::write(root.join(path), [])?;
    }
    assert_eq!(library(root)?, [root.join("guest/two.ftvm"), root.join("one.ftvm")]);
    let mut scanned = vec![];
    emupilot_core::library::find_configurations(root, 6, &mut scanned);
    assert_eq!(scanned.len(), 3);
    assert!(scanned.contains(&root.join("guest/data/ignored.ftvm")));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(unix)]
#[test]
#[ignore = "needs qemu-system-x86_64 and qemu-img"]
fn graphical_guest() -> Result<()> {
    use emupilot_core::model::{DiskBus, Firmware};
    let (mut app, ctx) = desktop();
    let guest = emupilot_core::catalog::guest("alpine-x64", Arch::X86_64);
    let mut spec = NewVm::recommended(guest, "test", app.root.join("test"), 1);
    spec.firmware = Firmware::Bios;
    spec.disk_bus = DiskBus::Sata;
    spec.memory_mib = 256;
    spec.network = None;
    let path = spec.create(&app.env.qemu()?)?;
    app.open(path.clone())?;
    app.open(path)?;
    assert_eq!(app.machines.len(), 1);
    assert_eq!(app.tabs.len(), 1);
    app.sidebar = false;
    app.save_workspace()?;
    let mut reopened = Desktop::new(app.root.clone())?;
    assert_eq!(reopened.tabs, app.tabs);
    assert!(!reopened.sidebar);
    reopened.select(Some(0));
    reopened.close_tab(app.tabs[0]);
    assert!(reopened.tabs.is_empty() && reopened.selected.is_none());
    assert_eq!(reopened.machines.len(), 1);
    drop(reopened);
    app.sidebar = true;
    let vm = app.vm().unwrap();
    vm.edit(true, |c| c.sound = false)?;
    vm.take_snapshot("before boot", "", false)?;
    frame(&mut app, &ctx, vec![]);
    vm.power_on(false)?;
    let result = (|| -> Result<()> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            frame(&mut app, &ctx, vec![]);
            if app.console.has_frame() {
                break;
            }
            ensure!(std::time::Instant::now() < deadline, "No guest display");
            std::thread::sleep(Duration::from_millis(50));
        }
        click(&mut app, &ctx, pos2(400., 350.));
        ensure!(app.console.captured(), "Click did not capture input");
        let copy = |app: &mut Desktop, id| {
            *app.clipboard.lock().unwrap() = Some((id, "guest text".into()));
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1180., 780.))),
                focused: true,
                ..Default::default()
            };
            ctx.run(input, |ctx| app.draw(ctx))
                .platform_output
                .commands
                .iter()
                .any(|cmd| matches!(cmd,OutputCommand::CopyText(text) if text=="guest text"))
        };
        ensure!(!copy(&mut app, Uuid::new_v4()), "An inactive machine could change the clipboard");
        ensure!(copy(&mut app, vm.id), "No text from the captured guest");
        vm.edit(false, |c| c.options.copy_paste = false)?;
        ensure!(!copy(&mut app, vm.id), "Disabled clipboard still accepted text");
        app.page = Page::Inspector;
        frame(&mut app, &ctx, vec![]);
        ensure!(!app.console.captured(), "Input still captured");
        // QMP acknowledges stop/cont before the event thread has necessarily updated the UI.
        let wait = |power| -> Result<()> {
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while vm.power() != power {
                ensure!(std::time::Instant::now() < until, "Expected {power:?}, got {:?}", vm.power());
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        };
        use inspector::{Inspector, Op};
        ensure!(Inspector::default().perform(&vm, Op::Step).is_err());
        vm.pause()?;
        wait(Power::Paused)?;
        ensure!(!vm.hardware()?.ask_monitor(None, "info registers")?.is_empty());
        Inspector::default().perform(&vm, Op::Registers)?;
        Inspector::exercise(&vm)?;
        Inspector::default().perform(&vm, Op::Step)?;
        vm.resume()?;
        wait(Power::Running)?;
        Ok(())
    })();
    vm.power_off()?;
    result?;
    app.page = Page::Snapshots;
    frame(&mut app, &ctx, vec![]);
    let id = vm.status().config.snapshots.items[0].id;
    vm.go_to_snapshot(id)?;
    vm.delete_snapshot(id)?;
    fs::remove_dir_all(&app.root)?;
    Ok(())
}
