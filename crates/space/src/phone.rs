//! `on phone`: what the device can do besides running programs, for whoever types and for scripts.
//!
//! The app does all of it, and offers it to agents as tools of the Model Context Protocol. It also listens on a socket
//! among the spaces, which only it and its programs can reach. So this is a small client of that protocol, which makes
//! a request out of the words of a command line. Nothing here has to change when the app learns something new.

use std::{
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::PathBuf,
    thread,
};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::space::{DOOR, PHONE, Shelf};

const VERSION: &str = "2026-07-28";
/// What it calls itself. The app takes it for the hand of whoever holds the device, and asks them nothing.
pub const CLIENT: &str = "on phone";

/// Where the app listens.
pub fn socket(shelf: &Shelf) -> PathBuf {
    shelf.dir.join(".phone")
}

fn connect(shelf: &Shelf) -> Result<UnixStream> {
    let line = UnixStream::connect(socket(shelf));
    line.ok().context("EmuPilot does not answer. This only works while the app runs, so open it once.")
}

/// Does what the words say. Gives the result for the shell.
pub fn run(shelf: &Shelf, words: Vec<String>) -> Result<i32> {
    let mut words = words.into_iter();
    let Some(name) = words.next() else {
        print(&overview(&Line::to(shelf)?.tools()?));
        return Ok(0);
    };
    if name == "mcp" {
        return bridge(connect(shelf)?);
    }
    let mut line = Line::to(shelf)?;
    let tools = line.tools()?;
    let words: Vec<String> = words.collect();
    let wants_help = |word: &str| ["-h", "--help", "help"].contains(&word);
    if wants_help(&name) {
        match words.first() {
            Some(name) => print(&usage(find(&tools, name)?)),
            None => print(&overview(&tools)),
        }
        return Ok(0);
    }
    let tool = find(&tools, &name)?;
    let needs_words = tool["inputSchema"]["required"].as_array().is_some_and(|all| !all.is_empty());
    if words.is_empty() && needs_words || words.first().is_some_and(|word| words.len() == 1 && wants_help(word)) {
        print(&usage(tool));
        return Ok(0);
    }
    let input = arguments(&tool["inputSchema"], words, || {
        let mut text = String::new();
        io::stdin().read_to_string(&mut text).context("What was piped here is no text")?;
        Ok(text.strip_suffix('\n').map_or(text.clone(), str::to_owned))
    })?;
    Ok(show(&line.ask("tools/call", json!({ "name": tool["name"], "arguments": input }))?))
}

/// Lets an agent in a space talk to the app over standard input and output.
fn bridge(line: UnixStream) -> Result<i32> {
    let up = line.try_clone()?;
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut &up);
        up.shutdown(Shutdown::Write)
    });
    io::copy(&mut &line, &mut io::stdout().lock())?;
    Ok(0)
}

/// A connection to the app.
struct Line {
    to: UnixStream,
    from: BufReader<UnixStream>,
}

impl Line {
    fn to(shelf: &Shelf) -> Result<Self> {
        let to = connect(shelf)?;
        Ok(Self { from: BufReader::new(to.try_clone()?), to })
    }

    fn ask(&mut self, method: &str, mut params: Value) -> Result<Value> {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": VERSION,
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": CLIENT, "version": "1" },
        });
        let message = json!({ "jsonrpc": "2.0", "id": method, "method": method, "params": params });
        self.to.write_all(format!("{message}\n").as_bytes())?;
        loop {
            let mut text = String::new();
            if self.from.read_line(&mut text)? == 0 {
                bail!("EmuPilot was closed while it worked on this.");
            }
            let mut answer: Value = serde_json::from_str(&text).context("EmuPilot gave a strange answer")?;
            if let Some(why) = answer["error"]["message"].as_str() {
                bail!("{why}");
            }
            if answer["id"] == method {
                return Ok(answer["result"].take());
            }
        }
    }

    fn tools(&mut self) -> Result<Vec<Value>> {
        let mut answer = self.ask("tools/list", json!({}))?;
        match answer["tools"].take() {
            Value::Array(tools) => Ok(tools),
            _ => bail!("EmuPilot gave a strange answer"),
        }
    }
}

/// What a tool is called here. `phone_see` is only `see`, because the first half was said already.
fn short(tool: &Value) -> &str {
    let name = tool["name"].as_str().unwrap_or_default();
    name.strip_prefix(PHONE).and_then(|rest| rest.strip_prefix('_')).unwrap_or(name)
}

fn find<'a>(tools: &'a [Value], name: &str) -> Result<&'a Value> {
    let wanted = name.replace('-', "_");
    let exact = tools.iter().find(|tool| short(tool) == wanted);
    let found = exact.or_else(|| tools.iter().find(|tool| tool["name"] == wanted));
    found.with_context(|| format!("There is no '{name}'. '{DOOR} {PHONE}' shows what there is."))
}

fn overview(tools: &[Value]) -> String {
    let width = tools.iter().map(|tool| short(tool).len()).max().unwrap_or(0);
    let is_mine = |tool: &Value| tool["name"] != short(tool);
    let is_for_machines = |tool: &Value| {
        let name = short(tool);
        name.ends_with("_vm") || name.ends_with("_vms") || !tool["inputSchema"]["properties"]["vm"].is_null()
    };
    // Those of the device first, as nobody expects the others behind this name.
    let (mine, others): (Vec<_>, Vec<_>) = tools.iter().partition(|tool| is_mine(tool));
    let (machines, spaces): (Vec<_>, Vec<_>) = others.into_iter().partition(|tool| is_for_machines(tool));
    let list = |(about, tools): (&str, Vec<&Value>)| -> String {
        let line = |tool: &&Value| format!("  {:<width$}  {}\n", short(tool), tool["title"].as_str().unwrap_or_default());
        let lines: String = tools.iter().map(line).collect();
        if lines.is_empty() { lines } else { format!("{about}\n{lines}\n") }
    };
    let all = [("This device", mine), ("Spaces", spaces), ("Virtual machines", machines)].map(list).concat();
    format!(
        "{DOOR} {PHONE} WHAT [VALUE]... [NAME=VALUE]...\n\n{all}Agents\n  {:<width$}  Connect one, which speaks the \
         Model Context Protocol, with all of this\n\n'{DOOR} {PHONE} help WHAT' says more. A value of - is read from \
         standard input.",
        "mcp"
    )
}

/// The values a tool takes, in the order in which they can be given without names.
fn values(schema: &Value) -> impl Iterator<Item = (&String, &Value)> {
    schema["properties"].as_object().into_iter().flatten()
}

fn usage(tool: &Value) -> String {
    let schema = &tool["inputSchema"];
    let is_needed = |name: &str| schema["required"].as_array().is_some_and(|all| all.iter().any(|n| n == name));
    let mut text = format!("{DOOR} {PHONE} {}", short(tool));
    for (name, _) in values(schema) {
        text += &if is_needed(name) { format!(" {}", name.to_uppercase()) } else { format!(" [{name}=...]") };
    }
    text += &format!("\n\n{}\n", tool["description"].as_str().unwrap_or_default());
    let width = values(schema).map(|(name, _)| name.len()).max().unwrap_or(0);
    for (name, about) in values(schema) {
        let kind = match (about["enum"].as_array(), about["type"].as_str().unwrap_or("string")) {
            (Some(all), _) => all.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
            (_, "boolean") => "on or off".into(),
            (_, "integer" | "number") => "number".into(),
            (_, kind) => kind.into(),
        };
        text += &format!("\n  {name:<width$}  ({kind}) {}", about["description"].as_str().unwrap_or_default());
    }
    text
}

/// Makes the input of a tool out of words. Those without a name belong to the values that are left, in their order.
/// Names may look like options too: `--loud`, `--level=3`, `--level 3`.
fn arguments(schema: &Value, words: Vec<String>, input: impl Fn() -> Result<String>) -> Result<Map<String, Value>> {
    let mut given = Map::new();
    let mut loose = Vec::new();
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        let option = word.strip_prefix("--");
        let (name, text) = match option.unwrap_or(&word).split_once('=') {
            Some((name, text)) => (name, Some(text.to_owned())),
            None => (option.unwrap_or_default(), None),
        };
        let name = if option.is_some() { name.replace('-', "_") } else { name.to_owned() };
        let Some(about) = schema["properties"].get(&name) else {
            loose.push(word);
            continue;
        };
        let text = match text {
            Some(text) => text,
            None if about["type"] == "boolean" => "on".into(),
            None => words.next().with_context(|| format!("'{word}' needs a value behind it."))?,
        };
        given.insert(name.clone(), value(&name, about, &text, &input)?);
    }
    let mut loose = loose.into_iter().chain(words);
    for (name, about) in values(schema) {
        if !given.contains_key(name)
            && let Some(text) = loose.next()
        {
            given.insert(name.clone(), value(name, about, &text, &input)?);
        }
    }
    if let Some(word) = loose.next() {
        bail!("There is no place for '{word}'. A text with spaces needs quotes around it.");
    }
    Ok(given)
}

/// A word as the kind of value that is expected.
fn value(name: &str, about: &Value, text: &str, input: &impl Fn() -> Result<String>) -> Result<Value> {
    let wrong = |what: &str| format!("'{name}' is {what}, and '{text}' is not.");
    Ok(match about["type"].as_str().unwrap_or("string") {
        "integer" => json!(text.parse::<i64>().ok().with_context(|| wrong("a whole number"))?),
        "number" => json!(text.parse::<f64>().ok().with_context(|| wrong("a number"))?),
        "boolean" => match text.to_lowercase().as_str() {
            "on" | "yes" | "true" | "1" => true.into(),
            "off" | "no" | "false" | "0" => false.into(),
            _ => bail!(wrong("on or off")),
        },
        "array" if !text.starts_with('[') => {
            let items = text.split(',').filter(|item| !item.is_empty());
            items.map(|item| value(name, &about["items"], item, input)).collect::<Result<_>>()?
        }
        "array" | "object" => serde_json::from_str(text).ok().with_context(|| wrong("JSON"))?,
        _ if text == "-" => input()?.into(),
        _ => text.into(),
    })
}

/// Nobody may be left to read this, for example behind `| head`.
fn print(text: &str) {
    let _ = writeln!(io::stdout(), "{text}");
}

/// Shows what came of it, so that it fits into a pipe: values as text or JSON, pictures as files.
fn show(result: &Value) -> i32 {
    let failed = result["isError"] == true;
    let parts = result["content"].as_array().map(Vec::as_slice).unwrap_or_default();
    let has_picture = parts.iter().any(|part| part["data"].is_string());
    for part in parts {
        if let Some(text) = part["text"].as_str() {
            let value = serde_json::from_str(text).ok().filter(|v: &Value| v.is_object() || v.is_array());
            let text = value.and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| text.to_owned());
            if failed || has_picture { eprintln!("{text}") } else { print(&text) }
        } else if let Some(data) = part["data"].as_str() {
            let mut out = io::stdout();
            if out.is_terminal() {
                eprintln!("This is a picture. Send it to a file: {DOOR} {PHONE} ... > picture.png");
            } else {
                let _ = out.write_all(&decode(data)).and_then(|()| out.flush());
            }
        }
    }
    i32::from(failed)
}

/// Base64, which the protocol wraps pictures in.
fn decode(text: &str) -> Vec<u8> {
    let digit = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let digits: Vec<u8> = text.bytes().filter_map(digit).collect();
    let bytes = |group: &[u8]| {
        let all = group.iter().chain(&[0; 4]).take(4).fold(0u32, |all, d| all << 6 | u32::from(*d));
        all.to_be_bytes()[1..group.len().max(1)].to_vec()
    };
    digits.chunks(4).flat_map(bytes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> Value {
        json!({
            "name": "phone_notify",
            "description": "Shows a notification. It stays there.\nMore about it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "What stands on top." },
                    "text": { "type": "string", "description": "The rest." },
                    "loud": { "type": "boolean", "description": "With a sound." },
                    "level": { "type": "integer", "description": "How important." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Any." },
                },
                "required": ["title"],
            },
        })
    }

    fn words(line: &str) -> Vec<String> {
        line.split('|').map(str::to_owned).collect()
    }

    fn made(line: &str) -> Result<Value> {
        let input = || Ok("from a pipe".to_owned());
        arguments(&tool()["inputSchema"], words(line), input).map(Value::Object)
    }

    #[test]
    fn words_become_what_a_tool_expects() {
        let expected = json!({ "title": "a b", "text": "x=y", "loud": true, "level": 3 });
        assert_eq!(made("a b|x=y|on|3").unwrap(), expected);
        assert_eq!(made("level=3|loud=yes|a b|x=y").unwrap(), json!({"level": 3, "loud": true, "title": "a b", "text": "x=y"}));
        assert_eq!(made("a|tags=1,b").unwrap()["tags"], json!(["1", "b"]));
        assert_eq!(made(r#"a|tags=["1,2"]"#).unwrap()["tags"], json!(["1,2"]));
        assert_eq!(made("-|--|level=1").unwrap(), json!({ "title": "from a pipe", "text": "level=1" }));
        assert_eq!(made("--level|3|--loud|a b|--text=x=y").unwrap(), expected);
        assert_eq!(made("--other|--|--loud").unwrap(), json!({ "title": "--other", "text": "--loud" }));
        let why = |line| format!("{:#}", made(line).unwrap_err());
        assert_eq!(why("a|b|maybe"), "'loud' is on or off, and 'maybe' is not.");
        assert!(why("a|b|on|1|c|d").contains("no place for 'd'"));
        assert_eq!(why("a|--level"), "'--level' needs a value behind it.");
    }

    #[test]
    fn tools_are_found_by_what_people_type() {
        let named = |name: &str, title: &str| {
            let mut tool = tool();
            (tool["name"], tool["title"]) = (name.into(), title.into());
            tool
        };
        let tools = [
            named("create_vm", "Make a machine"),
            named("list_spaces", "List the spaces"),
            named("phone_notify", "Notify"),
        ];
        for name in ["notify", "phone_notify", "phone-notify"] {
            assert_eq!(find(&tools, name).unwrap()["name"], "phone_notify");
        }
        assert_eq!(find(&tools, "list-spaces").unwrap()["name"], "list_spaces");
        assert!(find(&tools, "dance").is_err());
        let text = overview(&tools);
        let lists = "This device\n  notify       Notify\n\nSpaces\n  list_spaces  List the spaces\n\n\
                     Virtual machines\n  create_vm    Make a machine\n\nAgents\n";
        assert!(text.contains(lists), "{text}");
        let text = usage(&tools[2]);
        assert!(text.starts_with("on phone notify TITLE [text=...] [loud=...]"), "{text}");
        assert!(text.contains("\n  level  (number) How important."), "{text}");
    }

    #[test]
    fn pictures_come_out_as_they_went_in() {
        let cases: [(&str, &[u8]); 5] = [("", b""), ("TQ==", b"M"), ("TWE=", b"Ma"), ("TWFu", b"Man"), ("AP/+/w==", b"\0\xff\xfe\xff")];
        for (text, bytes) in cases {
            assert_eq!(decode(text), bytes, "{text}");
        }
    }
}
