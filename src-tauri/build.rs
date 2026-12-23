use std::{env, process::Command};

fn main() {
    println!("cargo:rerun-if-env-changed=WUWA_REGION");
    println!("cargo:rerun-if-changed=../scripts/build-identity.mjs");
    println!("cargo:rerun-if-changed=../scripts/regions.mjs");
    println!("cargo:rustc-check-cfg=cfg(wuwa_global)");
    let result = Command::new("node")
        .arg("../scripts/build-identity.mjs")
        .output()
        .expect("Node.js is required to validate the embedded frontend");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let directives = String::from_utf8(result.stdout).unwrap();
    for line in directives.lines() {
        if let Some(config) = line.strip_prefix("cargo:rustc-env=TAURI_CONFIG=") {
            // tauri-build reads the environment now, generate_context! at rustc time.
            env::set_var("TAURI_CONFIG", config);
        }
        println!("{line}");
    }
    let mut attrs = tauri_build::Attributes::new().plugin(
        "updater",
        tauri_build::InlinedPlugin::new().commands(&["download", "install"]),
    );
    if env::var("WUWA_REGION").as_deref() == Ok("global") {
        println!("cargo:rustc-cfg=wuwa_global");
        attrs = attrs.plugin(
            "deep-link",
            tauri_build::InlinedPlugin::new().commands(&["get_current"]),
        );
    }
    tauri_build::try_build(attrs).expect("tauri build")
}
