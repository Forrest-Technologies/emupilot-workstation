//! What agents can do. Every tool is a structure for its input, whose comments are the documentation agents get,
//! and a function.

mod atlas;
mod extract;
mod guest;
mod hardware;
mod machines;
pub mod resources;
mod screen;
pub mod seat;
mod sources;
pub mod state;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use emupilot_core::agents::{Permission, Right, contains, real_path};
use emupilot_core::base64;
use emupilot_core::vm::Vm;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::protocol::Server;
use crate::{Caller, Host};

/// One use of a tool.
pub struct Call<'a> {
    pub server: &'a Server,
    pub(crate) request: &'a crate::protocol::Request,
    pub caller: Caller,
    /// The agent does not want the answer anymore.
    pub gone: Arc<AtomicBool>,
    /// Set when the agent wants to hear how it goes.
    pub token: Option<Value>,
    pub send: &'a (dyn Fn(Value) + Send + Sync),
    pub steps: AtomicU64,
}

impl Call<'_> {
    pub fn host(&self) -> &dyn Host {
        &*self.server.host
    }

    pub fn is_wanted(&self) -> Result<()> {
        if self.gone.load(Ordering::SeqCst) {
            bail!("Cancelled.");
        }
        Ok(())
    }

    pub fn pause(&self, time: Duration) -> Result<()> {
        let end = Instant::now() + time;
        loop {
            self.is_wanted()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
    }

    /// Also tells programs that give up on silent servers that there is still work going on.
    pub fn tell(&self, what: &str) {
        if let Some(token) = &self.token {
            let step = self.steps.fetch_add(1, Ordering::Relaxed) + 1;
            let params = json!({ "progressToken": token, "progress": step, "message": what });
            (self.send)(json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": params }));
        }
    }

    /// Waits until `done` has something to say. `None` when that takes longer than `limit`.
    pub fn until<T>(&self, limit: Duration, mut done: impl FnMut() -> Result<Option<T>>) -> Result<Option<T>> {
        let start = Instant::now();
        let mut told = start;
        loop {
            if let Some(found) = done()? {
                return Ok(Some(found));
            }
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Ok(None);
            }
            if told.elapsed() > Duration::from_secs(5) {
                told = Instant::now();
                self.tell(&format!("Waiting for {} seconds", start.elapsed().as_secs()));
            }
            self.pause(left.min(Duration::from_millis(200)))?;
        }
    }

    /// The virtual machine an agent means.
    pub fn find(&self, name: Option<&str>) -> Result<Arc<Vm>> {
        let vms = visible(self.host());
        let names = |vms: &[Arc<Vm>]| vms.iter().map(|vm| format!("'{}'", vm.name())).collect::<Vec<_>>().join(", ");
        let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
            let running: Vec<_> = vms.iter().filter(|vm| vm.power().is_live()).cloned().collect();
            return match running.as_slice() {
                [one] => Ok(one.clone()),
                [] => match vms.as_slice() {
                    [one] => Ok(one.clone()),
                    [] => bail!("There is no virtual machine yet. Make one with create_vm."),
                    _ => bail!("No virtual machine is running. Name the one you mean in `vm`: {}.", names(&vms)),
                },
                several => bail!("Several virtual machines are running. Name one in `vm`: {}.", names(several)),
            };
        };
        if let Some(vm) = vms.iter().find(|vm| vm.id.to_string().eq_ignore_ascii_case(name)) {
            return Ok(vm.clone());
        }
        let same: Vec<_> = vms.iter().filter(|vm| vm.name().eq_ignore_ascii_case(name)).cloned().collect();
        match same.as_slice() {
            [one] => Ok(one.clone()),
            [] if vms.is_empty() => bail!("There is no virtual machine yet. Make one with create_vm."),
            [] => bail!("There is no virtual machine '{name}'. There are {}.", names(&vms)),
            _ => bail!("Several virtual machines are named '{name}'. Use the id from list_vms."),
        }
    }

    /// The virtual machine an agent means, if it may use it.
    pub fn enter(&self, name: Option<&str>) -> Result<Arc<Vm>> {
        let vm = self.find(name)?;
        self.host().allow(&self.caller, &Right::Operate(vm.id))?;
        Ok(vm)
    }

    /// The same for one purpose. `what` is for the user who looks over the agent's shoulder.
    pub fn vm(&self, name: Option<&str>, what: &str, acts: bool) -> Result<Arc<Vm>> {
        let vm = self.enter(name)?;
        self.host().notice(&self.caller, &vm, what, acts)?;
        Ok(vm)
    }

    /// The same for work below the operating system.
    pub fn board(&self, name: Option<&str>, what: &str, acts: bool) -> Result<Arc<Vm>> {
        let vm = self.find(name)?;
        self.host().allow(&self.caller, &Right::Hardware(vm.id))?;
        self.host().notice(&self.caller, &vm, what, acts)?;
        Ok(vm)
    }

    /// A file or folder of this computer that the agent may use.
    pub fn local(&self, path: &str, write: bool) -> Result<std::path::PathBuf> {
        if let Some(place) = self.host().place(path) {
            let path = place?;
            self.host().allow(&self.caller, &Right::Files { path: path.clone(), write })?;
            return Ok(path);
        }
        let path = real_path(path)?;
        let env = self.host().env();
        // Whoever can write there decides what QEMU does, and could leave the virtual machine.
        let own = env.run_dir.parent().is_some_and(|data| contains(data, &path));
        let in_vm = self.host().vms().iter().any(|vm| {
            let folder = real_path(&vm.folder().to_string_lossy()).unwrap_or_else(|_| vm.folder().to_owned());
            contains(&folder, &path) || (path.is_dir() && contains(&path, &folder))
        });
        if own || (write && in_vm) {
            bail!("The files of EmuPilot Workstation and of its virtual machines cannot be used for this.");
        }
        self.host().allow(&self.caller, &Right::Files { path: path.clone(), write })?;
        Ok(path)
    }
}

/// The virtual machines agents get to know about.
pub fn visible(host: &dyn Host) -> Vec<Arc<Vm>> {
    let agents = host.env().prefs.lock().unwrap().agents.clone();
    host.vms().into_iter().filter(|vm| agents.decide(&Right::Operate(vm.id)) != Permission::Deny).collect()
}

/// Whether agents get to see the tools that reach below the operating system at all.
pub fn may_reach_hardware(host: &dyn Host) -> bool {
    let env = host.env();
    let prefs = env.prefs.lock().unwrap();
    let agents = &prefs.agents;
    let wanted = |p: Permission| p != Permission::Deny;
    wanted(agents.hardware) || agents.machines.values().any(|g| g.hardware.is_some_and(wanted))
}

/// What a tool does to the world, for programs that ask their user before some uses.
#[derive(Clone, Copy, PartialEq)]
pub enum Effect {
    Looks,
    Changes,
    /// Something can be lost.
    Destroys,
}

/// Whose business one use of a tool is, for a host that asks its user before some of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stakes {
    /// It only looks, or leaves nothing behind.
    Looks,
    /// It looks at something that belongs to a person, such as where they are.
    Private,
    Acts,
    /// Nothing brings back what it takes away.
    Final,
}

type Work = Box<dyn Fn(&Call, Value) -> Result<Reply> + Send + Sync>;

pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    description: &'static str,
    input: Value,
    effect: Effect,
    /// Set where that says more than the effect.
    stakes: Option<fn(&Value) -> Stakes>,
    pub hardware: bool,
    work: Work,
}

/// Makes a tool. The comments of `I` are what agents read about its input.
pub fn tool<I: DeserializeOwned + JsonSchema + 'static>(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    effect: Effect,
    work: impl Fn(&Call, I) -> Result<Reply> + Send + Sync + 'static,
) -> Tool {
    let settings = SchemaSettings::draft2020_12().with(|s| {
        s.meta_schema = None;
        s.inline_subschemas = true;
    });
    let mut input = settings.into_generator().into_root_schema_for::<I>().to_value();
    simplify(&mut input);
    input.as_object_mut().unwrap().remove("description");
    let schema = input.clone();
    let work = move |call: &Call, given: Value| match I::deserialize(&given) {
        Ok(input) => work(call, input),
        Err(e) => match misfit("", &schema, &given) {
            Some(what) => bail!("The input of {name} is not right: {what}."),
            None => bail!("The input of {name} is not right: {e}."),
        },
    };
    Tool { name, title, description, input, effect, stakes: None, hardware: false, work: Box::new(work) }
}

/// The first part of some input that is of another kind than the schema wants, in words that say what to give instead.
fn misfit(place: &str, schema: &Value, given: &Value) -> Option<String> {
    let kind = match given {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let fits = |wanted: &str| wanted == kind || wanted == "number" && kind == "integer";
    let is_fine = match &schema["type"] {
        Value::String(wanted) => fits(wanted),
        Value::Array(all) => all.iter().filter_map(Value::as_str).any(fits),
        // Something that has several forms explains itself.
        _ => return None,
    };
    if !is_fine {
        let place = if place.is_empty() { "it" } else { &format!("`{place}`") };
        return Some(format!("{place} has to be {}, not {}", shape(schema, true), brief(&given.to_string(), 60)));
    }
    let inside = |name: &str| if place.is_empty() { name.to_owned() } else { format!("{place}.{name}") };
    match given {
        Value::Object(given) => {
            let known =
                |(name, value): (&String, &Value)| misfit(&inside(name), schema["properties"].get(name)?, value);
            given.iter().find_map(known)
        }
        Value::Array(given) => {
            given.iter().enumerate().find_map(|(at, value)| misfit(&format!("{place}[{at}]"), &schema["items"], value))
        }
        _ => None,
    }
}

/// What a schema wants, such as `{name: string, password?: string}`.
fn shape(schema: &Value, is_open: bool) -> String {
    let kind = match &schema["type"] {
        Value::Array(all) => all.iter().filter_map(Value::as_str).find(|kind| *kind != "null").unwrap_or_default(),
        kind => kind.as_str().unwrap_or("something else"),
    };
    match (kind, schema["properties"].as_object()) {
        ("object", Some(properties)) if is_open => {
            let needed = |name: &str| schema["required"].as_array().is_some_and(|all| all.iter().any(|n| n == name));
            let part = |(name, schema): (&String, &Value)| {
                format!("{name}{}: {}", if needed(name) { "" } else { "?" }, shape(schema, false))
            };
            format!("{{{}}}", properties.iter().map(part).collect::<Vec<_>>().join(", "))
        }
        ("array", _) => format!("[{}, ...]", shape(&schema["items"], is_open)),
        _ => kind.into(),
    }
}

/// The beginning of a text that may be long.
fn brief(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.into(),
    }
}

impl Tool {
    /// Says whose business it is to use this with some input.
    pub fn weighed(mut self, stakes: fn(&Value) -> Stakes) -> Self {
        self.stakes = Some(stakes);
        self
    }

    pub fn stakes(&self, input: &Value) -> Stakes {
        match (self.stakes, self.effect) {
            (Some(stakes), _) => stakes(input),
            (None, Effect::Looks) => Stakes::Looks,
            (None, _) => Stakes::Acts,
        }
    }

    fn below(mut self) -> Self {
        self.hardware = true;
        self
    }

    /// Changes the input before it is read, to take what models are used to from elsewhere.
    pub fn adapting(mut self, adapt: fn(&mut Value)) -> Self {
        let work = self.work;
        self.work = Box::new(move |call, mut input| {
            adapt(&mut input);
            work(call, input)
        });
        self
    }

    pub fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.input,
            "annotations": {
                "readOnlyHint": self.effect == Effect::Looks,
                "destructiveHint": self.effect == Effect::Destroys,
                "openWorldHint": false,
            },
        })
    }

    pub fn run(&self, call: &Call, input: Value) -> Result<Reply> {
        (self.work)(call, input)
    }

    /// What some programs would not understand about it, for tests.
    pub fn faults(&self) -> Vec<String> {
        let mut faults = Vec::new();
        let mut fault = |what: String| faults.push(format!("{}: {what}", self.name));
        if self.input["type"] != "object" || self.input["additionalProperties"] != false {
            fault(format!("the input is no closed object: {}", self.input));
        }
        for word in ["anyOf", "oneOf", "allOf", "$defs", "$schema"] {
            if self.input.get(word).is_some() {
                fault(format!("has {word}"));
            }
        }
        let text = self.input.to_string();
        for word in ["\"null\"", "$ref"] {
            if text.contains(word) {
                fault(format!("has {word}"));
            }
        }
        for (property, schema) in self.input["properties"].as_object().into_iter().flatten() {
            if !schema["description"].is_string() {
                fault(format!("{property} is not explained: {schema}"));
            }
        }
        if self.description.len() >= 1600 {
            fault("takes too much space".into());
        }
        faults
    }
}

/// Leaves out what only programs would read, and what some of them do not understand.
fn simplify(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            object.remove("title");
            object.remove("format");
            if object.get("default").is_some_and(Value::is_null) {
                object.remove("default");
            }
            // Whatever is optional may be left out, so it does not have to be null as well.
            if let Some(Value::Array(types)) = object.get_mut("type") {
                types.retain(|t| t != "null");
                if let [only] = types.as_slice() {
                    let only = only.clone();
                    object.insert("type".into(), only);
                }
            }
            if let Some(Value::Array(options)) = object.get_mut("anyOf") {
                options.retain(|o| o["type"] != "null");
                if let [Value::Object(only)] = options.as_mut_slice() {
                    let only = std::mem::take(only);
                    object.remove("anyOf");
                    for (key, value) in only {
                        object.entry(key).or_insert(value);
                    }
                }
            }
            if let Some(Value::Array(values)) = object.get_mut("enum") {
                values.retain(|v| !v.is_null());
            }
            for (key, value) in object.iter_mut() {
                // Here the keys are names of ours.
                if key == "properties" {
                    value.as_object_mut().into_iter().flatten().for_each(|(_, schema)| simplify(schema));
                } else {
                    simplify(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(simplify),
        _ => {}
    }
}

/// What a tool answers: texts and pictures, in order.
#[derive(Default)]
pub struct Reply {
    content: Vec<Value>,
    failed: bool,
}

impl Reply {
    pub fn text(text: impl Into<String>) -> Self {
        Self::default().and_text(text)
    }

    pub fn json(value: &impl Serialize) -> Result<Self> {
        Ok(Self::text(serde_json::to_string(value)?))
    }

    pub fn and_text(mut self, text: impl Into<String>) -> Self {
        self.content.push(json!({ "type": "text", "text": text.into() }));
        self
    }

    pub fn and_image(mut self, call: &Call, mime: &str, bytes: &[u8]) -> Result<Self> {
        call.request.reserve_picture(bytes.len())?;
        let mut part = json!({ "type": "image", "mimeType": mime });
        part["data"] = Value::String(base64::encode(bytes));
        self.content.push(part);
        Ok(self)
    }

    /// A missing follow-up image must not invite a second click or keystroke.
    pub fn after_action(self, screenshot: Result<Self>) -> Self {
        match screenshot {
            Ok(image) => self.and(image),
            Err(e) => self.and_text(format!("Actions completed. Do not repeat them. Screenshot unavailable: {e:#}")),
        }
    }

    /// This and then the other one.
    pub fn and(mut self, more: Reply) -> Self {
        self.content.extend(more.content);
        self.failed |= more.failed;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    /// Shows something about a failure that words cannot.
    pub fn with_failure(mut self) -> Self {
        self.failed = true;
        self
    }

    /// What it says, if that is about something that did not work.
    pub fn failure(&self) -> Option<String> {
        let text = self.content.iter().find_map(|part| part["text"].as_str());
        self.failed.then(|| text.unwrap_or("It did not work.").to_owned())
    }

    pub fn into_result(self) -> Value {
        let mut result = json!({ "isError": self.failed });
        result["content"] = Value::Array(self.content);
        result
    }
}

pub fn all() -> Vec<Tool> {
    let parts =
        [machines::tools(), screen::tools(), guest::tools(), atlas::tools(), extract::tools(), hardware::tools()];
    parts.into_iter().flatten().collect()
}

/// Shortens a text in the middle, where it hurts least, and says so.
pub fn shortened(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let head = text.floor_char_boundary(limit / 2);
    let tail = text.ceil_char_boundary(text.len() - limit / 2);
    format!("{}\n[... {} characters left out ...]\n{}", &text[..head], tail - head, &text[tail..])
}

/// `1.5 GB`
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..0x10_0000 => format!("{:.0} KB", bytes as f64 / 1024.0),
        0x10_0000..0x4000_0000 => format!("{:.1} MB", bytes as f64 / f64::from(1 << 20)),
        _ => format!("{:.1} GB", bytes as f64 / f64::from(1 << 30)),
    }
}

/// `2026-12-23 14:05`, in the time zone of this computer.
fn when(time: time::OffsetDateTime) -> String {
    let here = time.to_offset(time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC));
    here.format(time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]")).unwrap_or_default()
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_are_ones_every_program_understands() {
        let faults: Vec<String> = all().iter().flat_map(Tool::faults).collect();
        assert!(faults.is_empty(), "{faults:#?}");
    }

    #[test]
    fn wrong_input_is_answered_with_what_is_right() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "size": { "type": ["number", "null"] },
                "user": {
                    "type": "object",
                    "properties": { "name": { "type": "string" }, "keys": { "type": "array", "items": { "type": "string" } } },
                    "required": ["name"],
                },
            },
        });
        let misfit = |given: Value| misfit("", &schema, &given).unwrap_or_default();
        assert_eq!(
            misfit(json!({ "name": "a", "user": "dev" })),
            "`user` has to be {name: string, keys?: [string, ...]}, not \"dev\""
        );
        assert_eq!(misfit(json!({ "user": { "keys": ["a", 5] } })), "`user.keys[1]` has to be string, not 5");
        assert_eq!(misfit(json!({ "size": "5" })), "`size` has to be number, not \"5\"");
        assert_eq!(misfit(json!([])), "it has to be {name?: string, size?: number, user?: object}, not []");
        // What it does not find is left to those who read the input.
        assert_eq!(misfit(json!({ "size": 5, "other": true })), "");
        assert_eq!(brief("äöü", 2), "äö...");
    }

    #[test]
    fn long_texts_are_shortened_in_the_middle() {
        let text = "ä".repeat(100);
        let short = shortened(&text, 21);
        assert!(short.starts_with("äääää\n[... 180 characters") && short.ends_with("]\näääää"), "{short}");
        assert_eq!(shortened("abc", 3), "abc");
        assert_eq!([size(5), size(2048), size(3 << 30)], ["5 bytes", "2 KB", "3.0 GB"]);
    }
}
