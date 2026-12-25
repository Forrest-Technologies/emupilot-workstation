//! Only children spawned by this app can be reopened. Never signal a PID from disk.
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    process::{Child, ChildStdin, ChildStdout},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, Instant},
};
struct Owner(Mutex<Child>);
impl Drop for Owner {
    fn drop(&mut self) {
        let child = self.0.get_mut().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}
type Children = HashMap<(u32, u64), Weak<Owner>>;
static CHILDREN: LazyLock<Mutex<Children>> = LazyLock::new(Default::default);
pub struct Process {
    pub pid: u32,
    created: u64,
    child: Arc<Owner>,
}
impl Process {
    pub fn from_child(c: Child) -> Self {
        let pid = c.id();
        let created = uuid::Uuid::new_v4().as_u128() as u64;
        let child = Arc::new(Owner(Mutex::new(c)));
        let mut children = CHILDREN.lock().unwrap();
        children.retain(|_, v| v.strong_count() > 0);
        children.insert((pid, created), Arc::downgrade(&child));
        Self { pid, created, child }
    }
    pub fn created(&self) -> u64 {
        self.created
    }
    pub fn reopen(pid: u32, created: u64) -> Option<Self> {
        let child = CHILDREN.lock().unwrap().get(&(pid, created))?.upgrade()?;
        let p = Self { pid, created, child };
        p.is_alive().then_some(p)
    }
    pub fn serial(&self) -> Result<(ChildStdin, ChildStdout)> {
        let mut c = self.child.0.lock().unwrap();
        Ok((c.stdin.take().context("Missing serial input")?, c.stdout.take().context("Missing serial output")?))
    }
    pub fn is_alive(&self) -> bool {
        matches!(self.child.0.lock().unwrap().try_wait(), Ok(None))
    }
    pub fn wait(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while self.is_alive() {
            if start.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
    pub fn exit_code(&self) -> u32 {
        use std::os::unix::process::ExitStatusExt;
        let status = self.child.0.lock().unwrap().try_wait().ok().flatten();
        // Like a shell, this says which signal has ended the process.
        status.and_then(|s| s.code().or(s.signal().map(|n| 128 + n))).unwrap_or(1) as u32
    }
    pub fn kill(&self) {
        let _ = self.child.0.lock().unwrap().kill();
        self.wait(Duration::from_secs(5));
    }
}

/// The memory of another process, as far as this system lets one reach it. Linux and Android do, for a process that
/// this one has started. Others, such as macOS, do not, and then QEMU is asked instead.
pub struct Memory {
    #[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
    pid: libc::pid_t,
}

impl Memory {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn of(pid: u32) -> std::io::Result<Self> {
        Ok(Self { pid: pid as libc::pid_t })
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub fn of(_pid: u32) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn move_bytes(&self, address: u64, local: *mut libc::c_void, length: usize, is_read: bool) -> std::io::Result<()> {
        let mut done = 0;
        while done < length {
            let here = libc::iovec { iov_base: unsafe { local.cast::<u8>().add(done) }.cast(), iov_len: length - done };
            let there =
                libc::iovec { iov_base: (address as usize + done) as *mut libc::c_void, iov_len: length - done };
            // SAFETY: both pieces are as long as stated, and the other process is only read or written by the kernel.
            let moved = unsafe {
                match is_read {
                    true => libc::process_vm_readv(self.pid, &here, 1, &there, 1, 0),
                    false => libc::process_vm_writev(self.pid, &here, 1, &there, 1, 0),
                }
            };
            match moved {
                -1 => return Err(std::io::Error::last_os_error()),
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                moved => done += moved as usize,
            }
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn read(&self, address: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        self.move_bytes(address, buffer.as_mut_ptr().cast(), buffer.len(), true)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn write(&self, address: u64, bytes: &[u8]) -> std::io::Result<()> {
        self.move_bytes(address, bytes.as_ptr().cast_mut().cast(), bytes.len(), false)
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub fn read(&self, _address: u64, _buffer: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub fn write(&self, _address: u64, _bytes: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Processors of other systems see what was written. QEMU throws away code it has translated from memory that
    /// the guest writes, and does not notice this, as on Windows.
    pub fn code_changed(&self, _address: u64, _length: usize) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn reaches_the_memory_of_a_process() {
        let memory = Memory::of(std::process::id()).unwrap();
        let mut place = vec![1u8, 2, 3, 4];
        let address = place.as_mut_ptr() as u64;
        memory.write(address + 1, &[9, 8]).unwrap();
        let mut seen = [0; 4];
        memory.read(address, &mut seen).unwrap();
        assert_eq!(seen, [1, 9, 8, 4]);
        assert!(memory.read(16, &mut seen).is_err());
    }
}
