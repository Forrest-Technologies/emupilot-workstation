//! Runs the real program the way the service does, with messages that leave this computer as it is.

use std::io::{BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use emupilot_tools_proto::{Ask, GuestMessage, HostMessage, read_frame, write_frame};

#[test]
fn answers_and_ends_with_its_input() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_emupilot-tools"))
        .arg("session")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let (send, received) = channel();
    std::thread::spawn(move || {
        while let Ok(frame) = read_frame::<GuestMessage>(&mut output) {
            let _ = send.send(frame);
        }
    });

    // Damage, a message from the future, and requests about things that do not exist do no harm.
    input.write_all(b"\0\0noise").unwrap();
    write_frame(&mut input, &HostMessage::Unknown, b"?").unwrap();
    write_frame(&mut input, &HostMessage::GetIcon { id: 0xDEAD }, &[]).unwrap();
    write_frame(&mut input, &HostMessage::FileData { transfer: 9 }, b"late").unwrap();
    write_frame(&mut input, &HostMessage::ListApps, &[]).unwrap();
    let apps = loop {
        // The user may copy something while the test runs.
        match received.recv_timeout(Duration::from_secs(30)).unwrap() {
            (GuestMessage::Apps { apps }, _) => break apps,
            (GuestMessage::Clipboard { .. }, _) => {}
            other => panic!("unexpected {other:?}"),
        }
    };
    assert!(apps.len() > 5, "{apps:?}");

    // Hibernate is handled by the privileged service. A desktop session must refuse it.
    write_frame(&mut input, &HostMessage::Ask { request: 19, system: true, what: Ask::Hibernate }, &[]).unwrap();
    loop {
        match received.recv_timeout(Duration::from_secs(5)).unwrap() {
            (GuestMessage::Answer { request: 19, result: Err(reason) }, payload) => {
                assert!(reason.contains("EmuPilot Tools service") && payload.is_empty());
                break;
            }
            (GuestMessage::Clipboard { .. }, _) => {}
            other => panic!("unexpected {other:?}"),
        }
    }

    drop(input);
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(5) {
            child.kill().unwrap();
            panic!("still running without input");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success());
}
