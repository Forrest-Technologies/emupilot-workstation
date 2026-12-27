//! What agents, and programs behind `on phone`, do with the device itself.
//!
//! Much of it takes rights that Android does not give to apps. Those of adb do for all of it. Without them, the service
//! in `Hands.java` sees and uses the screen, if somebody turned it on.

use super::screen::{Scale, describe};
use crate::java::{self, ask, items, own, service, text, with};
use android_activity::AndroidApp;
use anyhow::{Context, Result, bail, ensure};
use emupilot_mcp::{Call, Effect, Reply, Stakes, Tool, image::Picture, tool};
use emupilot_space::{power::Power, space::Shelf, sys};
use jni::objects::{JFloatArray, JObjectArray, JValue};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

/// How to get more rights, for those who miss them.
const HOW: &str = "The rights of adb are needed for this, or the accessibility service of EmuPilot. Both are under Rights \
                   in the app.";

const OWN: &str = "This is EmuPilot itself, and only its user touches that. Open another app with phone_open first, or \
                   go home with phone_key.";

/// The window of the app on the screen.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Window {
    /// Left, top, width, height.
    pub place: [i32; 4],
    /// Keys go to it.
    pub has_keys: bool,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

/// Says where the window of the app is, or that there is none to see.
pub fn window_is(window: Option<Window>) {
    *super::lock(&WINDOW) = window;
}

/// Keeps agents from pressing the buttons of the app, above all the one that allows them something. `at` is where a
/// finger goes, or nothing for keys.
fn keep_off(call: &Call, at: Option<(i32, i32)>) -> Result<()> {
    let Some(Window { place: [x, y, w, h], has_keys }) = *super::lock(&WINDOW) else { return Ok(()) };
    let is_own = at.map_or(has_keys, |at| (x..x + w).contains(&at.0) && (y..y + h).contains(&at.1));
    ensure!(!is_own || super::is_by_hand(&call.caller), OWN);
    Ok(())
}

type Row = (&'static str, &'static str, &'static str);

/// What belongs to whoever holds the device, so that they are asked before an agent sees it.
fn private(_: &Value) -> Stakes {
    Stakes::Private
}

/// What only they notice, and what leaves nothing behind.
fn harmless(_: &Value) -> Stakes {
    Stakes::Looks
}

/// Asks whoever holds the device for permissions. Says whether there is a window to ask in.
pub type Wish = fn(Vec<String>) -> bool;

pub fn tools(shelf: &Shelf, wish: Wish) -> Vec<Tool> {
    let phone = Arc::new(Phone { shelf: shelf.clone(), wish });
    fn made<I: serde::de::DeserializeOwned + JsonSchema + 'static>(
        phone: &Arc<Phone>,
        effect: Effect,
        (name, title, description): Row,
        work: fn(&Phone, &Call, I) -> Result<Reply>,
    ) -> Tool {
        let phone = phone.clone();
        tool(name, title, description, effect, move |call, input| work(&phone, call, input))
    }
    use Effect::{Changes, Destroys, Looks};
    let p = &phone;
    vec![
        made(
            p,
            Looks,
            (
                "phone_status",
                "How the device is",
                "Says which device this is, and how its battery, storage, network and screen are. Also says which rights \
                 there are.",
            ),
            Phone::status,
        ),
        made(
            p,
            Looks,
            (
                "phone_see",
                "Take a picture of the screen",
                "Takes a picture of the screen. The coordinates in it are those that all other tools use.",
            ),
            Phone::see,
        )
        .weighed(private),
        made(
            p,
            Looks,
            (
                "phone_read",
                "Read the screen",
                "Says in words what is on the screen: texts, buttons, fields and lists, with the place to tap for each. \
                 Prefer it to pictures. Games and some web pages say nothing here.",
            ),
            Phone::read,
        )
        .weighed(private),
        made(p, Destroys, ("phone_tap", "Tap", "Taps a place on the screen, or holds a finger there."), Phone::tap),
        made(
            p,
            Changes,
            (
                "phone_swipe",
                "Swipe",
                "Moves a finger over the screen, to scroll and to drag. Swipe up to see what is further down.",
            ),
            Phone::swipe,
        ),
        made(
            p,
            Destroys,
            (
                "phone_type",
                "Type",
                "Types a text into the field that has the cursor. Tap the field before. A line break at the end is the \
                 Enter key.",
            ),
            Phone::type_text,
        ),
        made(p, Destroys, ("phone_key", "Press a key", "Presses a key, such as back or home."), Phone::key),
        made(
            p,
            Looks,
            ("phone_apps", "List the apps", "Lists the apps that can be opened, by the names people see."),
            Phone::apps,
        ),
        made(
            p,
            Changes,
            (
                "phone_open",
                "Open an app or a link",
                "Opens an app by its name or package, or a link such as https://, tel:, mailto: or geo: with whatever \
                 it belongs to.",
            ),
            Phone::open,
        ),
        made(
            p,
            Changes,
            (
                "phone_share",
                "Give a file to an app",
                "Gives a file of a space to another app: a picture to a messenger, or a document to a viewer. The user \
                 chooses the app.",
            ),
            Phone::share,
        ),
        made(
            p,
            Changes,
            (
                "phone_clipboard",
                "Use the clipboard",
                "Reads the text on the clipboard, or puts one there. Android only lets it be read while EmuPilot is on \
                 the screen.",
            ),
            Phone::clipboard,
        )
        .weighed(|input| if input["text"].is_null() { Stakes::Private } else { Stakes::Acts }),
        made(
            p,
            Changes,
            (
                "phone_notify",
                "Show a notification",
                "Shows a notification to the person who holds the device. Good for telling that something is done.",
            ),
            Phone::notify,
        )
        .weighed(harmless),
        made(p, Changes, ("phone_speak", "Speak", "Says a text aloud, and is done when it was said."), Phone::speak)
            .weighed(harmless),
        made(p, Changes, ("phone_vibrate", "Vibrate", "Lets the device vibrate."), Phone::vibrate).weighed(harmless),
        made(p, Changes, ("phone_torch", "Use the torch", "Turns the light of the camera on or off."), Phone::torch)
            .weighed(harmless),
        made(
            p,
            Changes,
            ("phone_volume", "Change the volume", "Says how loud everything is, or changes one of it."),
            Phone::volume,
        )
        .weighed(|input| if input["percent"].is_null() { Stakes::Looks } else { Stakes::Acts }),
        made(
            p,
            Looks,
            (
                "phone_sensors",
                "Read a sensor",
                "Says what a sensor measures now, in the units of Android: m/s² for acceleration, µT for the magnetic \
                 field, lx for light, hPa for pressure. Without a name it lists the sensors.",
            ),
            Phone::sensors,
        ),
        made(
            p,
            Looks,
            (
                "phone_location",
                "Find the place",
                "Says where the device is. Android asks its user about that once, and may only answer while EmuPilot is \
                 on the screen.",
            ),
            Phone::location,
        )
        .weighed(private),
        made(p, Changes, ("phone_lock", "Lock the screen", "Turns the screen off and locks the device."), Phone::lock),
    ]
}

/// The device, and the way to more rights on it.
struct Phone {
    shelf: Shelf,
    wish: Wish,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

impl Phone {
    /// The service with the rights of adb, if somebody started it.
    fn power(&self) -> Option<Power> {
        Power::known(&self.shelf).filter(|power| power.connect().is_ok())
    }

    /// Whether the accessibility service is there.
    fn has_hands(&self) -> bool {
        with(|env, _| Ok(!java::hands(env)?.is_null())).unwrap_or(false)
    }

    /// Runs a command of Android that has to do with the screen, and expects that it says nothing bad.
    fn command(&self, power: &Power, words: &[&str]) -> Result<String> {
        let answer = power.run(words, &[])?;
        let errors = String::from_utf8_lossy(&answer.errors).trim().to_owned();
        let text = answer.text()?;
        ensure!(!errors.contains("Exception") && !errors.starts_with("Error"), "{errors}");
        Ok(text)
    }

    fn scale(&self) -> Result<Scale> {
        Ok(Scale::new(java::screen()?.size))
    }

    /// Gives something new to look at, if that is wanted, once the screen had time to change.
    fn after(&self, call: &Call, said: String, see: bool) -> Result<Reply> {
        if !see {
            return Ok(Reply::text(said));
        }
        call.pause(Duration::from_millis(800))?;
        Ok(Reply::text(said).and(self.see(call, Nothing {})?))
    }

    // ---- What it is and what it shows ---------------------------------------------------------------------

    fn status(&self, _: &Call, _: Nothing) -> Result<Reply> {
        let mut all = java::about()?;
        all["address"] = json!(super::address());
        let memory = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let megabytes = |name: &str| {
            let line = memory.lines().find_map(|line| line.strip_prefix(name)?.split_whitespace().nth(1));
            line.and_then(|kb| kb.parse::<u64>().ok()).map(|kb| kb / 1024)
        };
        all["memory_mb"] = json!({ "all": megabytes("MemTotal"), "free": megabytes("MemAvailable") });
        let (free, whole) = sys::room(&self.shelf.dir)?;
        all["storage_gb"] = json!({ "all": whole / 1_000_000_000, "free": free / 1_000_000_000 });
        let screen = java::screen()?;
        let shown = Scale::new(screen.size).shown;
        all["screen"] =
            json!({ "on": screen.on, "locked": screen.locked, "size": screen.size, "size_in_pictures": shown });
        let allowed = java::allowed()?;
        let rights = match Power::known(&self.shelf).and_then(|power| power.connect().ok()) {
            Some((service, _)) if service.is_root() => "root",
            Some(_) => "adb",
            None => "app",
        };
        all["rights"] = json!({
            "as": rights,
            "sees_and_uses_the_screen": rights != "app" || allowed.screen,
            "reads_sdcard": allowed.files,
            "runs_in_background": allowed.background,
        });
        Reply::json(&all)
    }

    fn see(&self, _: &Call, _: Nothing) -> Result<Reply> {
        let picture = match self.power() {
            Some(power) => {
                let answer = power.run(&["screencap", "-p"], &[])?;
                Picture::from_png(&answer.output).context("Android gave no picture")?
            }
            None => self.picture()?,
        };
        let (w, h) = self.scale()?.shown;
        // The screen may have been turned since it was measured.
        let (w, h) = if (w > h) == (picture.width > picture.height) { (w, h) } else { (h, w) };
        let text = match picture.is_blank() {
            true => "There is nothing to see. The screen is off, or the app on it does not want to be seen.".into(),
            false => format!("The screen, {w} x {h}."),
        };
        Ok(Reply::text(text).and_image("image/png", &picture.shrunk_to(w, h).png()?))
    }

    /// The same without adb.
    fn picture(&self) -> Result<Picture> {
        with(|env, _| {
            let hands = java::hands(env)?;
            ensure!(!hands.is_null(), "{HOW}");
            ensure!(AndroidApp::sdk_version() >= 30, "Before Android 11, this takes the rights of adb.");
            let picture = env.call_method(&hands, "picture", "()Landroid/graphics/Bitmap;", &[])?.l()?;
            let width = env.call_method(&picture, "getWidth", "()I", &[])?.i()?;
            let height = env.call_method(&picture, "getHeight", "()I", &[])?.i()?;
            let pixels = env.new_int_array(width * height)?;
            let zero = JValue::Int(0);
            let args =
                [(&pixels).into(), zero, JValue::Int(width), zero, zero, JValue::Int(width), JValue::Int(height)];
            env.call_method(&picture, "getPixels", "([IIIIIII)V", &args)?;
            let mut all = vec![0; (width * height) as usize];
            env.get_int_array_region(&pixels, 0, &mut all)?;
            let pixels = all.into_iter().map(|pixel| pixel as u32).collect();
            Ok(Picture { width: width as usize, height: height as usize, pixels })
        })
    }

    fn read(&self, _: &Call, _: Nothing) -> Result<Reply> {
        let source = if self.has_hands() {
            with(|env, _| {
                let hands = java::hands(env)?;
                ask(env, &hands, "read")
            })?
        } else {
            let power = self.power().context(HOW)?;
            let script = "f=/data/local/tmp/.emupilot-$$.xml; said=$(uiautomator dump $f 2>&1);                           cat $f 2>/dev/null || echo \"$said\"; rm -f $f";
            let said = self.command(&power, &["sh", "-c", script])?;
            // It waits for the screen to stand still, which some never do.
            let why = said.trim().trim_start_matches("ERROR: ").trim_end_matches('.');
            let why = if why.is_empty() { "it does not say why" } else { why };
            ensure!(
                why.starts_with('<'),
                "Android could not tell what is on the screen: {why}. Use phone_see instead."
            );
            said
        };
        Ok(Reply::text(describe(&source, self.scale()?)?))
    }

    // ---- Fingers and keys ---------------------------------------------------------------------------------

    fn touch(&self, from: (i32, i32), to: (i32, i32), time: u32) -> Result<()> {
        if self.has_hands() {
            let done = with(|env, _| {
                let hands = java::hands(env)?;
                let [x, y, to_x, to_y] = [from.0, from.1, to.0, to.1].map(|at| JValue::Float(at as f32));
                let args = [x, y, to_x, to_y, JValue::Long(time.into())];
                Ok(env.call_method(&hands, "touch", "(FFFFJ)Z", &args)?.z()?)
            })?;
            ensure!(done, "Android did not do this. Somebody may be touching the screen.");
            return Ok(());
        }
        let power = self.power().context(HOW)?;
        let [x, y, to_x, to_y] = [from.0, from.1, to.0, to.1].map(|at| at.to_string());
        let time = time.to_string();
        let swipe = ["input", "swipe", &x, &y, &to_x, &to_y, &time];
        let words = if from == to && time.len() < 3 { &["input", "tap", &x, &y][..] } else { &swipe[..] };
        self.command(&power, words).map(drop)
    }

    fn tap(&self, call: &Call, input: Tap) -> Result<Reply> {
        let at = self.scale()?.to_real(input.x, input.y)?;
        keep_off(call, Some(at))?;
        self.touch(at, at, input.hold_ms.clamp(50, 10_000))?;
        self.after(call, format!("Tapped {} {}.", input.x, input.y), input.see)
    }

    fn swipe(&self, call: &Call, input: Swipe) -> Result<Reply> {
        let scale = self.scale()?;
        let (from, to) = (scale.to_real(input.x, input.y)?, scale.to_real(input.to_x, input.to_y)?);
        keep_off(call, Some(from))?;
        self.touch(from, to, input.ms.clamp(20, 10_000))?;
        self.after(call, "Swiped.".into(), input.see)
    }

    fn type_text(&self, call: &Call, input: Type) -> Result<Reply> {
        keep_off(call, None)?;
        let said = self.write(&input.text)?;
        self.after(call, said, input.see)
    }

    /// Types a text, and says how that went.
    fn write(&self, text: &str) -> Result<String> {
        let mut said = "Typed.".to_owned();
        if let Some(power) = self.power() {
            // Android types only what is on an English keyboard.
            let is_plain = |line: &str| line.bytes().all(|b| (b' '..=b'~').contains(&b));
            for (at, line) in text.split('\n').enumerate() {
                if at > 0 {
                    self.command(&power, &["input", "keyevent", "ENTER"])?;
                }
                if line.is_empty() {
                    continue;
                }
                if is_plain(line) {
                    // It takes %s for a space, so one that is meant goes in two parts.
                    for part in line.replace("%s", "%\ns").split('\n') {
                        self.command(&power, &["input", "text", &part.replace(' ', "%s")])?;
                    }
                } else {
                    java::copy(line, false)?;
                    self.command(&power, &["input", "keyevent", "PASTE"])?;
                    said =
                        "Pasted, because Android cannot type all of these letters. It is on the clipboard now.".into();
                }
            }
        } else {
            let done = with(|env, _| {
                let hands = java::hands(env)?;
                ensure!(!hands.is_null(), "{HOW}");
                let text = env.new_string(text)?;
                Ok(env.call_method(&hands, "type", "(Ljava/lang/String;)Z", &[JValue::Object(&text)])?.z()?)
            })?;
            ensure!(done, "Nothing on the screen takes a text now. Tap a text field first.");
        }
        Ok(said)
    }

    /// The number that Android has for a key.
    fn code(&self, name: &str) -> Result<i32> {
        let known = KEYS.iter().find(|key| key.0 == name && key.1[0] == "input").map(|key| key.1[2]);
        let known = match name {
            "ctrl" | "alt" | "shift" | "meta" => format!("{}_LEFT", name.to_uppercase()),
            name => known.map_or_else(|| name.to_uppercase(), str::to_owned),
        };
        let code = with(|env, _| {
            let word = env.new_string(format!("KEYCODE_{known}"))?;
            let of = "(Ljava/lang/String;)I";
            let args = [JValue::Object(&word)];
            Ok(env.call_static_method("android/view/KeyEvent", "keyCodeFromString", of, &args)?.i()?)
        })?;
        ensure!(code > 0, "There is no key '{name}'. The names are those of KeyEvent in Android, such as VOLUME_UP.");
        Ok(code)
    }

    fn key(&self, call: &Call, input: Key) -> Result<Reply> {
        let name = input.key.trim().to_lowercase().replace([' ', '-'], "_");
        let known = KEYS.iter().find(|key| key.0 == name);
        if let (Some((_, _, Some(action))), true) = (known, self.has_hands()) {
            let done = with(|env, _| {
                let hands = java::hands(env)?;
                Ok(env.call_method(&hands, "performGlobalAction", "(I)Z", &[JValue::Int(*action)])?.z()?)
            })?;
            ensure!(done, "Android did not do this.");
        } else if let Some(power) = self.power() {
            if let Some((_, words, _)) = known.filter(|key| key.1[0] != "input") {
                self.command(&power, words)?;
            } else {
                // The others are the system's, whatever is on the screen.
                if !["home", "back", "recents", "wake", "sleep", "play", "power"].contains(&&name[..])
                    && !name.starts_with("volume")
                {
                    keep_off(call, None)?;
                }
                let codes = name.split('+').map(|part| self.code(part).map(|code| code.to_string()));
                let codes = codes.collect::<Result<Vec<_>>>()?;
                let how = if codes.len() > 1 { "keycombination" } else { "keyevent" };
                let words = ["input", how].into_iter().chain(codes.iter().map(String::as_str));
                self.command(&power, &words.collect::<Vec<_>>())?;
            }
        } else {
            ensure!(
                name == "enter",
                "Without the rights of adb, only enter, back, home, recents and a few others work."
            );
            keep_off(call, None)?;
            self.write("\n")?;
        }
        self.after(call, format!("Pressed {name}."), input.see)
    }

    // ---- Apps and what they share --------------------------------------------------------------------------

    fn apps(&self, _: &Call, input: Apps) -> Result<Reply> {
        let wanted = input.name.unwrap_or_default().to_lowercase();
        let is_wanted = |app: &&java::Launch| {
            app.label.to_lowercase().contains(&wanted) || app.package.to_lowercase().contains(&wanted)
        };
        let all = java::apps()?;
        let all: Vec<Value> =
            all.iter().filter(is_wanted).map(|app| json!({ "name": app.label, "package": app.package })).collect();
        Reply::json(&all)
    }

    fn open(&self, call: &Call, input: Open) -> Result<Reply> {
        let what = input.what.trim();
        let view = "android.intent.action.VIEW";
        let scheme = what.split_once(':').map_or("", |(scheme, _)| scheme);
        let is_link = !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
        let power = self.power();
        let name = if is_link {
            match &power {
                Some(power) => drop(self.command(power, &["am", "start", "-a", view, "-d", what])?),
                None => java::open(view, Some(what), &[])?,
            }
            what.to_owned()
        } else {
            let is_it = |app: &java::Launch| app.package == what || app.label.to_lowercase() == what.to_lowercase();
            let mut found: Vec<_> = java::apps()?.into_iter().filter(is_it).collect();
            if found.len() > 1 {
                let all: Vec<&str> = found.iter().map(|app| &app.package[..]).collect();
                bail!("Several apps are called that. Say which package: {}.", all.join(", "));
            }
            let app = found.pop().with_context(|| format!("There is no app '{what}'. phone_apps lists them all."))?;
            if let Some(power) = &power {
                let main = ["-a", "android.intent.action.MAIN", "-c", "android.intent.category.LAUNCHER"];
                let component = format!("{}/{}", app.package, app.activity);
                let words = ["am", "start"].into_iter().chain(main).chain(["-n", &component]);
                self.command(power, &words.collect::<Vec<_>>())?;
            } else {
                java::launch(&app)?;
            }
            app.label
        };
        let hint = if power.is_none() { self.hint() } else { "" };
        self.after(call, format!("Opened {name}.{hint}"), input.see)
    }

    /// What to say about windows that the app itself opens.
    fn hint(&self) -> &'static str {
        if self.has_hands() { "" } else { " Android may ignore this while EmuPilot is not on the screen itself." }
    }

    fn share(&self, _: &Call, input: Share) -> Result<Reply> {
        self.shelf.get(&input.space)?;
        ensure!(input.path.starts_with('/'), "The path has to begin with /.");
        with(|env, context| {
            let ask = own(env, "Ask")?;
            let id = env.new_string(format!("/{}{}", input.space, input.path))?;
            let args = [JValue::Object(context), (&id).into(), JValue::Bool(input.view.into())];
            let shared = "(Landroid/content/Context;Ljava/lang/String;Z)V";
            Ok(env.call_static_method(ask, "share", shared, &args)?.v()?)
        })?;
        Ok(Reply::text(format!("The user can choose an app for it now.{}", self.hint())))
    }

    fn clipboard(&self, _: &Call, input: Clipboard) -> Result<Reply> {
        let Some(text) = input.text else {
            let text = java::pasted()?;
            ensure!(!text.is_empty(), "There is no text on the clipboard, or EmuPilot is not on the screen.");
            return Ok(Reply::text(text));
        };
        java::copy(&text, false)?;
        Ok(Reply::text("It is on the clipboard."))
    }

    fn notify(&self, _: &Call, input: Notify) -> Result<Reply> {
        self.permit(&["android.permission.POST_NOTIFICATIONS"], 33)?;
        with(|env, context| {
            let ask = own(env, "Ask")?;
            let (title, text) = (env.new_string(&input.title)?, env.new_string(&input.text)?);
            let args = [JValue::Object(context), (&title).into(), (&text).into(), JValue::Int(input.number)];
            let told = "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;I)V";
            Ok(env.call_static_method(ask, "tell", told, &args)?.v()?)
        })?;
        Ok(Reply::text("It is shown."))
    }

    // ---- Hardware ------------------------------------------------------------------------------------------

    /// Makes sure that the app has permissions that somebody has to give since a version of Android.
    fn permit(&self, permissions: &[&str], since: i32) -> Result<()> {
        if AndroidApp::sdk_version() < since || java::has(permissions)? {
            return Ok(());
        }
        if let Some(power) = self.power() {
            let package = java::package()?;
            for permission in permissions {
                self.command(&power, &["pm", "grant", &package, permission])?;
            }
            if java::has(permissions)? {
                return Ok(());
            }
        }
        let asked = (self.wish)(permissions.iter().map(|&permission| permission.to_owned()).collect());
        ensure!(asked, "EmuPilot may not do that yet. Open it on the device, so that Android can ask about it.");
        bail!("Android asks whoever holds the device whether EmuPilot may do that. Try again when they have answered.")
    }

    fn speak(&self, _: &Call, input: Speak) -> Result<Reply> {
        with(|env, context| {
            let ask = own(env, "Ask")?;
            let (text, language) = (env.new_string(&input.text)?, env.new_string(&input.language)?);
            let args = [JValue::Object(context), (&text).into(), (&language).into()];
            let spoken = "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V";
            Ok(env.call_static_method(ask, "speak", spoken, &args)?.v()?)
        })?;
        Ok(Reply::text("It was said."))
    }

    fn vibrate(&self, _: &Call, input: Vibrate) -> Result<Reply> {
        with(|env, context| {
            let motor = service(env, context, "vibrator")?;
            ensure!(env.call_method(&motor, "hasVibrator", "()Z", &[])?.z()?, "This device cannot vibrate.");
            let class = "android/os/VibrationEffect";
            let args = [JValue::Long(input.ms.clamp(1, 10_000).into()), JValue::Int(-1)];
            let effect =
                env.call_static_method(class, "createOneShot", "(JI)Landroid/os/VibrationEffect;", &args)?.l()?;
            // As an alarm, because Android ignores other reasons of an app that is not on the screen.
            let builder = env.new_object("android/media/AudioAttributes$Builder", "()V", &[])?;
            let set = "(I)Landroid/media/AudioAttributes$Builder;";
            env.call_method(&builder, "setUsage", set, &[JValue::Int(4)])?;
            let why = env.call_method(&builder, "build", "()Landroid/media/AudioAttributes;", &[])?.l()?;
            let args = [JValue::Object(&effect), JValue::Object(&why)];
            let begun = "(Landroid/os/VibrationEffect;Landroid/media/AudioAttributes;)V";
            Ok(env.call_method(&motor, "vibrate", begun, &args)?.v()?)
        })?;
        Ok(Reply::text("It vibrates."))
    }

    fn torch(&self, _: &Call, input: Torch) -> Result<Reply> {
        with(|env, context| {
            let cameras = service(env, context, "camera")?;
            let all = env.call_method(&cameras, "getCameraIdList", "()[Ljava/lang/String;", &[])?.l()?;
            let all = JObjectArray::from(all);
            let class = "android/hardware/camera2/CameraCharacteristics";
            let key = "Landroid/hardware/camera2/CameraCharacteristics$Key;";
            let key = env.get_static_field(class, "FLASH_INFO_AVAILABLE", key)?.l()?;
            for at in 0..env.get_array_length(&all)? {
                let id = env.get_object_array_element(&all, at)?;
                let about = "(Ljava/lang/String;)Landroid/hardware/camera2/CameraCharacteristics;";
                let about =
                    env.call_method(&cameras, "getCameraCharacteristics", about, &[JValue::Object(&id)])?.l()?;
                let get = "(Landroid/hardware/camera2/CameraCharacteristics$Key;)Ljava/lang/Object;";
                let has = env.call_method(about, "get", get, &[JValue::Object(&key)])?.l()?;
                if text(env, &has)? == "true" {
                    let args = [JValue::Object(&id), JValue::Bool(input.on.into())];
                    return Ok(env.call_method(&cameras, "setTorchMode", "(Ljava/lang/String;Z)V", &args)?.v()?);
                }
            }
            bail!("This device has no light at its camera.")
        })?;
        Ok(Reply::text(if input.on { "The light is on." } else { "The light is off." }))
    }

    fn volume(&self, _: &Call, input: Volume) -> Result<Reply> {
        const STREAMS: [(&str, i32); 6] =
            [("media", 3), ("ring", 2), ("notification", 5), ("alarm", 4), ("call", 0), ("system", 1)];
        with(|env, context| {
            let audio = service(env, context, "audio")?;
            let mut all = serde_json::Map::new();
            for (name, stream) in STREAMS {
                let stream = JValue::Int(stream);
                let most = env.call_method(&audio, "getStreamMaxVolume", "(I)I", &[stream])?.i()?.max(1);
                if let Some(percent) = input.percent.filter(|_| input.of.as_deref().unwrap_or("media") == name) {
                    let level = (percent.min(100) as i32 * most + 50) / 100;
                    let args = [stream, JValue::Int(level), JValue::Int(0)];
                    env.call_method(&audio, "setStreamVolume", "(III)V", &args)?;
                }
                let level = env.call_method(&audio, "getStreamVolume", "(I)I", &[stream])?.i()?;
                all.insert(name.into(), json!(level * 100 / most));
            }
            let is_known = input.of.as_ref().is_none_or(|of| all.contains_key(of));
            ensure!(is_known, "There are only media, ring, notification, alarm, call and system.");
            Reply::json(&all)
        })
    }

    fn sensors(&self, _: &Call, input: Sensors) -> Result<Reply> {
        with(|env, context| {
            let sensors = service(env, context, "sensor")?;
            let list = env.call_method(&sensors, "getSensorList", "(I)Ljava/util/List;", &[JValue::Int(-1)])?.l()?;
            let mut names = Vec::new();
            items(env, &list, |env, sensor| {
                let kind = ask(env, &sensor, "getStringType")?;
                names.push(kind.rsplit('.').next().unwrap_or_default().to_owned());
                Ok(())
            })?;
            let Some(wanted) = &input.sensor else {
                names.sort();
                names.dedup();
                return Reply::json(&names);
            };
            let at = names.iter().position(|name| name == wanted);
            let at = at.with_context(|| format!("There is no sensor '{wanted}'. There are: {}.", names.join(", ")))?;
            let get = "(I)Ljava/lang/Object;";
            let sensor = env.call_method(&list, "get", get, &[JValue::Int(at as i32)])?.l()?;
            let ask = own(env, "Ask")?;
            let args = [JValue::Object(context), JValue::Object(&sensor)];
            let sense = "(Landroid/content/Context;Landroid/hardware/Sensor;)[F";
            let values = JFloatArray::from(env.call_static_method(ask, "sense", sense, &args)?.l()?);
            let mut all = vec![0.0; env.get_array_length(&values)? as usize];
            env.get_float_array_region(&values, 0, &mut all)?;
            Reply::json(&json!({ "sensor": wanted, "values": all }))
        })
    }

    fn location(&self, _: &Call, input: Locate) -> Result<Reply> {
        let rights = ["android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_COARSE_LOCATION"];
        self.permit(&rights, 23)?;
        if self.power().is_some() {
            // Without it, there is only an answer while the app is on the screen.
            let _ = self.permit(&["android.permission.ACCESS_BACKGROUND_LOCATION"], 29);
        }
        with(|env, context| {
            let places = service(env, context, "location")?;
            let list = "(Z)Ljava/util/List;";
            let list = env.call_method(&places, "getProviders", list, &[JValue::Bool(true.into())])?.l()?;
            let mut ways = Vec::new();
            items(env, &list, |env, way| {
                ways.push(text(env, &way)?);
                Ok(())
            })?;
            let best = ["fused", "gps", "network", "passive"].into_iter().find(|way| ways.iter().any(|w| w == way));
            let way = env.new_string(best.context("The location is turned off in the settings of Android.")?)?;
            let ask = own(env, "Ask")?;
            let args = [JValue::Object(context), (&way).into(), JValue::Long(input.wait_seconds.min(120).into())];
            let found = "(Landroid/content/Context;Ljava/lang/String;J)Landroid/location/Location;";
            let place = env.call_static_method(ask, "locate", found, &args)?.l()?;
            ensure!(!place.is_null(), "Android does not know where the device is. Open EmuPilot on it and try again.");
            let mut number = |name: &str| -> Result<f64> { Ok(env.call_method(&place, name, "()D", &[])?.d()?) };
            let (latitude, longitude, height) =
                (number("getLatitude")?, number("getLongitude")?, number("getAltitude")?);
            let accuracy = env.call_method(&place, "getAccuracy", "()F", &[])?.f()?;
            let age = env.call_method(&place, "getElapsedRealtimeNanos", "()J", &[])?.j()?;
            let now = env.call_static_method("android/os/SystemClock", "elapsedRealtimeNanos", "()J", &[])?.j()?;
            let place = json!({
                "latitude": latitude,
                "longitude": longitude,
                "altitude": height,
                "accuracy_metres": accuracy,
                "seconds_ago": (now - age) / 1_000_000_000,
            });
            Reply::json(&place)
        })
    }

    fn lock(&self, _: &Call, _: Nothing) -> Result<Reply> {
        if java::allowed()?.admin {
            java::lock_screen()?;
        } else if self.has_hands() {
            // GLOBAL_ACTION_LOCK_SCREEN
            with(|env, _| {
                let hands = java::hands(env)?;
                Ok(env.call_method(&hands, "performGlobalAction", "(I)Z", &[JValue::Int(8)])?.z()?)
            })?;
        } else {
            let power = self.power().context(HOW)?;
            self.command(&power, &["input", "keyevent", "SLEEP"])?;
        }
        Ok(Reply::text("The device is locked."))
    }
}

/// Keys by the names people have for them, as a command of Android and as something that the accessibility service does.
const KEYS: [(&str, &[&str], Option<i32>); 18] = [
    ("back", &["input", "keyevent", "BACK"], Some(1)),
    ("home", &["input", "keyevent", "HOME"], Some(2)),
    ("recents", &["input", "keyevent", "APP_SWITCH"], Some(3)),
    ("notifications", &["cmd", "statusbar", "expand-notifications"], Some(4)),
    ("quick_settings", &["cmd", "statusbar", "expand-settings"], Some(5)),
    ("enter", &["input", "keyevent", "ENTER"], None),
    ("backspace", &["input", "keyevent", "DEL"], None),
    ("delete", &["input", "keyevent", "FORWARD_DEL"], None),
    ("escape", &["input", "keyevent", "ESCAPE"], None),
    ("up", &["input", "keyevent", "DPAD_UP"], None),
    ("down", &["input", "keyevent", "DPAD_DOWN"], None),
    ("left", &["input", "keyevent", "DPAD_LEFT"], None),
    ("right", &["input", "keyevent", "DPAD_RIGHT"], None),
    ("end", &["input", "keyevent", "MOVE_END"], None),
    ("wake", &["input", "keyevent", "WAKEUP"], None),
    ("sleep", &["input", "keyevent", "SLEEP"], None),
    ("play", &["input", "keyevent", "MEDIA_PLAY_PAUSE"], None),
    ("power", &["input", "keyevent", "POWER"], None),
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Tap {
    /// From the left, in the picture.
    x: u32,
    /// From above, in the picture.
    y: u32,
    /// How long the finger rests there, in milliseconds. 800 is a long press.
    #[serde(default)]
    hold_ms: u32,
    /// Also answers with a picture of what came of it.
    #[serde(default)]
    see: bool,
}

fn quarter() -> u32 {
    250
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Swipe {
    /// Where the finger goes down, from the left.
    x: u32,
    /// Where the finger goes down, from above.
    y: u32,
    /// Where it leaves the screen, from the left.
    to_x: u32,
    /// Where it leaves the screen, from above.
    to_y: u32,
    /// How long it takes, in milliseconds. Slow ones do not go on after the finger is gone.
    #[serde(default = "quarter")]
    ms: u32,
    /// Also answers with a picture of what came of it.
    #[serde(default)]
    see: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Type {
    /// The text.
    text: String,
    /// Also answers with a picture of what came of it.
    #[serde(default)]
    see: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Key {
    /// back, home, recents, notifications, quick_settings, enter, backspace, delete, escape, up, down, left, right,
    /// end, wake, sleep, play, power, a name of Android such as VOLUME_UP, or several such as ctrl+a.
    key: String,
    /// Also answers with a picture of what came of it.
    #[serde(default)]
    see: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Apps {
    /// Part of a name or a package. Lists all when left out.
    name: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Open {
    /// Name or package of an app, or a link.
    what: String,
    /// Also answers with a picture of what came of it.
    #[serde(default)]
    see: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Share {
    /// Name of the space.
    space: String,
    /// Path of the file in it. What is in /shared is in every space.
    path: String,
    /// Offers the apps that show such a file, instead of those that send it or keep it.
    #[serde(default)]
    view: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Clipboard {
    /// What to put there. Reads what is there when left out.
    text: Option<String>,
}

fn one() -> i32 {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Notify {
    /// The first line.
    title: String,
    /// What follows.
    #[serde(default)]
    text: String,
    /// One with the same number takes the place of the one before.
    #[serde(default = "one")]
    number: i32,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Speak {
    /// What to say.
    text: String,
    /// The language, such as nb-NO. That of the device when left out.
    #[serde(default)]
    language: String,
}

fn half() -> u32 {
    400
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Vibrate {
    /// How long, in milliseconds.
    #[serde(default = "half")]
    ms: u32,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Torch {
    /// Whether it shines.
    on: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Volume {
    /// How loud from 0 to 100. Only says how loud everything is when left out.
    percent: Option<u32>,
    /// media, ring, notification, alarm, call or system. The media when left out.
    of: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sensors {
    /// Such as accelerometer, light, proximity, pressure or step_counter.
    sensor: Option<String>,
}

fn ten() -> u32 {
    10
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Locate {
    /// How long to look for the place. With 0 it is the last one that is known.
    #[serde(default = "ten")]
    wait_seconds: u32,
}
