//! What programs can show or attach without an agent using a tool: `vm://<id>`, `vm://<id>/screen` and `vm://<id>/log`.

use anyhow::{Context, Result, bail};
use emupilot_core::base64;
use serde_json::{Value, json};

use super::{Call, machines, screen, visible};
use crate::Host;

const LOG_LINES: usize = 500;

pub fn list(host: &dyn Host) -> Vec<Value> {
    let mut all = Vec::new();
    for vm in visible(host) {
        let (id, name) = (vm.id, vm.name());
        all.push(json!({ "uri": format!("vm://{id}"), "name": name, "mimeType": "application/json" }));
        if vm.power().is_live() {
            let (uri, name) = (format!("vm://{id}/screen"), format!("{name}: screen"));
            all.push(json!({ "uri": uri, "name": name, "mimeType": "image/png" }));
        }
    }
    all
}

pub fn templates() -> Vec<Value> {
    let template = |uri: &str, name: &str, description: &str, mime: &str| json!({ "uriTemplate": uri, "name": name, "description": description, "mimeType": mime });
    vec![
        template("vm://{id}", "Virtual machine", "Its state, addresses and guest.", "application/json"),
        template("vm://{id}/screen", "Screen", "What its screen shows now.", "image/png"),
        template("vm://{id}/log", "Log", "The end of QEMU's log.", "text/plain"),
    ]
}

pub fn read(call: &Call, uri: &str) -> Result<Value> {
    let path = uri.strip_prefix("vm://").with_context(|| format!("There is nothing at '{uri}'."))?;
    let (id, part) = path.split_once('/').unwrap_or((path, ""));
    // What does not exist must not lead to a question to the user.
    if !matches!(part, "" | "screen" | "log") {
        bail!("There is nothing at '{uri}'.");
    }
    let vm = call.vm(Some(id), "Looking at it", false)?;
    Ok(match part {
        "" => json!({ "uri": uri, "mimeType": "application/json", "text": machines::summary(&vm).to_string() }),
        "screen" => {
            let session = screen::session_of(&vm)?;
            let _watching = session.display.watch();
            let (picture, _) = screen::picture(call, &vm, &session)?;
            let png = picture.picture.png()?;
            call.request.reserve_picture(png.len())?;
            let mut item = json!({ "uri": uri, "mimeType": "image/png" });
            item["blob"] = Value::String(base64::encode(&png));
            item
        }
        _ => json!({ "uri": uri, "mimeType": "text/plain", "text": machines::end_of_log(&vm, LOG_LINES) }),
    })
}
