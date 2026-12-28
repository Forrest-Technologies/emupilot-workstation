//! What only Java can ask of Android. All of it works on every thread, and without a window on the screen.

use crate::app::Allowed;
use android_activity::AndroidApp;
use anyhow::{Context, Result, bail, ensure};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JClass, JObject, JObjectArray, JString, JValue},
};
use ndk::asset::AssetManager;
use serde_json::{Value, json};
use std::{ffi::c_void, path::PathBuf, ptr::NonNull, sync::OnceLock};

/// The part of the app that lives as long as its process does.
struct World {
    vm: JavaVM,
    context: GlobalRef,
    /// Knows the classes of the app, which threads that Java did not start cannot find.
    loader: GlobalRef,
}

static WORLD: OnceLock<World> = OnceLock::new();

const STRING: &str = "()Ljava/lang/String;";
const NEW_TASK: i32 = 0x1000_0000;

/// Has to happen once before anything else.
pub fn enter(app: &AndroidApp) -> Result<()> {
    if WORLD.get().is_some() {
        return Ok(());
    }
    let world = on(app, |env, activity| {
        let context = env.call_method(activity, "getApplicationContext", "()Landroid/content/Context;", &[])?.l()?;
        let loader = env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
        Ok(World { vm: env.get_java_vm()?, context: env.new_global_ref(context)?, loader: env.new_global_ref(loader)? })
    })?;
    let _ = WORLD.set(world);
    Ok(())
}

/// Leaves no exception behind that would end the app at its next call, and says what it was.
fn careful<T>(env: &mut JNIEnv, work: impl FnOnce(&mut JNIEnv) -> Result<T>) -> Result<T> {
    let result = env.with_local_frame(64, work);
    if !env.exception_check().unwrap_or(false) {
        return result;
    }
    let what = env.exception_occurred()?;
    env.exception_clear()?;
    let Err(error) = result else { return result };
    let said = env.call_method(&what, "getMessage", STRING, &[]).and_then(|said| said.l());
    let said = said.map_err(anyhow::Error::from).and_then(|said| text(env, &said)).unwrap_or_default();
    let _ = env.exception_clear();
    if said.is_empty() { Err(error) } else { Err(anyhow::anyhow!(said)) }
}

/// Runs something with the window of the app.
pub fn on<T>(app: &AndroidApp, work: impl FnOnce(&mut JNIEnv, &JObject) -> Result<T>) -> Result<T> {
    // The Activity owns the global reference for as long as the app runs.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    careful(&mut env, |env| work(env, &activity))
}

/// Runs something with the app itself.
pub fn with<T>(work: impl FnOnce(&mut JNIEnv, &JObject) -> Result<T>) -> Result<T> {
    let world = WORLD.get().context("The app has not started yet")?;
    let mut env = world.vm.attach_current_thread()?;
    careful(&mut env, |env| work(env, world.context.as_obj()))
}

/// One of the classes in the `java` folder.
pub fn own<'a>(env: &mut JNIEnv<'a>, name: &str) -> Result<JClass<'a>> {
    let world = WORLD.get().context("The app has not started yet")?;
    let name = env.new_string(format!("com.forresttechnologies.emupilot.{name}"))?;
    let found = "(Ljava/lang/String;)Ljava/lang/Class;";
    Ok(env.call_method(&world.loader, "loadClass", found, &[JValue::Object(&name)])?.l()?.into())
}

/// The text of an object that is a string or has one. Nothing has an empty one.
pub fn text(env: &mut JNIEnv, object: &JObject) -> Result<String> {
    if object.is_null() {
        return Ok(String::new());
    }
    let text = env.call_method(object, "toString", STRING, &[])?.l()?;
    if text.is_null() {
        return Ok(String::new());
    }
    Ok(env.get_string(&JString::from(text))?.into())
}

/// Asks an object for a text.
pub fn ask(env: &mut JNIEnv, object: &JObject, name: &str) -> Result<String> {
    let found = env.call_method(object, name, STRING, &[])?.l()?;
    text(env, &found)
}

/// One of the parts of Android that others can use, such as `clipboard`.
pub fn service<'a>(env: &mut JNIEnv<'a>, context: &JObject, name: &str) -> Result<JObject<'a>> {
    let word = env.new_string(name)?;
    let found = "(Ljava/lang/String;)Ljava/lang/Object;";
    let service = env.call_method(context, "getSystemService", found, &[JValue::Object(&word)])?.l()?;
    ensure!(!service.is_null(), "This device has no {name}.");
    Ok(service)
}

pub fn items(env: &mut JNIEnv, list: &JObject, mut each: impl FnMut(&mut JNIEnv, JObject) -> Result<()>) -> Result<()> {
    if list.is_null() {
        return Ok(());
    }
    for at in 0..env.call_method(list, "size", "()I", &[])?.i()? {
        env.with_local_frame(32, |env| {
            let item = env.call_method(list, "get", "(I)Ljava/lang/Object;", &[JValue::Int(at)])?.l()?;
            each(env, item)
        })?;
    }
    Ok(())
}

/// Where Android put the libraries of the app, and the programs that came as such.
pub fn libraries() -> Result<PathBuf> {
    with(|env, context| {
        let info = "()Landroid/content/pm/ApplicationInfo;";
        let info = env.call_method(context, "getApplicationInfo", info, &[])?.l()?;
        let folder = env.get_field(info, "nativeLibraryDir", "Ljava/lang/String;")?.l()?;
        Ok(text(env, &folder)?.into())
    })
}

#[link(name = "android")]
unsafe extern "C" {
    fn AAssetManager_fromJava(env: *mut jni::sys::JNIEnv, manager: jni::sys::jobject) -> *mut c_void;
}

/// The files of the package. Those that a window knows are gone together with it.
pub fn assets() -> Result<AssetManager> {
    static KEPT: OnceLock<GlobalRef> = OnceLock::new();
    with(|env, context| {
        let found = "()Landroid/content/res/AssetManager;";
        let found = env.call_method(context, "getAssets", found, &[])?.l()?;
        let kept = env.new_global_ref(found)?;
        let kept = KEPT.get_or_init(|| kept);
        // It lives as long as the object of Java does, which nobody lets go of any more.
        let assets = unsafe { AAssetManager_fromJava(env.get_raw(), kept.as_obj().as_raw()) };
        let assets = NonNull::new(assets).context("The files of the app cannot be read")?;
        Ok(unsafe { AssetManager::from_ptr(assets.cast()) })
    })
}

pub fn package() -> Result<String> {
    with(|env, context| ask(env, context, "getPackageName"))
}

/// A folder of the app that a computer on a cable can read as well, but no other app.
pub fn outside() -> Result<PathBuf> {
    with(|env, context| {
        let nothing = JObject::null();
        let args = [JValue::Object(&nothing)];
        let folder =
            env.call_method(context, "getExternalFilesDir", "(Ljava/lang/String;)Ljava/io/File;", &args)?.l()?;
        ensure!(!folder.is_null(), "The storage of the device is not there");
        Ok(text(env, &folder)?.into())
    })
}

/// Puts a text on the clipboard. Android does not show a secret one while it does so.
pub fn copy(what: &str, secret: bool) -> Result<()> {
    with(|env, context| {
        let clipboard = service(env, context, "clipboard")?;
        let (label, what) = (env.new_string("EmuPilot")?, env.new_string(what)?);
        let made = "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;";
        let args = [JValue::Object(&label), JValue::Object(&what)];
        let clip = env.call_static_method("android/content/ClipData", "newPlainText", made, &args)?.l()?;
        if secret {
            let extras = env.new_object("android/os/PersistableBundle", "()V", &[])?;
            let key = env.new_string("android.content.extra.IS_SENSITIVE")?;
            let args = [JValue::Object(&key), JValue::Bool(1)];
            env.call_method(&extras, "putBoolean", "(Ljava/lang/String;Z)V", &args)?;
            let about = env.call_method(&clip, "getDescription", "()Landroid/content/ClipDescription;", &[])?.l()?;
            env.call_method(about, "setExtras", "(Landroid/os/PersistableBundle;)V", &[JValue::Object(&extras)])?;
        }
        let args = [JValue::Object(&clip)];
        env.call_method(clipboard, "setPrimaryClip", "(Landroid/content/ClipData;)V", &args)?;
        Ok(())
    })
}

/// What is on the clipboard. Android only tells the app on the screen.
pub fn pasted() -> Result<String> {
    with(|env, context| {
        let clipboard = service(env, context, "clipboard")?;
        let clip = env.call_method(clipboard, "getPrimaryClip", "()Landroid/content/ClipData;", &[])?.l()?;
        if clip.is_null() {
            return Ok(String::new());
        }
        let item = "(I)Landroid/content/ClipData$Item;";
        let item = env.call_method(clip, "getItemAt", item, &[JValue::Int(0)])?.l()?;
        let form = "(Landroid/content/Context;)Ljava/lang/CharSequence;";
        let what = env.call_method(item, "coerceToText", form, &[JValue::Object(context)])?.l()?;
        text(env, &what)
    })
}

/// Tells one text on the clipboard from the next. Android does not count this as looking at it.
pub fn clip_stamp() -> Result<i64> {
    with(|env, context| {
        let clipboard = service(env, context, "clipboard")?;
        let about = "()Landroid/content/ClipDescription;";
        let about = env.call_method(clipboard, "getPrimaryClipDescription", about, &[])?.l()?;
        if about.is_null() {
            return Ok(0);
        }
        Ok(env.call_method(about, "getTimestamp", "()J", &[])?.j()?)
    })
}

/// The servers that know the addresses of names in the network that is used now.
pub fn dns() -> Result<Vec<String>> {
    with(|env, context| {
        let networks = service(env, context, "connectivity")?;
        let network = env.call_method(&networks, "getActiveNetwork", "()Landroid/net/Network;", &[])?.l()?;
        if network.is_null() {
            return Ok(Vec::new());
        }
        let about = "(Landroid/net/Network;)Landroid/net/LinkProperties;";
        let about = env.call_method(networks, "getLinkProperties", about, &[JValue::Object(&network)])?.l()?;
        let mut all = Vec::new();
        if !about.is_null() {
            let list = env.call_method(about, "getDnsServers", "()Ljava/util/List;", &[])?.l()?;
            items(env, &list, |env, server| {
                all.push(ask(env, &server, "getHostAddress")?);
                Ok(())
            })?;
        }
        // Programs give up on an address with the name of a network interface behind it.
        all.retain(|server| !server.contains('%'));
        Ok(all)
    })
}

/// Such as `Europe/Oslo`.
pub fn time_zone() -> Result<String> {
    with(|env, _| {
        let zone = env.call_static_method("java/util/TimeZone", "getDefault", "()Ljava/util/TimeZone;", &[])?.l()?;
        ask(env, &zone, "getID")
    })
}

/// Opens a page of the settings, or whatever a link belongs to. `extras` are texts that go with it.
pub fn open(action: &str, link: Option<&str>, extras: &[(&str, &str)]) -> Result<()> {
    with(|env, context| {
        let word = env.new_string(action)?;
        let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&word)])?;
        if let Some(link) = link {
            let link = env.new_string(link)?;
            let parsed = "(Ljava/lang/String;)Landroid/net/Uri;";
            let link = env.call_static_method("android/net/Uri", "parse", parsed, &[JValue::Object(&link)])?.l()?;
            let set = "(Landroid/net/Uri;)Landroid/content/Intent;";
            env.call_method(&intent, "setData", set, &[JValue::Object(&link)])?;
        }
        for (name, value) in extras {
            let (name, value) = (env.new_string(name)?, env.new_string(value)?);
            let put = "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;";
            env.call_method(&intent, "putExtra", put, &[JValue::Object(&name), JValue::Object(&value)])?;
        }
        start(env, context, &intent)
    })
}

fn start(env: &mut JNIEnv, context: &JObject, intent: &JObject) -> Result<()> {
    env.call_method(intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(NEW_TASK)])?;
    let started = env.call_method(context, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(intent)]);
    if started.is_err() {
        env.exception_clear()?;
        bail!("Android has nothing to open this with.");
    }
    Ok(())
}

/// An app that somebody can open.
pub struct Launch {
    pub label: String,
    pub package: String,
    pub activity: String,
}

/// Something that begins an app, of all of them or of one.
fn launcher<'a>(env: &mut JNIEnv<'a>) -> Result<JObject<'a>> {
    let word = env.new_string("android.intent.action.MAIN")?;
    let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&word)])?;
    let word = env.new_string("android.intent.category.LAUNCHER")?;
    let add = "(Ljava/lang/String;)Landroid/content/Intent;";
    env.call_method(&intent, "addCategory", add, &[JValue::Object(&word)])?;
    Ok(intent)
}

/// All apps that can be opened, in the order of their names.
pub fn apps() -> Result<Vec<Launch>> {
    with(|env, context| {
        let manager = "()Landroid/content/pm/PackageManager;";
        let manager = env.call_method(context, "getPackageManager", manager, &[])?.l()?;
        let intent = launcher(env)?;
        let found = "(Landroid/content/Intent;I)Ljava/util/List;";
        let args = [JValue::Object(&intent), JValue::Int(0)];
        let list = env.call_method(&manager, "queryIntentActivities", found, &args)?.l()?;
        let mut all = Vec::new();
        items(env, &list, |env, one| {
            let label = "(Landroid/content/pm/PackageManager;)Ljava/lang/CharSequence;";
            let label = env.call_method(&one, "loadLabel", label, &[JValue::Object(&manager)])?.l()?;
            let label = text(env, &label)?;
            let about = env.get_field(&one, "activityInfo", "Landroid/content/pm/ActivityInfo;")?.l()?;
            let mut field = |name: &str| -> Result<String> {
                let value = env.get_field(&about, name, "Ljava/lang/String;")?.l()?;
                text(env, &value)
            };
            all.push(Launch { label, package: field("packageName")?, activity: field("name")? });
            Ok(())
        })?;
        all.sort_by_key(|app| app.label.to_lowercase());
        Ok(all)
    })
}

/// Opens an app. Android ignores that while this one is not on the screen, unless it may use the screen.
pub fn launch(app: &Launch) -> Result<()> {
    with(|env, context| {
        let intent = launcher(env)?;
        let (package, activity) = (env.new_string(&app.package)?, env.new_string(&app.activity)?);
        let set = "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;";
        env.call_method(&intent, "setClassName", set, &[JValue::Object(&package), JValue::Object(&activity)])?;
        start(env, context, &intent)
    })
}

/// How the screen is.
pub struct Screen {
    pub size: (usize, usize),
    pub on: bool,
    pub locked: bool,
}

pub fn screen() -> Result<Screen> {
    with(|env, context| {
        let displays = service(env, context, "display")?;
        let first = "(I)Landroid/view/Display;";
        let display = env.call_method(displays, "getDisplay", first, &[JValue::Int(0)])?.l()?;
        let size = env.new_object("android/graphics/Point", "()V", &[])?;
        env.call_method(display, "getRealSize", "(Landroid/graphics/Point;)V", &[JValue::Object(&size)])?;
        let size = (env.get_field(&size, "x", "I")?.i()? as usize, env.get_field(&size, "y", "I")?.i()? as usize);
        let power = service(env, context, "power")?;
        let on = env.call_method(power, "isInteractive", "()Z", &[])?.z()?;
        let guard = service(env, context, "keyguard")?;
        let locked = env.call_method(guard, "isKeyguardLocked", "()Z", &[])?.z()?;
        Ok(Screen { size, on, locked })
    })
}

/// What the device is, and how its battery and its network are.
pub fn about() -> Result<Value> {
    with(|env, context| {
        let mut word = |class: &str, name: &str| -> Result<String> {
            let value = env.get_static_field(class, name, "Ljava/lang/String;")?.l()?;
            text(env, &value)
        };
        let maker = word("android/os/Build", "MANUFACTURER")?;
        let model = word("android/os/Build", "MODEL")?;
        let version = word("android/os/Build$VERSION", "RELEASE")?;
        let battery = service(env, context, "batterymanager")?;
        // BATTERY_PROPERTY_CAPACITY
        let level = env.call_method(&battery, "getIntProperty", "(I)I", &[JValue::Int(4)])?.i()?;
        // Some devices have none.
        let level = Some(level).filter(|level| (0..=100).contains(level));
        let charging = env.call_method(&battery, "isCharging", "()Z", &[])?.z()?;
        let networks = service(env, context, "connectivity")?;
        let network = env.call_method(&networks, "getActiveNetwork", "()Landroid/net/Network;", &[])?.l()?;
        let mut kinds = Vec::new();
        if !network.is_null() {
            let can = "(Landroid/net/Network;)Landroid/net/NetworkCapabilities;";
            let can = env.call_method(networks, "getNetworkCapabilities", can, &[JValue::Object(&network)])?.l()?;
            // NetworkCapabilities.TRANSPORT_*
            for (name, number) in [("mobile", 0), ("wifi", 1), ("bluetooth", 2), ("ethernet", 3), ("vpn", 4)] {
                if !can.is_null() && env.call_method(&can, "hasTransport", "(I)Z", &[JValue::Int(number)])?.z()? {
                    kinds.push(name);
                }
            }
        }
        Ok(json!({
            "device": format!("{maker} {model}"),
            "android": version,
            "sdk": AndroidApp::sdk_version(),
            "battery": { "percent": level, "charging": charging },
            "network": kinds,
        }))
    })
}

/// Asks whoever holds the device to make the app an administrator, which may lock the screen.
pub fn ask_for_admin() -> Result<()> {
    with(|env, context| {
        let word = env.new_string("android.app.action.ADD_DEVICE_ADMIN")?;
        let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&word)])?;
        let name = env.new_string("android.app.extra.DEVICE_ADMIN")?;
        let admin = administrator(env, context)?;
        let put = "(Ljava/lang/String;Landroid/os/Parcelable;)Landroid/content/Intent;";
        env.call_method(&intent, "putExtra", put, &[JValue::Object(&name), JValue::Object(&admin)])?;
        start(env, context, &intent)
    })
}

/// The part of the app that is an administrator.
fn administrator<'a>(env: &mut JNIEnv<'a>, context: &JObject) -> Result<JObject<'a>> {
    let name = env.new_string("android.app.admin.DeviceAdminReceiver")?;
    let args = [JValue::Object(context), JValue::Object(&name)];
    let made = "(Landroid/content/Context;Ljava/lang/String;)V";
    Ok(env.new_object("android/content/ComponentName", made, &args)?)
}

/// Turns the screen off, which administrators may.
pub fn lock_screen() -> Result<()> {
    with(|env, context| {
        let policy = service(env, context, "device_policy")?;
        env.call_method(policy, "lockNow", "()V", &[])?;
        Ok(())
    })
}

/// What the app was allowed besides the rights of adb.
pub fn allowed() -> Result<Allowed> {
    with(|env, context| {
        let package = ask(env, context, "getPackageName")?;
        let power = service(env, context, "power")?;
        let name = env.new_string(package)?;
        let ignored = "isIgnoringBatteryOptimizations";
        let background = env.call_method(power, ignored, "(Ljava/lang/String;)Z", &[JValue::Object(&name)])?.z()?;
        let files = if AndroidApp::sdk_version() >= 30 {
            env.call_static_method("android/os/Environment", "isExternalStorageManager", "()Z", &[])?.z()?
        } else {
            may(env, context, "android.permission.WRITE_EXTERNAL_STORAGE")?
        };
        let policy = service(env, context, "device_policy")?;
        let admin = administrator(env, context)?;
        let asked = "(Landroid/content/ComponentName;)Z";
        let admin = env.call_method(policy, "isAdminActive", asked, &[JValue::Object(&admin)])?.z()?;
        Ok(Allowed { background, files, screen: !hands(env)?.is_null(), admin })
    })
}

pub fn may(env: &mut JNIEnv, context: &JObject, permission: &str) -> Result<bool> {
    let name = env.new_string(permission)?;
    let answer = env.call_method(context, "checkSelfPermission", "(Ljava/lang/String;)I", &[JValue::Object(&name)])?;
    Ok(answer.i()? == 0)
}

/// Whether the app has all of these permissions.
pub fn has(permissions: &[&str]) -> Result<bool> {
    with(|env, context| {
        for permission in permissions {
            if !may(env, context, permission)? {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

/// Asks for something that Android leaves to whoever holds the device. Does nothing for what was given already.
pub fn wish(app: &AndroidApp, permissions: &[&str]) -> Result<()> {
    on(app, |env, activity| {
        let mut missing = Vec::new();
        for permission in permissions {
            if !may(env, activity, permission)? {
                missing.push(*permission);
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let names: JObjectArray = env.new_object_array(missing.len() as i32, "java/lang/String", JObject::null())?;
        for (at, name) in missing.iter().enumerate() {
            let name = env.new_string(name)?;
            env.set_object_array_element(&names, at as i32, name)?;
        }
        env.call_method(activity, "ask", "([Ljava/lang/String;)V", &[JValue::Object(&names)])?;
        Ok(())
    })
}

pub fn handle_back(app: &AndroidApp, enabled: bool) -> Result<()> {
    on(app, |env, activity| {
        Ok(env.call_method(activity, "handleBack", "(Z)V", &[JValue::Bool(enabled.into())])?.v()?)
    })
}

pub fn keyboard(app: &AndroidApp, show: bool) -> Result<()> {
    on(app, |env, activity| Ok(env.call_method(activity, "keyboard", "(Z)V", &[JValue::Bool(show.into())])?.v()?))
}

/// Tells Android that programs run, so that it leaves them alone, or that none do.
pub fn keep(what: Option<&str>) -> Result<()> {
    with(|env, context| {
        let class = own(env, "Keep")?;
        let args = [JValue::Object(context), JValue::Object(&class)];
        let made = "(Landroid/content/Context;Ljava/lang/Class;)V";
        let intent = env.new_object("android/content/Intent", made, &args)?;
        let Some(what) = what else {
            env.call_method(context, "stopService", "(Landroid/content/Intent;)Z", &[JValue::Object(&intent)])?;
            return Ok(());
        };
        let (name, what) = (env.new_string("text")?, env.new_string(what)?);
        let put = "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;";
        env.call_method(&intent, "putExtra", put, &[JValue::Object(&name), JValue::Object(&what)])?;
        let started = "(Landroid/content/Intent;)Landroid/content/ComponentName;";
        env.call_method(context, "startForegroundService", started, &[JValue::Object(&intent)])?;
        Ok(())
    })
}

/// Shows a question of an agent among the notifications, or takes it away. The last one says whether it can be allowed
/// right there.
pub fn ask_about(question: Option<(u64, &str, &str, bool)>) -> Result<()> {
    with(|env, context| {
        let class = own(env, "Notices")?;
        let (id, title, text, allows) = question.unwrap_or_default();
        let (title, text) = (env.new_string(title)?.into(), env.new_string(text)?);
        let title: JObject = if question.is_some() { title } else { JObject::null() };
        let id = JValue::Long(id as i64);
        let args = [JValue::Object(context), id, (&title).into(), (&text).into(), JValue::Bool(allows.into())];
        let asked = "(Landroid/content/Context;JLjava/lang/String;Ljava/lang/String;Z)V";
        Ok(env.call_static_method(class, "ask", asked, &args)?.v()?)
    })
}

/// Shows among the notifications what an agent does, and whether somebody took over. Nothing takes that away.
pub fn show_work(work: Option<(&str, bool)>) -> Result<()> {
    with(|env, context| {
        let class = own(env, "Notices")?;
        let (text, taken) = work.unwrap_or_default();
        let text: JObject = env.new_string(text)?.into();
        let text = if work.is_some() { text } else { JObject::null() };
        let args = [JValue::Object(context), (&text).into(), JValue::Bool(taken.into())];
        Ok(env.call_static_method(class, "work", "(Landroid/content/Context;Ljava/lang/String;Z)V", &args)?.v()?)
    })
}

/// The service that sees and uses the screen, or null when that is not allowed.
pub fn hands<'a>(env: &mut JNIEnv<'a>) -> Result<JObject<'a>> {
    let class = own(env, "Hands")?;
    Ok(env.get_static_field(class, "self", "Lcom/forresttechnologies/emupilot/Hands;")?.l()?)
}
