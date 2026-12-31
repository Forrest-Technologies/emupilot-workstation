// Compile the private application formatters in the comparison binary only.
// Stop on a changed source boundary so a Rust refactor cannot silently leave
// the comparison running against an old copy.
use std::{env, fs, path::PathBuf};

fn main() {
    let mut code = String::new();
    for (path, names) in [
        (
            "desktop/src/inspector.rs",
            &["class_name", "devices", "region_label", "memory_map", "property_text"][..],
        ),
        ("core/src/hardware/cpu.rs", &["parse_registers"][..]),
        ("core/src/hardware/memory.rs", &["parse_map"][..]),
        ("core/src/hardware/mod.rs", &["collect_devices"][..]),
    ] {
        let path = format!("../../crates/{path}");
        println!("cargo:rerun-if-changed={path}");
        let source = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        for name in names {
            let key = format!("fn {name}(");
            let mut matches = source.match_indices(&key);
            let (start, _) = matches
                .next()
                .unwrap_or_else(|| panic!("{key} missing in {path}"));
            assert!(matches.next().is_none(), "ambiguous {key} in {path}");
            let (body, _) = source[start..]
                .split_once("\n}")
                .expect("formatter boundary changed");
            code.push_str(body);
            code.push_str("\n}\n");
        }
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("inspector.rs"), code).unwrap();
}
