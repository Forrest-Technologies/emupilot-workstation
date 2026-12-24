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
