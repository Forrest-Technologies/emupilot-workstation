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
    vm.edit(false, |c| {
        c.options.full_screen_on_power_on = true;
        c.options.close_tab_on_power_off = true;
        c.options.on_power_off = emupilot_core::model::OnPowerOff::TakeSnapshot;
    })?;
    app.start_machine();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while app.pending.is_some() {
        app.poll(&ctx)?;
        ensure!(std::time::Instant::now() < deadline, "Power-on timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    let result = (|| -> Result<()> {
        ensure!(app.fullscreen, "Power-on did not enter full screen");
        app.fullscreen(&ctx);
        app.request_close(&ctx, closing::Target::Tab(vm.id));
        ensure!(app.closing == Some(closing::Target::Tab(vm.id)), "Missing close prompt");
        ensure!(app.tabs.contains(&vm.id), "Prompt closed the running guest");
        frame(
            &mut app,
            &ctx,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        ensure!(app.closing.is_none() && app.tabs.contains(&vm.id), "Cancel lost the running tab");
        app.env.prefs.lock().unwrap().on_close = emupilot_core::prefs::OnClose::RunInBackground;
        app.request_close(&ctx, closing::Target::App);
        let saved = emupilot_core::prefs::Prefs::load(&app.root.join(".preferences.json"));
        ensure!(saved.on_close == emupilot_core::prefs::OnClose::RunInBackground, "Background choice lost");
        app.request_close(&ctx, closing::Target::Tab(vm.id));
        ensure!(app.tabs.is_empty() && vm.power().is_live(), "Background close stopped the VM");
        app.select(Some(0));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            frame(&mut app, &ctx, vec![]);
            if app.console.has_frame() {
                break;
            }
            ensure!(std::time::Instant::now() < deadline, "No guest display");
            std::thread::sleep(Duration::from_millis(50));
        }
        {
            let mut prefs = app.env.prefs.lock().unwrap();
            prefs.grab_on_motion = false;
            prefs.grab_on_click = false;
            prefs.grab_on_key = false;
        }
        let key = |pressed| Event::Key {
            key: Key::A,
            physical_key: Some(Key::A),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        click(&mut app, &ctx, pos2(400., 350.));
        frame(&mut app, &ctx, vec![key(true), key(false)]);
        ensure!(!app.console.captured(), "Disabled input capture still grabbed the guest");
        app.env.prefs.lock().unwrap().grab_on_key = true;
        frame(&mut app, &ctx, vec![key(true), key(false)]);
        ensure!(app.console.captured(), "Key press did not capture input");
        app.console.ungrab();
        app.env.prefs.lock().unwrap().grab_on_click = true;
        click(&mut app, &ctx, pos2(400., 350.));
        ensure!(app.console.captured(), "Click did not capture input");
        let copy = |app: &mut Desktop, id| {
            *app.clipboard.lock().unwrap() = Some((id, clipboard::Content::Text("guest text".into())));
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
        app.toggle_seamless(&vm);
        let rect = emupilot_tools_proto::Rect { x: 10, y: 10, w: 240, h: 150 };
        let window = emupilot_tools_proto::GuestWindow {
            id: 4,
            title: "Test guest window".into(),
            rect,
            popup: false,
            minimized: false,
            maximized: false,
            resizable: true,
            owner: 0,
            icon: 0,
            app: "test".into(),
        };
        seamless::receive(
            &app.seamless,
            vm.id,
            GuestMessage::Windows { active: 4, windows: vec![window], screen: rect, work_area: rect },
        );
        let rendered = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = rendered.clone();
        ctx.set_embed_viewports(false);
        Context::set_immediate_viewport_renderer(move |_, mut vp| {
            let child = Context::default();
            let output = child.run(RawInput::default(), |c| (vp.viewport_ui_cb)(c));
            seen.set(vp.builder.title.as_deref() == Some("Test guest window") && !output.shapes.is_empty());
        });
        frame(&mut app, &ctx, vec![]);
        ensure!(rendered.get(), "No viewport for the simulated Tools report");
        app.leave_seamless();
        ensure!(seamless::snapshot(&app.seamless, vm.id).is_none());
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
        for op in [Op::Registers, Op::Processors, Op::Devices, Op::Objects, Op::Map, Op::Changes] {
            Inspector::default().perform(&vm, op)?;
        }
        Inspector::exercise(&vm)?;
        Inspector::default().perform(&vm, Op::Step)?;
        vm.resume()?;
        wait(Power::Running)?;
        Ok(())
    })();
    vm.power_off()?;
    result?;
    let source = app.root.join("import.img");
    fs::write(&source, vec![0x5a; 1024 * 1024])?;
    app.import = Some(import::Review::new(Import::read(&source)?, &app.root));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !app.tabs.is_empty() || app.pending.is_some() {
        app.poll(&ctx)?;
        app.process_stops(&ctx);
        if app.pending.is_some() {
            app.begin_import(app.root.clone());
            ensure!(app.import.is_some(), "Shutdown job discarded the reviewed import");
        }
        ensure!(std::time::Instant::now() < deadline, "Shutdown actions timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    ensure!(vm.status().config.snapshots.items.len() == 2, "Shutdown did not take a snapshot");
    app.select(Some(0));
    app.page = Page::Snapshots;
    frame(&mut app, &ctx, vec![]);
    let id = vm.status().config.snapshots.items[0].id;
    vm.go_to_snapshot(id)?;
    vm.delete_snapshot(id)?;
    app.begin_import(app.root.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while app.pending.is_some() {
        app.poll(&ctx)?;
        ensure!(std::time::Instant::now() < deadline, "Import timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    ensure!(app.vm().is_some_and(|v| v.name() == "import"), "Imported disk did not open");
    ensure!(fs::read(source)? == vec![0x5a; 1024 * 1024], "Import changed the source disk");
    fs::remove_dir_all(&app.root)?;
    Ok(())
}

#[test]
fn import_can_be_cancelled_without_copying_the_disk() -> Result<()> {
    let (app, ctx) = desktop();
    let folder = app.root.join("machines");
    app.env.prefs.lock().unwrap().vm_folder = Some(folder.clone());
    app.save_workspace()?;
    let mut app = Desktop::new(app.root.clone())?;
    assert_eq!(app.machine_folder(), folder);
    let source = app.root.join("example.img");
    fs::write(&source, b"unchanged")?;
    app.read_import(source.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.pending.is_some() {
        app.poll(&ctx)?;
        ensure!(std::time::Instant::now() < deadline, "Timed out reading import");
        std::thread::yield_now();
    }
    assert!(app.import.is_some());
    frame(&mut app, &ctx, vec![]);
    frame(
        &mut app,
        &ctx,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(app.import.is_none());
    assert!(!folder.exists());
    assert_eq!(fs::read(source)?, b"unchanged");
    fs::remove_dir_all(&app.root)?;
    Ok(())
}

#[test]
fn workspace_geometry() {
    let (mut app, ctx) = desktop();
    for size in [vec2(1180., 780.), vec2(680., 460.)] {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), ..Default::default() };
        let output = ctx.run(input, |ctx| app.draw(ctx));
        let rects: Vec<_> = output
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                Shape::Rect(r) => Some(r.rect),
                _ => None,
            })
            .collect();
        let panel = size.x - 230.;
        let bottom = size.y - 34.;
        let check = |x, y, w, h| {
            let expected = Rect::from_min_size(pos2(x, y), vec2(w, h));
            assert!(
                rects.iter().any(|r| r.min.distance(expected.min) < 1. && r.max.distance(expected.max) < 1.),
                "Missing {expected:?}"
            );
        };
        check(0., 0., size.x, 34.);
        check(0., bottom, size.x, 34.);
        check(panel, 34., 230., bottom - 34.);
        check(0., bottom - 32., panel, 32.);
        let top = 115. + (size.y - 116.) * 0.08;
        for i in 0..4 {
            check((panel - 600.) / 2., top + 78. * i as f32, 600., 73.);
        }
    }
    fs::remove_dir(&app.root).unwrap();
}

#[test]
fn creation_geometry() {
    let (mut app, ctx) = desktop();
    let guest = GUESTS.iter().find(|g| g.id == "alpine-arm64").unwrap();
    app.draft = NewVm::recommended(guest, guest.name, app.root.clone(), 2);
    app.page = Page::Create;
    let input =
        RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1180., 780.))), ..Default::default() };
    let output = ctx.run(input, |ctx| app.draw(ctx));
    let rects: Vec<_> = output
        .shapes
        .into_iter()
        .filter_map(|item| match item.shape {
            Shape::Rect(r) => Some(r.rect),
            _ => None,
        })
        .collect();
    // Anchor the default Alpine form in logical points for both workstation implementations.
    for (x, y, width, height) in [
        (8., 69., 223.6, 28.),
        (56.3, 106.4, 288., 21.2),
        (116., 137., 40., 28.),
        (116., 171., 43.6, 28.),
        (116., 205., 40., 28.),
        (8., 147., 100., 8.),
        (8., 181., 100., 8.),
        (8., 215., 100., 8.),
        (8., 239., 100., 28.),
        (8., 280., 14., 14.),
        (128.8, 307., 37.3, 28.),
        (8., 361., 302.7, 28.),
        (8., 402., 14., 14.),
        (8., 429., 164.8, 28.),
        (8., 463., 114.3, 28.),
    ] {
        let expected = Rect::from_min_size(pos2(x, y), vec2(width, height));
        assert!(
            rects.iter().any(|r| r.min.distance(expected.min) < 1. && r.max.distance(expected.max) < 1.),
            "Missing {expected:?}"
        );
    }
    fs::remove_dir(&app.root).unwrap();
}

#[test]
fn successful_jobs_leave_errors_available_until_dismissed() {
    let (mut app, ctx) = desktop();
    app.report_error("Restart failed");
    app.report_error("Restart failed");
    app.report_error("Snapshot failed");

    let (tx, rx) = mpsc::channel();
    tx.send(Ok(Reply::Done)).unwrap();
    app.pending = Some(rx);
    app.poll(&ctx).unwrap();
    assert_eq!(app.status, "Done");
    assert_eq!(app.errors, ["Restart failed", "Snapshot failed"]);
    assert!(app.pending.is_none());

    fs::remove_dir(&app.root).unwrap();
}
