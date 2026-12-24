//! How an AI agent is connected with this application.

use std::path::Path;

use emupilot_winkit::clipboard::{self, Content};
use serde_json::json;
use windows::Win32::Foundation::HWND;

use crate::form::{Dlg, Event, Form, Id, OK, run};
use crate::win::show_error;

const PROGRAM: Id = 10;
const WHAT_TO_DO: Id = 11;
const TEXT: Id = 12;
const COPY: Id = 13;

/// How others refer to this application.
const NAME: &str = "emupilot-workstation";

struct Program {
    name: &'static str,
    what_to_do: &'static str,
    text: fn(exe: &str) -> String,
}

const PROGRAMS: [Program; 4] = [
    Program {
        name: "Claude Code",
        what_to_do: "Run this in a terminal. The virtual machines are then available in all of your projects.",
        // Not separated with "--", which PowerShell would keep for itself.
        text: |exe| format!("claude mcp add --scope user {NAME} \"{exe}\" mcp"),
    },
    Program {
        name: "Claude Desktop, Cursor and most others",
        what_to_do: "Add this to the program's MCP configuration (claude_desktop_config.json, .cursor\\mcp.json, ...), \
                     then restart it. If there are servers in it already, only add the part inside \"mcpServers\".",
        text: |exe| pretty(&json!({ "mcpServers": { NAME: { "command": exe, "args": ["mcp"] } } })),
    },
    Program {
        name: "Codex",
        what_to_do: "Add this to config.toml in the folder .codex of your user folder.",
        // The time is for what takes long, such as waiting for a system to start.
        text: |exe| format!("[mcp_servers.{NAME}]\ncommand = '{exe}'\nargs = [\"mcp\"]\ntool_timeout_sec = 600"),
    },
    Program {
        name: "Visual Studio Code",
        what_to_do: "Choose \"MCP: Open User Configuration\" from the command palette and add this. If there are servers \
                     in it already, only add the part inside \"servers\".",
        text: |exe| pretty(&json!({ "servers": { NAME: { "type": "stdio", "command": exe, "args": ["mcp"] } } })),
    },
];

fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn this_program() -> String {
    std::env::current_exe().as_deref().unwrap_or(Path::new("emupilot-workstation.exe")).to_string_lossy().into_owned()
}

pub fn connect(owner: HWND) {
    let mut form = Form::new("Connect an AI Agent", 330, 224);
    form.label(
        "Agents that speak the Model Context Protocol (MCP) can create virtual machines, look at their screens, use \
         them like you do, run programs in them and study how they work. You are asked before one does so for the \
         first time. EmuPilot Workstation starts by itself when an agent needs it.",
        8,
        8,
        314,
        36,
    )
    .label("&Program:", 8, 51, 40, 9)
    .combo(PROGRAM, 50, 49, 180)
    .text(WHAT_TO_DO, "", 8, 70, 314, 28)
    .read_only_memo(TEXT, 8, 100, 314, 94)
    .button(COPY, "&Copy", 8, 204, 60)
    .button(OK, "Close", 272, 204, 50);

    let exe = this_program();
    let show = |d: &Dlg| {
        let program = &PROGRAMS[d.selected(PROGRAM).unwrap_or(0)];
        d.set_text(WHAT_TO_DO, program.what_to_do);
        d.set_text(TEXT, &(program.text)(&exe));
        d.set_text(COPY, "&Copy");
    };
    run(owner, &form, &mut |d, e| {
        match e {
            Event::Init => {
                d.fill_combo(PROGRAM, PROGRAMS.iter().map(|p| p.name), Some(0));
                show(d);
                d.focus(COPY);
            }
            Event::Change(PROGRAM) => show(d),
            Event::Click(COPY) => match clipboard::write(d.hwnd, &Content::Text(d.text(TEXT))) {
                Ok(()) => d.set_text(COPY, "Copied"),
                Err(e) => show_error(d.hwnd, "The text could not be copied", &e.message()),
            },
            _ => return false,
        }
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_survive_every_format() {
        let exe = r"C:\Program Files\EmuPilot Workstation\emupilot-workstation.exe";
        let [claude, others, codex, code] = PROGRAMS.map(|p| (p.text)(exe));
        assert!(
            claude.ends_with(
                r#"emupilot-workstation "C:\Program Files\EmuPilot Workstation\emupilot-workstation.exe" mcp"#
            ),
            "{claude}"
        );
        assert!(codex.contains(&format!("command = '{exe}'")), "{codex}");
        for (text, group) in [(others, "mcpServers"), (code, "servers")] {
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value[group][NAME]["command"], exe);
        }
    }
}
