//! Local MCP relay. The UI owns the library and answers requests on its event loop.
use super::*;
use emupilot_core::{
    agents::{Permission, Right},
    setup::Software,
};
use emupilot_mcp::{Caller, Host as McpHost, Server, relay, transport};
use std::{
    io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    thread,
    time::Instant,
};

pub(super) fn relay_to_app(dir: &Path) -> Result<()> {
    relay::relay(
        || {
            let stream = UnixStream::connect(dir.join("mcp.sock"))
                .map_err(|e| io::Error::new(e.kind(), format!("Open EmuPilot Workstation first. {e}")))?;
            Ok(relay::Connection { from: Box::new(stream.try_clone()?), to: Box::new(stream) })
        },
        io::stdin().lock(),
        io::stdout(),
    )?;
    Ok(())
}

struct Local {
    env: Arc<Env>,
    root: PathBuf,
    events: mpsc::Sender<Request>,
}
enum Request {
    List(mpsc::Sender<Vec<Arc<Vm>>>),
    Add(PathBuf, mpsc::Sender<Result<Arc<Vm>>>),
    Deleted(Uuid),
    Notice(String),
    Ask(Question),
}
struct Question {
    caller: String,
    right: Right,
    answer: mpsc::Sender<bool>,
    until: Instant,
}
impl McpHost for Local {
    fn env(&self) -> Arc<Env> {
        self.env.clone()
    }
    fn vms(&self) -> Vec<Arc<Vm>> {
        let (tx, rx) = mpsc::channel();
        if self.events.send(Request::List(tx)).is_err() {
            return vec![];
        }
        rx.recv().unwrap_or_default()
    }
    fn add(&self, _: &Caller, file: &Path) -> Result<Arc<Vm>> {
        let (tx, rx) = mpsc::channel();
        self.events.send(Request::Add(file.into(), tx)).map_err(|_| anyhow::anyhow!("Workstation closed"))?;
        rx.recv()?
    }
    fn delete(&self, vm: &Arc<Vm>) -> Result<()> {
        vm.delete_from_disk()?;
        let _ = self.events.send(Request::Deleted(vm.id));
        Ok(())
    }
    fn images(&self) -> PathBuf {
        self.root.join(".images")
    }
    fn software(&self) -> Result<Software> {
        let tools = std::env::current_exe()?.parent().context("Missing installation folder")?.to_owned();
        let virtio_iso = tools.join("virtio-win.iso");
        ensure!(virtio_iso.is_file(), "Place virtio-win.iso beside EmuPilot Workstation for automatic driver setup.");
        Ok(Software { tools, virtio_iso })
    }
    fn region(&self) -> (String, String) {
        let locale = std::env::var("LANG").unwrap_or_default();
        let locale = locale.split(['.', '@']).next().unwrap_or_default().replace('_', "-");
        (if locale.contains('-') { locale } else { "en-US".into() }, "UTC".into())
    }
    fn allow(&self, caller: &Caller, right: &Right) -> Result<()> {
        let permission = self.env.prefs.lock().unwrap().agents.decide(right);
        match permission {
            Permission::Allow => Ok(()),
            Permission::Deny => anyhow::bail!("Agent access denied"),
            Permission::Ask => {
                let (answer, rx) = mpsc::channel();
                let timeout = Duration::from_secs(120);
                let question = Question {
                    caller: caller.name.clone(),
                    right: right.clone(),
                    answer,
                    until: Instant::now() + timeout,
                };
                self.events.send(Request::Ask(question)).map_err(|_| anyhow::anyhow!("Workstation closed"))?;
                ensure!(rx.recv_timeout(timeout).unwrap_or(false), "Permission was not granted.");
                Ok(())
            }
        }
    }
    fn notice(&self, caller: &Caller, vm: &Arc<Vm>, what: &str, _: bool) -> Result<()> {
        ensure!(self.env.prefs.lock().unwrap().agents.enabled, "Agent access is off.");
        let _ = self.events.send(Request::Notice(format!("{} · {} · {what}", caller.name, vm.name())));
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Bridge {
    requests: Option<mpsc::Receiver<Request>>,
    waiting: std::collections::VecDeque<Question>,
    socket: Option<PathBuf>,
    _lock: Option<fs::File>,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(socket) = self.socket.take() {
            let _ = fs::remove_file(socket);
        }
    }
}
impl Desktop {
    pub(super) fn listen(&mut self, dir: &Path) -> Result<()> {
        if !dir.exists() {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        let metadata = dir.symlink_metadata()?;
        ensure!(
            metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "{} must be a private directory",
            dir.display()
        );
        let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
        lock.try_lock().context("EmuPilot Workstation is already open")?;
        let path = dir.join("mcp.sock");
        if let Ok(meta) = path.symlink_metadata() {
            ensure!(meta.file_type().is_socket(), "Unexpected file at {}", path.display());
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        let (tx, rx) = mpsc::channel();
        let server = Server::new(Arc::new(Local { env: self.env.clone(), root: self.root.clone(), events: tx }));
        self.bridge = Bridge { requests: Some(rx), socket: Some(path), _lock: Some(lock), waiting: Default::default() };
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                if let Ok(reader) = stream.try_clone() {
                    thread::spawn(move || transport::serve(&server, reader, stream));
                }
            }
        });
        Ok(())
    }
    pub(super) fn awaiting_permission(&self) -> bool {
        !self.bridge.waiting.is_empty()
    }
    pub(super) fn agent_requests(&mut self, ctx: &Context) {
        while let Some(request) = self.bridge.requests.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match request {
                Request::List(tx) => {
                    let _ = tx.send(self.machines.clone());
                }
                Request::Add(file, tx) => {
                    let _ = tx.send(self.add(file).map(|i| self.machines[i].clone()));
                }
                Request::Deleted(id) => self.forget(id),
                Request::Notice(s) => self.status = s,
                Request::Ask(q) => self.bridge.waiting.push_back(q),
            }
        }
        let now = Instant::now();
        self.bridge.waiting.retain(|q| q.until > now);
        if self.confirm.is_some() || self.import.is_some() || self.closing.is_some() {
            return;
        }
        let Some(q) = self.bridge.waiting.front() else { return };
        let name =
            |id: &Uuid| self.machines.iter().find(|vm| vm.id == *id).map_or_else(|| id.to_string(), |vm| vm.name());
        let detail = match &q.right {
            Right::Operate(id) => format!("View, control and change {}", name(id)),
            Right::Hardware(id) => format!("Inspect and change hardware on {}", name(id)),
            Right::Delete(id) => format!("Permanently delete {} and its files", name(id)),
            Right::Create => "Create a virtual machine".into(),
            Right::Files { path, write } => format!("{} {}", if *write { "Write to" } else { "Read" }, path.display()),
        };
        let mut answer = None;
        egui::Modal::new(Id::new("agent request")).show(ctx, |ui| {
            ui.set_max_width(460.);
            ui.heading("Agent permission");
            ui.label(format!("Requested by {}", q.caller));
            ui.strong(detail);
            ui.horizontal(|ui| {
                if ui.button("Deny").clicked() {
                    answer = Some(false);
                }
                if ui.button("Allow once").clicked() {
                    answer = Some(true);
                }
            });
        });
        if let Some(answer) = answer
            && let Some(q) = self.bridge.waiting.pop_front()
        {
            let allowed = answer && self.env.prefs.lock().unwrap().agents.decide(&q.right) != Permission::Deny;
            let _ = q.answer.send(allowed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_waits_for_an_explicit_answer_and_deny_never_prompts() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ep-{}", Uuid::new_v4()));
        let app = Desktop::new(root.clone())?;
        let (events, rx) = mpsc::channel();
        let local = Local { env: app.env.clone(), root: root.clone(), events };
        let caller = Caller { name: "Test".into(), outside: false, step: 1, connection: 1 };
        for approved in [false, true] {
            thread::scope(|scope| {
                let request = scope.spawn(|| local.allow(&caller, &Right::Create));
                let Request::Ask(q) = rx.recv_timeout(Duration::from_secs(2)).unwrap() else { panic!() };
                assert_eq!(q.right, Right::Create);
                q.answer.send(approved).unwrap();
                assert_eq!(request.join().unwrap().is_ok(), approved);
            });
        }
        local.env.prefs.lock().unwrap().agents.enabled = false;
        assert!(local.allow(&caller, &Right::Create).is_err());
        assert!(rx.try_recv().is_err());
        fs::remove_dir(root)?;
        Ok(())
    }
}
