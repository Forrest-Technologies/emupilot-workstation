//! Agents that come over HTTP, and an application with tools of its own. No virtual machine is needed for either.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use emupilot_core::agents::Right;
use emupilot_core::host::Host as Computer;
use emupilot_core::prefs::Prefs;
use emupilot_core::setup::Software;
use emupilot_core::vm::{Env, Vm};
use emupilot_mcp::http::{self, Door};
use emupilot_mcp::{Call, Caller, Effect, Face, Host, Reply, Server, Tool, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// An application without virtual machines, which only shows some of the tools for them.
struct Bare {
    env: Arc<Env>,
    /// What it heard about the use of tools.
    heard: Arc<Mutex<Vec<String>>>,
}

impl Bare {
    fn new(heard: Arc<Mutex<Vec<String>>>) -> Arc<Self> {
        let env = Arc::new(Env {
            #[cfg(windows)]
            host: Computer::probe(),
            #[cfg(unix)]
            host: Computer,
            run_dir: std::env::temp_dir(),
            #[cfg(windows)]
            switch_exe: "unused".into(),
            prefs: Mutex::new(Prefs::default()),
            sink: Box::new(|_| {}),
        });
        Arc::new(Self { env, heard })
    }

    fn hears(&self, what: String) {
        self.heard.lock().unwrap().push(what);
    }
}

impl Host for Bare {
    fn env(&self) -> Arc<Env> {
        self.env.clone()
    }
    fn vms(&self) -> Vec<Arc<Vm>> {
        Vec::new()
    }
    fn add(&self, _: &Caller, _: &Path) -> Result<Arc<Vm>> {
        bail!("not here")
    }
    fn delete(&self, _: &Arc<Vm>) -> Result<()> {
        bail!("not here")
    }
    fn offers(&self, tool: &str) -> bool {
        tool == "list_vms"
    }
    fn software(&self) -> Result<Software> {
        bail!("not here")
    }
    fn region(&self) -> (String, String) {
        Default::default()
    }
    fn allow(&self, _: &Caller, _: &Right) -> Result<()> {
        Ok(())
    }
    fn notice(&self, _: &Caller, _: &Arc<Vm>, _: &str, _: bool) -> Result<()> {
        Ok(())
    }
    fn begins(&self, call: &Call, tool: &Tool, input: &Value) -> Result<()> {
        let from = if call.caller.outside { "outside" } else { "here" };
        self.hears(format!("{} from {from}: {} to {}", call.caller.name, tool.title, input["to"]));
        ensure!(input["to"] != 13, "Nobody counts to 13 here.");
        Ok(())
    }
    fn ended(&self, caller: &Caller, failure: Option<&str>) {
        self.hears(format!("{} is done: {}", caller.name, failure.unwrap_or("good")));
    }
}

/// Counts.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Count {
    /// How far.
    to: u32,
    /// How long each number takes, in milliseconds.
    #[serde(default)]
    pause: u64,
}

struct Site {
    server: Arc<Server>,
    door: Option<Door>,
    address: SocketAddr,
    /// The last number that was reached.
    reached: Arc<AtomicU32>,
    heard: Arc<Mutex<Vec<String>>>,
}

fn site() -> Site {
    let reached = Arc::new(AtomicU32::new(0));
    let seen = reached.clone();
    let heard = Arc::<Mutex<Vec<String>>>::default();
    let count = tool("count", "Count", "Counts, and says every number.", Effect::Looks, move |call, input: Count| {
        for n in 1..=input.to {
            call.pause(Duration::from_millis(input.pause))?;
            seen.store(n, Ordering::SeqCst);
            call.tell(&n.to_string());
        }
        Ok(Reply::text(format!("{} says {}", call.caller.name, input.to)))
    });
    assert_eq!(count.faults(), [""; 0]);
    let face = Face { name: "bare", title: "Bare", instructions: "Count.".into(), tools: vec![count] };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let server = Server::with(Bare::new(heard.clone()), face);
    let door = Door::open(server.clone(), listener, "secret").unwrap();
    Site { server, address: door.address(), door: Some(door), reached, heard }
}

struct Answer {
    status: u16,
    headers: String,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("no JSON: {}\n{}", self.headers, self.body))
    }

    /// What came as events.
    fn events(&self) -> Vec<Value> {
        let lines = self.body.lines().filter_map(|line| line.strip_prefix("data: "));
        lines.map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    fn header(&self, name: &str) -> Option<String> {
        let line = self.headers.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": "));
        line.map(str::to_owned)
    }
}

/// One connection, which may be used several times.
struct Line(BufReader<TcpStream>);

impl Line {
    fn to(site: &Site) -> Self {
        let line = TcpStream::connect(site.address).unwrap();
        line.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        Self(BufReader::new(line))
    }

    fn write(&mut self, method: &str, headers: &str, body: &str) {
        let text = format!(
            "{method} {} HTTP/1.1\r\nHost: x\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            http::PATH,
            body.len()
        );
        self.0.get_mut().write_all(text.as_bytes()).unwrap();
    }

    fn read(&mut self) -> Answer {
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(self.0.read_line(&mut headers).unwrap() > 0, "it ended after {headers:?}");
        }
        let mut answer = Answer { status: headers[9..12].parse().unwrap(), headers, body: String::new() };
        match answer.header("Content-Length") {
            Some(length) => {
                let mut body = vec![0; length.parse().unwrap()];
                self.0.read_exact(&mut body).unwrap();
                answer.body = String::from_utf8(body).unwrap();
            }
            None => drop(self.0.read_to_string(&mut answer.body).unwrap()),
        }
        answer
    }

    fn ask(&mut self, headers: &str, message: &Value) -> Answer {
        self.write(
            "POST",
            &format!("Authorization: Bearer secret\r\nAccept: application/json, text/event-stream\r\n{headers}"),
            &message.to_string(),
        );
        self.read()
    }
}

fn request(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
}

/// A request of the version without sessions, with its headers.
fn current(method: &str, mut params: Value) -> (String, Value) {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "Newer" },
        "progressToken": "p",
    });
    let name = params["name"].as_str().map_or(String::new(), |name| format!("Mcp-Name: {name}\r\n"));
    let headers = format!("MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\n{name}");
    (headers, request(method, params))
}

#[test]
fn strangers_stay_outside() {
    let site = site();
    let ping = request("ping", json!({})).to_string();
    let status = |method: &str, headers: &str| {
        let mut line = Line::to(&site);
        line.write(method, headers, &ping);
        line.read().status
    };
    let token = "Authorization: Bearer secret\r\n";
    assert_eq!(status("POST", ""), 401);
    assert_eq!(status("POST", "Authorization: Bearer Secret\r\n"), 401);
    assert_eq!(status("POST", "Authorization: Basic secret\r\n"), 401);
    assert_eq!(status("POST", &format!("{token}Origin: https://example.com\r\n")), 403);
    assert_eq!(status("GET", token), 405);
    assert_eq!(status("POST", &format!("{token}Origin: http://localhost:5173\r\n")), 200);
    assert_eq!(status("POST", "authorization: bearer secret\r\n"), 200);

    // Somebody who sends no request at all is told so.
    let mut line = Line::to(&site);
    line.0.get_mut().write_all(b"hello\r\n\r\n").unwrap();
    assert_eq!(line.read().status, 400);
}

#[test]
fn an_agent_with_a_handshake_keeps_its_session() {
    let site = site();
    let mut line = Line::to(&site);
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "Older" } });
    let answer = line.ask("", &request("initialize", hello));
    let result = &answer.json()["result"];
    assert_eq!((answer.status, &result["protocolVersion"]), (200, &json!("2025-06-18")));
    assert_eq!((&result["serverInfo"]["name"], &result["instructions"]), (&json!("bare"), &json!("Count.")));
    let session = format!("Mcp-Session-Id: {}\r\n", answer.header("Mcp-Session-Id").unwrap());
    let headers = format!("{session}MCP-Protocol-Version: 2025-06-18\r\n");

    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let answer = line.ask(&headers, &ready);
    assert_eq!((answer.status, answer.body.as_str()), (202, ""));

    // Its own tools come first, and then those for machines that make sense here.
    let tools = line.ask(&headers, &request("tools/list", json!({}))).json();
    let names: Vec<_> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| &t["name"]).collect();
    assert_eq!(names, ["count", "list_vms"]);
    let answer = line.ask(&headers, &request("tools/call", json!({ "name": "count", "arguments": { "to": 3 } })));
    assert_eq!(answer.json()["result"]["content"][0]["text"], "Older says 3", "it is known by its session");
    let vms = line.ask(&headers, &request("tools/call", json!({ "name": "list_vms" }))).json();
    let vms: Value = serde_json::from_str(vms["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(vms, json!({ "virtual_machines": [] }), "nobody can make any here");
    let wrong = line.ask(&headers, &request("tools/call", json!({ "name": "count", "arguments": { "far": 3 } })));
    assert_eq!((wrong.status, &wrong.json()["result"]["isError"]), (200, &json!(true)));
    assert_eq!(line.ask(&headers, &request("nothing", json!({}))).status, 200);

    line.write("DELETE", &format!("Authorization: Bearer secret\r\n{session}"), "");
    assert_eq!(line.read().status, 204);
    assert_eq!(line.ask(&headers, &request("ping", json!({}))).status, 404, "it has to begin anew");
}

#[test]
fn progress_comes_before_the_answer() {
    let site = site();
    let mut line = Line::to(&site);
    let (headers, message) = current("tools/call", json!({ "name": "count", "arguments": { "to": 3 } }));
    let answer = line.ask(&headers, &message);
    assert_eq!(answer.header("Content-Type").as_deref(), Some("text/event-stream"));
    let events = answer.events();
    let progress: Vec<_> = events[..3].iter().map(|e| &e["params"]["message"]).collect();
    assert_eq!(progress, ["1", "2", "3"]);
    assert_eq!((events.len(), &events[3]["id"]), (4, &json!(7)));
    assert_eq!(events[3]["result"]["content"][0]["text"], "Newer says 3");

    // Whoever does not take events gets one answer.
    let mut line = Line::to(&site);
    line.write(
        "POST",
        &format!("Authorization: Bearer secret\r\nAccept: application/json\r\n{headers}"),
        &message.to_string(),
    );
    assert_eq!(line.read().json()["result"]["content"][0]["text"], "Newer says 3");

    // A mistake has a status too, and the connection goes on.
    let (headers, message) = current("nothing", json!({}));
    let answer = line.ask(&headers, &message);
    assert_eq!((answer.status, &answer.json()["error"]["code"]), (404, &json!(-32601)));
    let (headers, message) = current("tools/call", json!({ "name": "count", "arguments": {} }));
    let answer = line.ask(&headers.replace("count", "other"), &message);
    assert_eq!((answer.status, &answer.json()["error"]["code"]), (400, &json!(-32020)));
}

#[test]
fn whoever_offers_the_tools_hears_about_every_use() {
    let site = site();
    let mut line = Line::to(&site);
    let mut count = |input: Value| {
        let (headers, message) = current("tools/call", json!({ "name": "count", "arguments": input }));
        let answer = line.ask(&headers, &message);
        // An answer with events ends its connection.
        line = Line::to(&site);
        let message = answer.events().pop().unwrap_or_else(|| answer.json());
        let result = &message["result"];
        (result["content"][0]["text"].as_str().unwrap().to_owned(), std::mem::take(&mut *site.heard.lock().unwrap()))
    };
    let (text, heard) = count(json!({ "to": 2 }));
    assert_eq!(text, "Newer says 2");
    assert_eq!(heard, ["Newer from outside: Count to 2", "Newer is done: good"]);
    let (text, heard) = count(json!({ "to": 13 }));
    assert_eq!(text, "Nobody counts to 13 here.");
    assert_eq!(heard, ["Newer from outside: Count to 13", "Newer is done: Nobody counts to 13 here."]);
    assert_eq!(site.reached.load(Ordering::SeqCst), 2, "it was not even tried");
    let (text, heard) = count(json!({ "to": "far" }));
    assert_eq!((heard.len(), &heard[1]), (2, &format!("Newer is done: {text}")));
}

#[test]
fn hanging_up_ends_the_work() {
    let site = site();
    let (headers, message) =
        current("tools/call", json!({ "name": "count", "arguments": { "to": 1000, "pause": 20 } }));
    let mut line = Line::to(&site);
    line.write("POST", &format!("Authorization: Bearer secret\r\n{headers}"), &message.to_string());
    let wait = |what: &str, until: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !until() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait("it never began", &|| site.reached.load(Ordering::SeqCst) > 3);
    drop(line);
    std::thread::sleep(Duration::from_secs(1));
    let reached = site.reached.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    assert!(site.reached.load(Ordering::SeqCst) <= reached + 1, "it went on");
}

#[test]
fn a_closed_door_ends_every_connection() {
    let mut site = site();
    let mut line = Line::to(&site);
    assert_eq!(line.ask("", &request("ping", json!({}))).status, 200);
    assert_eq!(line.ask("", &request("ping", json!({}))).status, 200, "a connection is used more than once");
    drop(site.door.take());
    assert_eq!(line.0.read(&mut [0]).unwrap_or(0), 0);
    assert!(TcpStream::connect_timeout(&site.address, Duration::from_secs(1)).is_err(), "nobody is there any more");
}

#[test]
fn a_crowd_of_strangers_does_not_block_the_door() {
    let site = site();
    let mut agent = Line::to(&site);
    assert_eq!(agent.ask("", &request("ping", json!({}))).status, 200);
    let crowd: Vec<_> = (0..200).map(|_| TcpStream::connect(site.address).unwrap()).collect();
    assert_eq!(Line::to(&site).ask("", &request("ping", json!({}))).status, 200, "there is room for another");
    assert_eq!(agent.ask("", &request("ping", json!({}))).status, 200, "one that showed the token stays");
    drop(crowd);
}

#[test]
fn stdio_clients_share_workers_with_http_and_can_cancel_at_capacity() {
    let site = site();
    let stream = || {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let server = site.server.clone();
        std::thread::spawn(move || emupilot_mcp::transport::serve(&server, socket.try_clone().unwrap(), socket));
        BufReader::new(client)
    };
    let read = |client: &mut BufReader<TcpStream>| {
        let mut line = String::new();
        assert!(client.read_line(&mut line).unwrap() > 0);
        serde_json::from_str::<Value>(&line).unwrap()
    };
    let wait = |condition: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut first = stream();
    let mut second = stream();
    for client in [&mut first, &mut second] {
        for id in 0..8 {
            let mut slow = request("tools/call", json!({ "name": "count", "arguments": { "to": 1, "pause": 30000 } }));
            slow["id"] = id.into();
            writeln!(client.get_mut(), "{slow}").unwrap();
        }
        writeln!(client.get_mut(), "{}", json!({ "id": 8, "method": "ping" })).unwrap();
        let busy = read(client);
        assert_eq!(busy["id"], 8);
        assert_eq!(busy["error"]["code"], -32000);
    }
    wait(&|| site.heard.lock().unwrap().len() == 16);
    let mut http = Line::to(&site);
    let ping = request("ping", json!({}));
    assert_eq!(http.ask("", &ping).json()["error"]["code"], -32000);
    writeln!(first.get_mut(), "{}", json!({ "method": "notifications/cancelled", "params": { "requestId": 0 } }))
        .unwrap();
    let cancelled = read(&mut first);
    assert_eq!(cancelled["id"], 0);
    assert_eq!(cancelled["result"]["isError"], true);
    wait(&|| http_available(&site, &ping));
    drop(first);
    drop(second);
    wait(&|| !site.server.is_working());
    assert!(http.ask("", &ping).json()["result"].is_object());
}

fn http_available(site: &Site, ping: &Value) -> bool {
    Line::to(site).ask("", ping).json()["result"].is_object()
}

#[test]
fn a_partial_large_http_body_releases_its_reservation_on_disconnect() {
    let site = site();
    let mut first = Line::to(&site);
    let head = "POST /mcp HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Length: 100663296\r\n";
    write!(first.0.get_mut(), "{head}Expect: 100-continue\r\n\r\n").unwrap();
    let mut interim = String::new();
    first.0.read_line(&mut interim).unwrap();
    assert!(interim.contains("100 Continue"));
    let mut other = Line::to(&site);
    write!(other.0.get_mut(), "{head}\r\n").unwrap();
    assert_eq!(other.read().status, 503);
    drop(first);
    let start = Instant::now();
    loop {
        let mut retry = Line::to(&site);
        write!(retry.0.get_mut(), "{head}Expect: 100-continue\r\n\r\n").unwrap();
        let mut status = String::new();
        retry.0.read_line(&mut status).unwrap();
        if status.contains("100 Continue") {
            break;
        }
        assert!(status.contains("503") && start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut next = Line::to(&site);
    next.write("POST", "Authorization: Bearer secret\r\n", "not JSON");
    assert_eq!(next.read().json()["error"]["code"], -32700);
    let large = request("ping", json!({ "data": "x".repeat(100_000) }));
    assert!(next.ask("", &large).json()["result"].is_object());
}

#[test]
fn stream_capacity_is_reserved_before_spawn_and_reused_after_disconnect() {
    let site = site();
    let connect = || {
        let (input, writer) = std::io::pipe().unwrap();
        let (closed, notice) = std::sync::mpsc::channel();
        emupilot_mcp::transport::spawn(&site.server, input, std::io::sink(), move || {
            let _ = closed.send(());
        });
        (writer, notice)
    };
    let mut clients: Vec<_> = (0..16).map(|_| connect()).collect();
    let (_, excess) = connect();
    assert_eq!(excess.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
    let (writer, notice) = clients.pop().unwrap();
    drop(writer);
    notice.recv_timeout(Duration::from_secs(5)).unwrap();
    clients.push(connect());
    for (writer, notice) in clients {
        drop(writer);
        notice.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

#[test]
fn dropping_a_legacy_event_stream_cancels_only_its_own_request() {
    let site = site();
    let mut control = Line::to(&site);
    let hello = json!({ "protocolVersion": "2025-06-18", "clientInfo": { "name": "Older" } });
    let answer = control.ask("", &request("initialize", hello));
    let session =
        format!("Mcp-Session-Id: {}\r\nMCP-Protocol-Version: 2025-06-18\r\n", answer.header("Mcp-Session-Id").unwrap());
    let headers = format!("Authorization: Bearer secret\r\nAccept: text/event-stream\r\n{session}");
    let mut stream = Line::to(&site);
    let slow = request(
        "tools/call",
        json!({
            "name": "count", "arguments": { "to": 1000, "pause": 20 }, "_meta": { "progressToken": "first" }
        }),
    );
    stream.write("POST", &headers, &slow.to_string());
    let mut event = String::new();
    while !event.contains("notifications/progress") {
        assert!(stream.0.read_line(&mut event).unwrap() > 0);
    }
    let mut other = Line::to(&site);
    let mut second = request("tools/call", json!({ "name": "count", "arguments": { "to": 1, "pause": 1200 } }));
    second["id"] = 8.into();
    other.write("POST", &headers, &second.to_string());
    let start = Instant::now();
    while site.heard.lock().unwrap().len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(stream);
    assert_eq!(other.read().json()["result"]["content"][0]["text"], "Older says 1");
    while site.server.is_working() {
        assert!(start.elapsed() < Duration::from_secs(5), "the disconnected request kept its worker");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(site.heard.lock().unwrap().iter().any(|s| s == "Older is done: Cancelled."));
    assert!(control.ask(&session, &request("ping", json!({}))).json()["result"].is_object());
}

#[test]
fn image_batches_stop_at_capacity_and_the_next_call_can_capture() {
    let batch = tool("batch", "Batch", "Capture images.", Effect::Looks, |call, input: Count| {
        let bytes = vec![42; 768 * 1024];
        let mut reply = Reply::default();
        for _ in 0..input.to {
            reply = reply.and_image(call, "image/png", &bytes)?;
        }
        Ok(reply)
    });
    let server = Server::with(Bare::new(Arc::default()), Face { tools: vec![batch], ..Face::default() });
    let link = emupilot_mcp::Link::new(|_| {});
    let ask = |to: u32| {
        server
            .answer(
                &link,
                &json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":"batch","arguments":{"to":to}}}),
            )
            .unwrap()
    };
    let refused = ask(20);
    assert_eq!(refused["result"]["isError"], true);
    assert!(refused["result"]["content"][0]["text"].as_str().unwrap().contains("fewer screenshots"));
    let next = ask(1);
    assert_eq!(next["result"]["content"][0]["data"].as_str().unwrap().len(), 1 << 20);
}
