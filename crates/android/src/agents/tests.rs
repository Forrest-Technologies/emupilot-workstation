//! The whole way of an agent, from the socket or the network to a program and back. The device itself is the space.

use super::*;
use crate::{
    host::tests::{has_qemu, home},
    model::Library,
    watch::{Answer, Care, Outcome, Question},
};
use emupilot_mcp::{Effect, Reply, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::net::UnixStream,
    process::{Command, Output},
};

/// The helper, if it was built together with this.
fn helper() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?;
    let helper = own.ancestors().skip(1).map(|folder| folder.join("emupilot-space")).find(|helper| helper.is_file());
    if helper.is_none() {
        eprintln!("Without the helper there is nothing to test. cargo test --workspace builds it.");
    }
    helper
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Tap {
    /// Where, from the left.
    x: u32,
    /// Where, from above.
    y: u32,
}

struct Site {
    agents: Agents,
    shelf: Shelf,
    helper: PathBuf,
    shown: Arc<Mutex<Vec<String>>>,
    line: BufReader<UnixStream>,
    count: u64,
    is_borrowed: bool,
}

impl Site {
    fn new(care: Care) -> Option<Self> {
        let shelf = Shelf::new(std::env::temp_dir().join(format!("ep-{}", uuid::Uuid::new_v4().simple())));
        Self::at(shelf, care, false)
    }

    /// Spaces that were there before stay there when they are `borrowed`.
    fn at(shelf: Shelf, care: Care, is_borrowed: bool) -> Option<Self> {
        let helper = helper()?;
        let shown = Arc::new(Mutex::new(Vec::new()));
        let seen = shown.clone();
        let house = House {
            shelf: shelf.clone(),
            helper: helper.clone(),
            shells: Box::leak(Box::default()),
            watch: Watch::new(care, None),
            home: home(&shelf.dir.join("m")),
            show: Box::new(move |shown| {
                lock(&seen).push(match shown {
                    Shown::Window(space, _) => format!("window of {space}"),
                    Shown::Display(desktop) => format!("{} on {}", desktop.name, desktop.number),
                    Shown::Made(space) => format!("made {space}"),
                    Shown::Gone(space) => format!("gone {space}"),
                });
                true
            }),
        };
        let tap = tool("phone_tap", "Tap", "Taps. Or not.", Effect::Changes, |call, Tap { x, y }| {
            Reply::text(format!("tapped {x} {y}")).and_image(call, "image/png", b"\x89PNG\0\xff")
        });
        let agents = Agents::new(house, vec![tap]);
        agents.listen().unwrap();
        let line = BufReader::new(UnixStream::connect(socket(&shelf)).unwrap());
        Some(Self { agents, shelf, helper, shown, line, count: 0, is_borrowed })
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.count += 1;
        let message = json!({ "jsonrpc": "2.0", "id": self.count, "method": method, "params": params });
        self.line.get_mut().write_all(format!("{message}\n").as_bytes()).unwrap();
        let mut text = String::new();
        self.line.read_line(&mut text).unwrap();
        let answer: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(answer["id"], self.count, "{answer}");
        answer["result"].clone()
    }

    /// The text of an answer, and whether it is good news.
    fn try_tool(&mut self, name: &str, input: Value) -> (String, bool) {
        let result = self.ask("tools/call", json!({ "name": name, "arguments": input }));
        (result["content"][0]["text"].as_str().unwrap_or_default().to_owned(), result["isError"] == false)
    }

    fn tool(&mut self, name: &str, input: Value) -> String {
        let (text, good) = self.try_tool(name, input.clone());
        assert!(good, "{name} {input}: {text}");
        text
    }

    fn watch(&self) -> &Watch {
        &self.agents.house.watch
    }

    /// Uses a tool while somebody answers what is asked meanwhile.
    fn asked(&mut self, name: &str, input: Value, answer: Answer) -> (Question, String, bool) {
        let watch = self.agents.house.watch.clone();
        let person = thread::spawn(move || {
            let question = (0..500).find_map(|_| {
                thread::sleep(Duration::from_millis(20));
                watch.question()
            });
            let question = question.expect("nobody was asked");
            assert!(watch.answer(question.id, answer));
            question
        });
        let (text, good) = self.try_tool(name, input);
        (person.join().unwrap(), text, good)
    }

    fn on(&self, words: &[&str], input: &str) -> Output {
        let mut command = Command::new(&self.helper);
        command.arg("--shelf").arg(&self.shelf.dir).args(words);
        let mut child = emupilot_space::pty::pipes(&mut command).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.agents.house.home.power_off_all();
        lock(self.agents.house.shells).stop(None);
        if !self.is_borrowed {
            let _ = fs::remove_dir_all(&self.shelf.dir);
        }
    }
}

/// The number in `... as job 3. Follow it with space_job`.
fn job(text: &str) -> u32 {
    let number = text.split("as job ").nth(1).unwrap_or_else(|| panic!("no job in {text}"));
    number.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

#[test]
fn agents_run_programs_and_use_files() {
    let Some(mut site) = Site::new(Care::Free) else { return };
    let tools = site.ask("tools/list", json!({}));
    let names: Vec<&str> = tools["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names[..2], ["phone_tap", "list_spaces"]);
    assert!(names.contains(&"create_vm") && names.contains(&"explore"), "{names:?}");

    let run = |command: &str| json!({ "space": "android", "command": command });
    let text = site.tool("run_in_space", run("echo one; echo two >&2; exit 3"));
    assert!(text.starts_with("one\ntwo\n[exit code 3 after 0."), "{text}");
    let text = site
        .tool("run_in_space", json!({ "space": "android", "command": "cat; pwd", "folder": "/usr", "input": "abc" }));
    assert!(text.starts_with("abc/usr\n[exit"), "{text}");
    let (why, good) = site.try_tool("run_in_space", json!({ "space": "nowhere", "command": "true" }));
    assert!(!good && why.contains("no space 'nowhere'"), "{why}");

    // One that takes longer, and one that asks something.
    let text = site.tool("run_in_space", json!({ "space": "android", "command": "sleep 60", "wait_seconds": 0 }));
    let id = job(&text);
    let text = site.tool(
        "run_in_space",
        json!({ "space": "android", "command": "read a; echo got $a; read b", "background": true }),
    );
    let asks = job(&text);
    let text = site.tool("space_job", json!({ "job": asks, "input": "it\n", "wait_seconds": 5, "until": "got it" }));
    assert!(text.starts_with("got it\n[still running"), "{text}");
    let list: Value = serde_json::from_str(&site.tool("space_job", json!({}))).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2, "{list}");
    assert_eq!((&list[0]["command"], &list[0]["state"]), (&json!("sleep 60"), &json!("running")));
    assert_eq!(site.tool("space_job", json!({ "job": id, "stop": true })), "[stopped]");
    let text = site.tool("space_job", json!({ "job": asks, "end_input": true, "wait_seconds": 5 }));
    assert!(text.starts_with("[exit code 1 after"), "{text}");
    lock(site.agents.house.shells).tidy();
    assert_eq!(site.tool("space_job", json!({})), "[]");

    // A terminal, which the user sees as well.
    let command = "stty -echo; printf 'Name? '; read name; echo Hello $name; sleep 60";
    let text = site
        .tool("run_in_space", json!({ "space": "android", "command": command, "terminal": true, "wait_seconds": 1 }));
    assert!(text.starts_with("Name?\n[running in a terminal"), "{text}");
    assert_eq!(*lock(&site.shown), ["window of android"]);
    let id = job(&text);
    let text = site.tool("space_job", json!({ "job": id, "input": "you\n" }));
    assert!(text.contains("Hello you\n["), "{text}");
    site.tool("space_job", json!({ "job": id, "stop": true }));

    let path = site.shelf.dir.join("a folder/b.txt");
    let path = path.to_str().unwrap();
    let file = |more: Value| {
        let mut input = json!({ "space": "android", "path": path });
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        input
    };
    assert!(site.tool("write_space_file", file(json!({ "text": "1\n2\n3\n" }))).starts_with("6 bytes"));
    site.tool("write_space_file", file(json!({ "text": "4\n", "append": true, "executable": true })));
    site.tool("write_space_file", file(json!({ "replace": "2\n", "text": "two\n" })));
    assert_eq!(site.tool("read_space_file", file(json!({}))), "1\ntwo\n3\n4");
    assert_eq!(
        site.tool("read_space_file", file(json!({ "from_line": 2, "lines": 2 }))),
        "two\n3\n[lines 2 to 3 of 4]"
    );
    assert_eq!(site.tool("read_space_file", file(json!({ "from_line": 9 }))), "[There are only 4 lines.]");
    let (why, good) = site.try_tool("write_space_file", file(json!({ "replace": "x", "text": "y" })));
    assert!(!good && why.contains("there 0 times"), "{why}");
    site.tool("write_space_file", file(json!({ "base64": "AP8=" })));
    assert!(site.tool("read_space_file", file(json!({}))).contains("begins with 00 ff."));
    let (why, good) = site.try_tool("read_space_file", json!({ "space": "android", "path": "/usr" }));
    assert!(!good && why == "/usr is a folder.", "{why}");
}

#[test]
fn the_user_decides_what_agents_do() {
    let Some(mut site) = Site::new(Care::Ask) else { return };
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "Helper" } });
    site.ask("initialize", hello);
    let run = |command: &str| json!({ "space": "android", "command": command });

    // Looking needs no answer. Everything else does, with all that is known about it.
    site.tool("list_spaces", json!({}));
    let (question, text, good) = site.asked("run_in_space", run("echo one"), Answer::Once);
    assert!(good && text.starts_with("one\n"), "{text}");
    assert_eq!((&question.who.name[..], question.who.outside, question.who.by_hand), ("Helper", false, false));
    assert_eq!(question.wish.label, "Run a command in a space (android)");
    assert!(question.wish.detail.starts_with("echo one"), "{}", question.wish.detail);
    let (_, why, good) = site.asked("run_in_space", run("echo two"), Answer::No);
    assert!(!good && why.contains("does not allow this"), "{why}");

    // One answer is enough for all of a kind, but not for what cannot be undone.
    site.watch().set_care(Care::Ask);
    site.asked("run_in_space", run("true"), Answer::Kind);
    assert!(site.tool("run_in_space", run("echo three")).starts_with("three\n"));
    let (question, _, good) = site.asked("delete_space", json!({ "space": "gone" }), Answer::Once);
    assert!(!good && question.wish.stakes == Stakes::Final);

    // With everything taken back, nothing changes, whoever asks. Looking still works.
    site.watch().take(true);
    let (why, good) = site.try_tool("run_in_space", run("echo four"));
    assert!(!good && why.contains("taken control"), "{why}");
    let out = site.on(&["phone", "tap", "1", "2"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("taken control"));
    site.tool("list_spaces", json!({}));
    site.watch().take(false);
    assert!(site.tool("run_in_space", run("echo five")).starts_with("five\n"));

    // Nobody presses the buttons of a question for the user.
    site.watch().begins(
        u64::MAX,
        Who { name: "Other".into(), outside: true, by_hand: false },
        "",
        &json!({}),
        Default::default(),
    );
    let wish = Wish { kind: "x".into(), label: "X".into(), detail: String::new(), stakes: Stakes::Acts };
    assert!(site.watch().decide(u64::MAX, &wish).is_none());
    site.watch().begins(
        u64::MAX - 1,
        Who { name: "Helper".into(), outside: false, by_hand: false },
        "",
        &json!({}),
        Default::default(),
    );
    let tap = Wish { kind: "phone_tap".into(), ..wish };
    assert!(site.watch().decide(u64::MAX - 1, &tap).is_none());
    let mine = site.watch().questions().into_iter().find(|q| q.wish == tap).unwrap();
    site.watch().answer(mine.id, Answer::Kind);
    let (why, good) = site.try_tool("phone_tap", json!({ "x": 1, "y": 2 }));
    assert!(!good && why.contains("has a question on the screen"), "{why}");
    let theirs = site.watch().question().unwrap();
    site.watch().answer(theirs.id, Answer::No);
    assert_eq!(site.tool("phone_tap", json!({ "x": 1, "y": 2 })), "tapped 1 2");

    let steps = site.watch().steps();
    let five = steps.iter().find(|step| step.brief == "echo five").unwrap();
    assert_eq!(
        (&five.outcome, &five.place[..], &five.title[..]),
        (&Outcome::Done, "android", "Run a command in a space")
    );
    let two = steps.iter().find(|step| step.brief == "echo two").unwrap();
    assert_eq!(two.outcome, Outcome::Refused);
}

#[test]
fn programs_in_spaces_use_the_device() {
    // Whoever types `on phone` knows what they do, so nobody is asked.
    let Some(site) = Site::new(Care::Ask) else { return };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let out = site.on(&["phone"], "");
    let list = text(&out.stdout);
    let is_listed = |words: [&str; 2]| list.lines().any(|line| line.split_whitespace().take(2).eq(words));
    assert!(
        is_listed(["tap", "Tap"]) && is_listed(["run_in_space", "Run"]) && is_listed(["create_vm", "Create"]),
        "{list}"
    );
    // Pictures are what a pipe gets, and the words go where somebody sees them.
    for words in [&["phone", "tap", "3", "4"][..], &["run", "phone", "tap", "y=4", "3"]] {
        let out = site.on(words, "");
        assert_eq!((&out.stdout[..], text(&out.stderr).trim_end()), (&b"\x89PNG\0\xff"[..], "tapped 3 4"), "{words:?}");
    }
    let out = site.on(&["phone", "run-in-space", "android", "wc -c", "input=-"], "12345");
    assert!(text(&out.stdout).starts_with("5\n[exit code 0"), "{}", text(&out.stdout));
    let out = site.on(&["phone", "tap", "3"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("missing field `y`"), "{}", text(&out.stderr));
    assert_eq!(site.on(&["phone", "dance"], "").status.code(), Some(125));

    // From a program that is followed, through the word that leads there.
    let out = site.on(&["run", "android", "sh", "-c", "on phone tap 1 2 2>&1 >/dev/null; on phone nothing"], "");
    assert_eq!(text(&out.stdout), "tapped 1 2\n");
    assert!(text(&out.stderr).contains("There is no 'nothing'"), "{}", text(&out.stderr));

    let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
    let out = site.on(&["phone", "mcp"], &format!("{hello}\n"));
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["result"]["serverInfo"]["name"], "emupilot-android");
}

#[test]
fn agents_from_elsewhere_need_the_token() {
    let Some(site) = Site::new(Care::Free) else { return };
    assert!(!site.agents.is_open() && site.agents.env().is_empty());
    let url = site.agents.open(false, 0, "secret").unwrap();
    let address = url.strip_prefix("http://").unwrap().strip_suffix("/mcp").unwrap().to_owned();
    let port = address.rsplit_once(':').unwrap().1.parse().unwrap();
    assert_eq!(site.agents.env(), [format!("EMUPILOT_MCP_URL={url}"), "EMUPILOT_MCP_TOKEN=secret".into()]);
    let ask = |token: &str| {
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_in_space","arguments":{"space":"android","command":"echo $((6*7))"}}}"#;
        let mut line = TcpStream::connect(&address).unwrap();
        let head = format!(
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        line.write_all((head + body).as_bytes()).unwrap();
        let mut answer = String::new();
        line.read_to_string(&mut answer).unwrap();
        answer
    };
    let answer = ask("secret");
    assert!(answer.starts_with("HTTP/1.1 200") && answer.contains("42\\n[exit code 0"), "{answer}");
    assert!(ask("guess").starts_with("HTTP/1.1 401"));
    // Whoever comes that way is asked, even if they call themselves what a program in a space is called.
    let caller = |outside| Caller { name: CLIENT.into(), connection: 1, outside, step: 1 };
    assert!(is_by_hand(&caller(false)) && !is_by_hand(&caller(true)));
    // The next one is found at the same place.
    assert_eq!(site.agents.open(false, port, "other").unwrap(), url);
    assert!(ask("secret").starts_with("HTTP/1.1 401") && ask("other").starts_with("HTTP/1.1 200"));
    // Agents would tell the token to whoever has the port, so it does not quietly go somewhere else.
    let stranger = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let error = site.agents.open(false, stranger.local_addr().unwrap().port(), "other").unwrap_err().to_string();
    assert!(error.contains("a new token") && !site.agents.is_open(), "{error}");
    // Another test may start a program at this moment, which has everything open for an instant.
    assert!((0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        TcpStream::connect(&address).is_err()
    }));
}

#[test]
fn schemas_are_ones_every_program_understands() {
    let Some(site) = Site::new(Care::Free) else { return };
    let tools = [spaces::tools(&site.agents.house), desktops::tools(&site.agents.house)];
    let faults: Vec<String> = tools.iter().flatten().flat_map(Tool::faults).collect();
    assert!(faults.is_empty(), "{faults:#?}");
}

#[test]
fn agents_use_programs_with_windows() {
    // Without spaces there is not much to say.
    let Some(mut site) = Site::new(Care::Ask) else { return };
    assert_eq!(site.tool("space_desktop", json!({})), "[]");
    for (tool, input, problem) in [
        ("space_desktop", json!({ "action": "programs" }), "`space` is missing"),
        ("space_desktop", json!({ "action": "programs", "space": "none" }), "no space 'none'"),
        ("space_screen", json!({ "space": "none" }), "no space 'none'"),
    ] {
        let (why, good) = site.try_tool(tool, input);
        assert!(!good && why.contains(problem), "{why}");
    }
    drop(site);

    let (Some(shelf), Ok(space)) =
        (std::env::var_os("EMUPILOT_DESKTOP_SHELF"), std::env::var("EMUPILOT_DESKTOP_SPACE"))
    else {
        return eprintln!("EMUPILOT_DESKTOP_SHELF and EMUPILOT_DESKTOP_SPACE say where to test the rest.");
    };
    let mut site = Site::at(Shelf::new(shelf), Care::Ask, true).unwrap();
    let typed = site.shelf.root(&space).join("tmp/typed");
    let _ = fs::remove_file(&typed);
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "Helper" } });
    site.ask("initialize", hello);
    let desk = |action: &str, more: Value| {
        let mut input = json!({ "action": action, "space": space });
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        input
    };
    let (why, good) = site.try_tool("space_screen", json!({ "space": space }));
    assert!(!good && why.contains("Nothing with windows is open"), "{why}");
    let open = desk("open", json!({ "desktop": "small", "size": [1005, 700] }));
    let (question, text, good) = site.asked("space_desktop", open, Answer::Kind);
    assert!(good && text.starts_with("Display "), "{text}");
    assert_eq!(question.wish.label, format!("Arrange programs with windows ({space})"));
    assert!(lock(&site.shown)[0].starts_with(&format!("{space} desktop on ")));

    let run = "xterm -T Writer -e sh -c 'cat > /tmp/typed'";
    let text = site.tool("space_desktop", desk("start", json!({ "program": run })));
    assert!(text.contains("\"Writer\" of XTerm {active}"), "{text}");
    let text = site.tool("space_desktop", desk("start", json!({ "program": "xterm -T Other -e cat" })));
    assert!(text.contains("\"Other\"") && text.contains("\"Writer\""), "{text}");
    let (why, good) = site.try_tool("space_desktop", desk("start", json!({ "program": "echo no; exit 3" })));
    assert!(!good && why.ends_with("ended without a window.\nno"), "{why}");
    let list: Value = serde_json::from_str(&site.tool("space_desktop", json!({}))).unwrap();
    assert_eq!((&list[0]["size"], list[0]["windows"].as_array().unwrap().len()), (&json!([1000, 696]), 2), "{list}");
    let text = site.tool("space_desktop", desk("activate", json!({ "window": "writer" })));
    assert!(text.contains("Writer\\\" of XTerm {active}"), "{text}");

    // Looking needs no answer, and using it does.
    let picture = site.ask("tools/call", json!({ "name": "space_screen", "arguments": { "space": space } }));
    let parts = picture["content"].as_array().unwrap();
    let text = parts[0]["text"].as_str().unwrap();
    assert!(text.starts_with("1000 x 696 pixels. Active window: \"Writer\""), "{text}");
    if let Some(folder) = std::env::var_os("EMUPILOT_ANDROID_PICTURES") {
        let png = emupilot_core::base64::decode(parts[1]["data"].as_str().unwrap()).unwrap();
        fs::write(Path::new(&folder).join("agent.png"), png).unwrap();
    }
    let actions = json!([
        { "action": "type", "text": "Größe: 5 € {ok}\n" },
        { "action": "key", "text": "a b enter" },
        { "action": "key", "text": "ctrl+d" },
    ]);
    let input = json!({ "space": space, "actions": actions, "screenshot": false });
    let (question, text, good) = site.asked("space_screen", input, Answer::Kind);
    assert!(good && text == "Done.", "{text}");
    assert_eq!(question.wish.label, format!("See and use a desktop in a space ({space})"));
    let since = std::time::Instant::now();
    while fs::read_to_string(&typed).unwrap_or_default() != "Größe: 5 € {ok}\nab\n" {
        assert!(since.elapsed() < Duration::from_secs(5), "{:?}", fs::read_to_string(&typed));
        thread::sleep(Duration::from_millis(20));
    }
    let input = json!({ "space": space, "action": "left_click", "coordinate": [500, 300], "screenshot": false });
    assert_eq!(site.tool("space_screen", input), "Done.");
    let (why, good) = site.try_tool(
        "space_screen",
        json!({ "space": space, "action": "left_click", "coordinate": [5000, 1], "screenshot": false }),
    );
    assert!(!good && why.contains("outside of the picture"), "{why}");
    // Whoever takes control stops an agent in the middle of it.
    let watch = site.agents.house.watch.clone();
    let person = thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        watch.take(true);
    });
    let steps = json!([{ "action": "wait", "seconds": 1 }, { "action": "type", "text": "too late" }]);
    let (why, good) = site.try_tool("space_screen", json!({ "space": space, "actions": steps, "screenshot": false }));
    person.join().unwrap();
    assert!(!good && why.contains("Action 2 of 2 (type) failed") && why.contains("taken control"), "{why}");
    site.watch().take(false);

    let text = site.tool("space_desktop", desk("close", json!({ "window": "Other" })));
    assert!(!text.contains("Other"), "{text}");
    site.tool("space_desktop", desk("shut_down", json!({})));
    assert_eq!(site.tool("space_desktop", json!({})), "[]");

    // A single program gets a display of its own, and is gone with its window.
    let text = site.tool("space_desktop", desk("start", json!({ "program": "xterm -T Alone -e cat" })));
    assert!(text.contains("\"Alone\" of XTerm {active} 0,0 1280x800"), "{text}");
    site.tool("space_desktop", desk("close", json!({ "window": "alone" })));
    let since = std::time::Instant::now();
    while site.tool("space_desktop", json!({})) != "[]" {
        assert!(since.elapsed() < Duration::from_secs(20), "it is still there");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn agents_make_and_use_machines() {
    if !has_qemu() {
        return;
    }
    let Some(mut site) = Site::new(Care::Ask) else { return };
    let home = site.agents.house.home.clone();
    let mut library = Library { dir: home.dir.clone(), ..Library::default() };
    let list = |site: &mut Site| serde_json::from_str::<Value>(&site.tool("list_vms", json!({}))).unwrap();
    assert_eq!(list(&mut site)["virtual_machines"], json!([]));

    // Whoever decides sees what it is about, but no password.
    let mut input = json!({
        "name": "Lab", "guest": "linux-arm64", "memory_mb": 256, "disk_gb": 1, "iso": "/shared/none.iso", "start": false,
        "user": { "name": "me", "password": "sesame" },
    });
    let (question, why, good) = site.asked("create_vm", input.clone(), Answer::Kind);
    assert!(!good && why.contains("none.iso' does not exist"), "{why}");
    assert_eq!(question.wish.label, "Make a machine");
    assert!(question.wish.detail.contains("guest: linux-arm64") && !question.wish.detail.contains("sesame"));

    // An image in a space or in the folder that all of them see is one on this computer. Files of the app are not.
    let shared = site.shelf.shared();
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("none.iso"), vec![0; 65536]).unwrap();
    input.as_object_mut().unwrap().remove("user");
    for (iso, problem) in [
        ("adb:/data/x.iso", "cannot read files of adb"),
        ("nowhere:/x.iso", "no space 'nowhere'"),
        ("/shared/../x.iso", "does not exist"),
        (site.shelf.dir.join(".device.json").to_str().unwrap(), "does not exist"),
    ] {
        input["iso"] = iso.into();
        let (why, good) = site.try_tool("create_vm", input.clone());
        assert!(!good && why.contains(problem), "{iso}: {why}");
    }
    input["iso"] = "/shared/none.iso".into();
    site.tool("create_vm", input);
    let all = list(&mut site);
    assert_eq!(all["virtual_machines"][0]["name"], "Lab", "{all}");

    // The app shows it as one of its own.
    assert!(home.settle(&mut library) && library.failure.is_empty());
    let id = library.machines[0].id;
    assert_eq!((&library.machines[0].name[..], library.machines[0].gib, library.machines[0].ram), ("Lab", 1, 256));

    let (question, text, good) = site.asked("set_power", json!({ "vm": "Lab", "action": "start" }), Answer::Kind);
    assert!(good && question.wish.label == "Use the machine 'Lab'", "{text}");
    let detail = &question.wish.detail;
    assert!(detail.starts_with("Controlling its power") && detail.contains("action: start"), "{detail}");
    assert_eq!(home.attached()[0].0, id);
    let seen = site.ask("tools/call", json!({ "name": "computer", "arguments": { "action": "screenshot" } }));
    assert!(seen["content"].as_array().unwrap().iter().any(|part| part["type"] == "image"), "{seen}");
    site.tool("snapshots", json!({ "action": "take", "name": "Fresh" }));
    // Somebody takes the device back, and nothing changes any more. Looking still works.
    site.watch().take(true);
    let (why, good) = site.try_tool("set_power", json!({ "vm": "Lab", "action": "power_off" }));
    assert!(!good && why.contains("taken control"), "{why}");
    list(&mut site);
    site.watch().take(false);
    site.tool("set_power", json!({ "vm": "Lab", "action": "power_off" }));
    // The app hears of that a moment later.
    let since = std::time::Instant::now();
    while !home.attached().is_empty() {
        assert!(since.elapsed() < Duration::from_secs(5), "the app still shows it");
        thread::sleep(Duration::from_millis(10));
    }
    site.tool("snapshots", json!({ "action": "revert", "snapshot": "Fresh" }));
    assert_eq!(home.attached().len(), 1, "the snapshot has its memory");
    site.tool("set_power", json!({ "vm": "Lab", "action": "power_off" }));

    let (question, text, good) = site.asked("delete_vm", json!({ "vm": "Lab" }), Answer::Once);
    assert!(good && question.wish.stakes == Stakes::Final, "{text}");
    assert!(home.settle(&mut library) && library.machines.is_empty());
}
