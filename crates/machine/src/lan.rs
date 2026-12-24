//! LAN segments: a small Ethernet switch that virtual machines on this computer plug into.
//!
//! QEMU's multicast network does not work on Windows, so each segment is served by a helper process
//! (this same executable, started with `--lan-switch`). It outlives the app window, because VMs do too,
//! and exits once the last VM has been gone for a while. QEMU reconnects on its own if it restarts.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::net::{Listener, Stream};

const MAX_FRAME: usize = 68 << 10;
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// Frames waiting for a slow VM before further ones are dropped, as a real switch would.
const QUEUE: usize = 512;

type Mac = [u8; 6];

#[derive(Default)]
struct Switch {
    ports: HashMap<u64, SyncSender<Arc<[u8]>>>,
    learned: HashMap<Mac, u64>,
}

impl Switch {
    /// `frame` includes its 4-byte length prefix, exactly as it travels on the socket.
    fn forward(&mut self, from: u64, frame: Arc<[u8]>) {
        let Some(destination) = frame.get(4..10).map(|m| Mac::try_from(m).unwrap()) else { return };
        if let Some(source) = frame.get(10..16).map(|m| Mac::try_from(m).unwrap())
            && source[0] & 1 == 0
        {
            self.learned.insert(source, from);
        }
        match self.learned.get(&destination).and_then(|id| self.ports.get(id).map(|port| (*id, port))) {
            Some((id, _)) if id == from => {}
            Some((_, port)) => {
                let _ = port.try_send(frame);
            }
            None => {
                for (_, port) in self.ports.iter().filter(|(id, _)| **id != from) {
                    let _ = port.try_send(frame.clone());
                }
            }
        }
    }

    fn unplug(&mut self, id: u64) {
        self.ports.remove(&id);
        self.learned.retain(|_, port| *port != id);
    }
}

/// Serves one segment until it has been empty for [`IDLE_EXIT`].
pub fn serve(socket: &Path) -> Result<()> {
    serve_until_idle(socket, IDLE_EXIT)
}

fn serve_until_idle(socket: &Path, idle_exit: Duration) -> Result<()> {
    let listener = Listener::bind(socket)?;
    let switch = Arc::new(Mutex::new(Switch::default()));
    let mut last_used = Instant::now();
    for id in 0.. {
        let stream = loop {
            match listener.accept(Duration::from_millis(500).min(idle_exit)) {
                Ok(stream) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    if !switch.lock().unwrap().ports.is_empty() {
                        last_used = Instant::now();
                    } else if last_used.elapsed() >= idle_exit {
                        let _ = std::fs::remove_file(socket);
                        return Ok(());
                    }
                }
                Err(e) => return Err(e.into()),
            }
        };
        plug(id, stream, &switch)?;
    }
    Ok(())
}

fn plug(id: u64, stream: Stream, switch: &Arc<Mutex<Switch>>) -> Result<()> {
    let (tx, rx) = sync_channel::<Arc<[u8]>>(QUEUE);
    let mut writer = stream.clone();
    switch.lock().unwrap().ports.insert(id, tx);
    std::thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            if writer.write_all(&frame).is_err() {
                break;
            }
        }
        writer.shutdown();
    });
    let switch = switch.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::with_capacity(MAX_FRAME, stream);
        while let Some(frame) = read_ethernet(&mut reader) {
            switch.lock().unwrap().forward(id, frame);
        }
        switch.lock().unwrap().unplug(id);
    });
    Ok(())
}

fn read_ethernet(reader: &mut impl Read) -> Option<Arc<[u8]>> {
    let mut prefix = [0u8; 4];
    reader.read_exact(&mut prefix).ok()?;
    let length = u32::from_be_bytes(prefix) as usize;
    if length > MAX_FRAME {
        return None;
    }
    let mut frame = vec![0u8; 4 + length];
    frame[..4].copy_from_slice(&prefix);
    reader.read_exact(&mut frame[4..]).ok()?;
    Some(frame.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(to: u8, from: u8, body: u8) -> Vec<u8> {
        let mut f = 14u32.to_be_bytes().to_vec();
        f.extend_from_slice(&[to; 6]);
        f.extend_from_slice(&[from; 6]);
        f.extend_from_slice(&[body, body]);
        f
    }

    fn receive(stream: &mut Stream) -> Option<u8> {
        let mut f = [0u8; 18];
        stream.read_exact(&mut f).ok().map(|_| f[17])
    }

    #[test]
    fn floods_unknown_then_learns() {
        let path = std::env::temp_dir().join(format!("emupilot-lan-{}.sock", std::process::id()));
        let server_path = path.clone();
        let server = std::thread::spawn(move || serve_until_idle(&server_path, Duration::from_millis(400)));
        let connect = || {
            for _ in 0..100 {
                if let Ok(s) = Stream::connect(&path) {
                    s.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
                    return s;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("switch did not start");
        };
        let (mut a, mut b, mut c) = (connect(), connect(), connect());
        std::thread::sleep(Duration::from_millis(200));

        a.write_all(&frame(0xFF, 0x02, 1)).unwrap();
        assert_eq!((receive(&mut b), receive(&mut c)), (Some(1), Some(1)));

        // The switch saw 02 behind `a`, so the answer goes there and nowhere else.
        b.write_all(&frame(0x02, 0x04, 2)).unwrap();
        assert_eq!(receive(&mut a), Some(2));
        assert_eq!(receive(&mut c), None);

        drop((a, b, c));
        server.join().unwrap().unwrap();
        assert!(!path.exists());
    }
}
