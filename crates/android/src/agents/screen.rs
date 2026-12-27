//! The screen of the device in words and in numbers that models can work with.

use anyhow::{Context, Result, ensure};
use emupilot_mcp::image::fit;
use serde_json::Value;

/// How large the screen is, and how large it is in pictures, whose coordinates agents use for everything.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    pub real: (usize, usize),
    pub shown: (usize, usize),
}

impl Scale {
    pub fn new((width, height): (usize, usize)) -> Self {
        Self { real: (width, height), shown: fit(width, height) }
    }

    /// The place on the screen that is in the middle of a pixel of the picture.
    pub fn to_real(self, x: u32, y: u32) -> Result<(i32, i32)> {
        let (w, h) = self.shown;
        let (x, y) = (x as usize, y as usize);
        ensure!(x < w && y < h, "{x}, {y} is outside of the picture, which has {w} x {h} pixels.");
        let scale = |at: usize, real: usize, shown: usize| ((2 * at + 1) * real / (2 * shown)) as i32;
        Ok((scale(x, self.real.0, w), scale(y, self.real.1, h)))
    }

    fn to_shown(self, x: i32, y: i32) -> (i32, i32) {
        let scale = |at: i32, real: usize, shown: usize| at * shown as i32 / real.max(1) as i32;
        (scale(x, self.real.0, self.shown.0), scale(y, self.real.1, self.shown.1))
    }
}

/// Something on the screen, as Android tells those who cannot see it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Node {
    depth: usize,
    /// Such as `android.widget.Button`.
    class: String,
    package: String,
    text: String,
    about: String,
    id: String,
    /// Left, top, right, bottom.
    bounds: [i32; 4],
    clicks: bool,
    holds: bool,
    scrolls: bool,
    /// Takes a text. Only the service of the app says so, and otherwise the class has to.
    writes: bool,
    checks: bool,
    checked: bool,
    selected: bool,
    focused: bool,
    enabled: bool,
}

impl Node {
    fn new(depth: usize, get: impl Fn(&str) -> Option<String>) -> Self {
        let is = |name: &str| get(name).is_some_and(|value| value == "true");
        let text = |name: &str| get(name).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        // As `[0,66][720,146]`.
        let numbers = get("bounds").unwrap_or_default();
        let mut numbers = numbers.split(|c: char| !c.is_ascii_digit() && c != '-').filter_map(|n| n.parse().ok());
        Self {
            depth,
            class: text("class"),
            package: text("package"),
            text: text("text"),
            about: text("content-desc"),
            id: text("resource-id"),
            bounds: std::array::from_fn(|_| numbers.next().unwrap_or(0)),
            clicks: is("clickable"),
            holds: is("long-clickable"),
            scrolls: is("scrollable"),
            writes: is("editable"),
            checks: is("checkable"),
            checked: is("checked"),
            selected: is("selected"),
            focused: is("focused"),
            enabled: !get("enabled").is_some_and(|value| value == "false"),
        }
    }

    fn label(&self) -> &str {
        if self.text.is_empty() { &self.about } else { &self.text }
    }

    fn is_field(&self) -> bool {
        self.writes || self.class.ends_with("EditText") || self.class.ends_with("AutoCompleteTextView")
    }

    fn is_visible(&self, (w, h): (usize, usize)) -> bool {
        let [left, top, right, bottom] = self.bounds;
        right > left && bottom > top && right > 0 && bottom > 0 && left < w as i32 && top < h as i32
    }
}

/// What `uiautomator dump` writes.
fn from_xml(text: &str) -> Result<Vec<Node>> {
    let start = text.find('<').context("Android did not say what is on the screen")?;
    let end = text.rfind('>').map_or(text.len(), |end| end + 1);
    let all = roxmltree::Document::parse(&text[start..end]).context("Android gave a strange answer")?;
    let nodes = all.descendants().filter(|node| node.has_tag_name("node"));
    Ok(nodes.map(|n| Node::new(n.ancestors().count(), |name| n.attribute(name).map(str::to_owned))).collect())
}

/// What `Hands.read` gives: one thing on each line, with the same names, and how deep it is.
fn from_lines(text: &str) -> Result<Vec<Node>> {
    let node = |line: &str| -> Result<Node> {
        let all: Value = serde_json::from_str(line)?;
        let get = |name: &str| match &all[name] {
            Value::Null => None,
            Value::String(text) => Some(text.clone()),
            other => Some(other.to_string()),
        };
        Ok(Node::new(all["depth"].as_u64().unwrap_or(0) as usize, get))
    };
    text.lines().map(node).collect()
}

/// Says what is on the screen, one thing in each line, with the middle of it in the coordinates of pictures.
pub fn describe(source: &str, scale: Scale) -> Result<String> {
    let nodes = if source.trim_start().starts_with('{') { from_lines(source)? } else { from_xml(source)? };
    let mut said = vec![false; nodes.len()];
    let mut lines = Vec::new();
    let mut package = "";
    for (at, node) in nodes.iter().enumerate() {
        let is_used = node.clicks || node.scrolls || node.checks || node.is_field();
        if !node.is_visible(scale.real) {
            continue;
        }
        let mut label = node.label().to_owned();
        if label.is_empty() && (node.clicks || node.checks) {
            // The words of a row in a list are things of their own, but it is the row that is tapped.
            let inside = nodes[at + 1..].iter().take_while(|n| n.depth > node.depth).enumerate();
            let mut beneath = usize::MAX;
            let mut words = Vec::new();
            for (i, part) in inside {
                if part.depth > beneath {
                    continue;
                }
                beneath = if part.clicks || part.is_field() { part.depth } else { usize::MAX };
                if beneath == usize::MAX && !part.label().is_empty() && part.is_visible(scale.real) && !part.checks {
                    words.push(part.label());
                    said[at + 1 + i] = true;
                }
            }
            label = words.join(" | ");
        }
        if said[at] || (label.is_empty() && !is_used) {
            continue;
        }
        let kind = node.class.rsplit('.').next().unwrap_or_default();
        let is_plain = ["TextView", "View", "ViewGroup", "ImageView"].contains(&kind) || kind.ends_with("Layout");
        let name = node.id.rsplit('/').next().unwrap_or_default();
        let is_plain = is_plain && !(label.is_empty() && name.is_empty());
        let mut parts = Vec::new();
        if node.is_field() {
            parts.push("text field".to_owned());
        } else if !is_plain && !kind.is_empty() {
            parts.push(kind.to_owned());
        }
        if !label.is_empty() {
            parts.push(format!("\"{label}\""));
        }
        if label.is_empty() && !name.is_empty() {
            parts.push(format!("({name})"));
        }
        let [left, top, right, bottom] = node.bounds;
        let (w, h) = (scale.real.0 as i32, scale.real.1 as i32);
        let middle = |from: i32, to: i32, most: i32| (from.max(0) + to.min(most)) / 2;
        let (x, y) = scale.to_shown(middle(left, right, w), middle(top, bottom, h));
        parts.push(format!("at {x} {y}"));
        let states = [
            (node.clicks, "tap"),
            (node.holds && !node.clicks, "hold"),
            (node.scrolls, "scroll"),
            (node.checks && node.checked, "on"),
            (node.checks && !node.checked, "off"),
            (node.selected, "selected"),
            (node.focused && node.is_field(), "focused"),
            (!node.enabled, "disabled"),
        ];
        let states: Vec<&str> = states.into_iter().filter(|(is, _)| *is).map(|(_, state)| state).collect();
        if !states.is_empty() {
            parts.push(format!("[{}]", states.join(", ")));
        }
        if node.package != package {
            package = &node.package;
            lines.push(format!("In {package}:"));
        }
        lines.push(parts.join(" "));
    }
    if lines.is_empty() {
        return Ok("Nothing on the screen says what it is. Take a picture with phone_see.".into());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0">
<node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="false" enabled="true" focused="false" scrollable="false" long-clickable="false" selected="false" bounds="[0,0][1440,3120]">
<node text="Search &amp; find" resource-id="com.android.settings:id/search" class="android.widget.EditText" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="true" enabled="true" focused="true" scrollable="false" long-clickable="true" selected="false" bounds="[0,100][1440,300]" />
<node text="" resource-id="com.android.settings:id/list" class="androidx.recyclerview.widget.RecyclerView" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="false" enabled="true" focused="false" scrollable="true" long-clickable="false" selected="false" bounds="[0,300][1440,3120]">
<node text="" resource-id="" class="android.widget.LinearLayout" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="true" enabled="true" focused="false" scrollable="false" long-clickable="false" selected="false" bounds="[0,300][1440,600]">
<node text="Wi-Fi" resource-id="android:id/title" class="android.widget.TextView" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="false" enabled="true" focused="false" scrollable="false" long-clickable="false" selected="false" bounds="[100,300][700,450]" />
<node text="Home
 network" resource-id="android:id/summary" class="android.widget.TextView" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="false" enabled="true" focused="false" scrollable="false" long-clickable="false" selected="false" bounds="[100,450][700,600]" />
<node text="" resource-id="android:id/switch" class="android.widget.Switch" package="com.android.settings" content-desc="Wi-Fi on" checkable="true" checked="true" clickable="true" enabled="true" focused="false" scrollable="false" long-clickable="false" selected="false" bounds="[1200,350][1400,550]" />
</node>
<node text="Below the screen" resource-id="" class="android.widget.TextView" package="com.android.settings" content-desc="" checkable="false" checked="false" clickable="false" enabled="true" focused="false" scrollable="false" long-clickable="false" selected="false" bounds="[0,3120][1440,3300]" />
</node></node></hierarchy>UI hierchary dumped to: /dev/tty"#;

    #[test]
    fn a_screen_is_told_in_words() {
        let scale = Scale::new((1440, 3120));
        assert_eq!(scale.shown, (724, 1568));
        let text = describe(DUMP, scale).unwrap();
        let expected = "In com.android.settings:\n\
                        text field \"Search & find\" at 362 100 [tap, focused]\n\
                        RecyclerView (list) at 362 859 [scroll]\n\
                        \"Wi-Fi | Home network\" at 362 226 [tap]\n\
                        Switch \"Wi-Fi on\" at 653 226 [tap, on]";
        assert_eq!(text, expected);
        // The same from the service of the app.
        let lines = r#"{"depth":1,"class":"android.widget.Button","package":"a","text":"Send","clickable":true,"enabled":false,"bounds":"[0,0][100,100]"}
{"depth":1,"class":"android.view.View","package":"a","bounds":"[0,0][100,100]"}"#;
        let text = describe(lines, Scale::new((720, 1520))).unwrap();
        assert_eq!(text, "In a:\nButton \"Send\" at 50 50 [tap, disabled]");
        // Even without a name, something can be tapped. A window with nothing in it is not worth a word.
        let lines = r#"{"depth":0,"class":"android.view.View","package":"a","clickable":true,"bounds":"0 0 100 100"}"#;
        assert_eq!(describe(lines, Scale::new((720, 1520))).unwrap(), "In a:\nView at 50 50 [tap]");
        let lines = lines.replace("true", "false");
        assert!(describe(&lines, Scale::new((720, 1520))).unwrap().starts_with("Nothing on the screen"));
        assert!(describe("ERROR: could not get idle state.", scale).is_err());
    }

    #[test]
    fn places_in_a_picture_are_places_on_the_screen() {
        let scale = Scale::new((1440, 3120));
        assert_eq!(scale.to_real(0, 0).unwrap(), (0, 0));
        assert_eq!(scale.to_real(723, 1567).unwrap(), (1439, 3119));
        for at in [0, 1, 300, 723] {
            let (x, y) = scale.to_real(at, at).unwrap();
            assert_eq!(scale.to_shown(x, y), (at as i32, at as i32));
        }
        assert!(scale.to_real(724, 0).is_err());
        assert_eq!(Scale::new((720, 1520)).to_real(100, 1519).unwrap(), (100, 1519));
    }
}
