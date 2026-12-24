//! Unix-domain stream sockets for local QEMU channels.
//!
//! Every channel to QEMU (monitor, display, guest agent, saved state) uses one of these rather than
//! loopback TCP. A socket file inherits the ACL of the user's profile directory, so other accounts on
//! the machine cannot reach a VM's monitor, and a well-known path lets a restarted app find its VMs.

use std::io::{self, Read, Write};
use std::net::Shutdown;
#[cfg(windows)]
use std::os::windows::io::AsRawSocket;
use std::path::Path;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use socket2::{Domain, SockAddr, Socket, Type};
#[cfg(windows)]
use windows::Win32::Networking::WinSock::{SOCKET, WSADuplicateSocketW, WSAPROTOCOL_INFOW};

/// Longest path `sockaddr_un` can carry, excluding the terminator.
pub const MAX_SOCKET_PATH: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// Clones share the handle. Windows lets programs that are started inherit copies of it, whatever one asks for, and
/// they would keep the connection open.
#[derive(Clone)]
pub struct Stream(Arc<Socket>);

impl Stream {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        socket.connect(&SockAddr::unix(path)?)?;
        Ok(Self(Arc::new(socket)))
    }

    /// Two ends of a connection.
    #[cfg(windows)]
    pub fn pair() -> io::Result<(Self, Self)> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let name = format!("emupilot-pair-{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let listener = Listener::bind(&path)?;
        let ends = Self::connect(&path).and_then(|a| Ok((a, listener.accept(Duration::from_secs(5))?)));
        let _ = std::fs::remove_file(&path);
        ends
    }

    #[cfg(unix)]
    pub fn pair() -> io::Result<(Self, Self)> {
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        Ok((Self(Arc::new(a.into())), Self(Arc::new(b.into()))))
    }

    /// What another process needs to open this socket as its own, which it has to do before this one is closed.
    #[cfg(windows)]
    pub fn share_with(&self, process: u32) -> io::Result<Vec<u8>> {
        let mut info = WSAPROTOCOL_INFOW::default();
        let socket = SOCKET(self.0.as_raw_socket() as usize);
        // SAFETY: the structure consists of numbers without gaps, so all of its bytes can be read.
        unsafe {
            if WSADuplicateSocketW(socket, process, &mut info) != 0 {
                return Err(io::Error::last_os_error());
            }
            let bytes = std::slice::from_raw_parts((&raw const info).cast::<u8>(), size_of::<WSAPROTOCOL_INFOW>());
            Ok(bytes.to_vec())
        }
    }

    pub fn shutdown(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }

    /// Tells the other end that nothing more will come. What it still has to say gets here.
    pub fn finish(&self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Listener(Socket);

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let _ = std::fs::remove_file(path);
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        socket.bind(&SockAddr::unix(path)?)?;
        socket.listen(16)?;
        Ok(Self(socket))
    }

    /// Waits for one peer, however long it takes.
    pub fn wait(&self) -> io::Result<Stream> {
        self.0.set_nonblocking(false)?;
        self.0.accept().map(|(peer, _)| Stream(Arc::new(peer)))
    }

    /// Waits for one peer, giving up after `timeout`.
    pub fn accept(&self, timeout: Duration) -> io::Result<Stream> {
        self.0.set_nonblocking(true)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.0.accept() {
                Ok((peer, _)) => {
                    peer.set_nonblocking(false)?;
                    return Ok(Stream(Arc::new(peer)));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_bytes_over_a_socket_file() {
        let path = std::env::temp_dir().join(format!("emupilot-net-{}.sock", std::process::id()));
        let listener = Listener::bind(&path).unwrap();
        let client_path = path.clone();
        let client = std::thread::spawn(move || {
            let mut s = Stream::connect(&client_path).unwrap();
            s.write_all(b"ping").unwrap();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).unwrap();
            buf
        });
        let mut peer = listener.accept(Duration::from_secs(5)).unwrap();
        let mut buf = [0u8; 4];
        peer.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        peer.write_all(b"pong").unwrap();
        assert_eq!(&client.join().unwrap(), b"pong");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn pairs_are_connected() {
        let (mut a, mut b) = Stream::pair().unwrap();
        a.write_all(b"there").unwrap();
        let mut buf = [0u8; 5];
        b.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"there");
        #[cfg(windows)]
        assert!(a.share_with(std::process::id()).unwrap().len() > 600);
        b.write_all(b"reply").unwrap();
        a.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"reply");
        a.finish();
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        drop(a);
        assert_eq!(b.read(&mut buf).unwrap(), 0);
    }

    /// A virtual machine that is started later must not keep the connection of another one open.
    #[test]
    #[cfg(windows)]
    fn programs_that_are_started_do_not_inherit_connections() {
        let (a, mut b) = Stream::pair().unwrap();
        let clone = a.clone();
        let mut other = std::process::Command::new("ping");
        other.args(["-n", "20", "127.0.0.1"]).stdout(std::process::Stdio::null());
        let mut other = other.spawn().unwrap();
        drop((a, clone));
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let end = b.read(&mut [0]);
        other.kill().and_then(|()| other.wait()).unwrap();
        assert_eq!(end.unwrap(), 0);
    }

    #[test]
    fn accept_times_out() {
        let path = std::env::temp_dir().join(format!("emupilot-net-to-{}.sock", std::process::id()));
        let listener = Listener::bind(&path).unwrap();
        let err = listener.accept(Duration::from_millis(50)).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let _ = std::fs::remove_file(path);
    }
}
