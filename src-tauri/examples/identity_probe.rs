//! Run under Xvfb to check the compiled Tauri identity without using a real profile.
use std::{env, fs, path::PathBuf};
use tauri::Manager;
use tauri_plugin_autostart::ManagerExt;

fn main() {
    let home = env::temp_dir().join(format!("wuwa-profile-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    env::set_var("HOME", &home);
    env::set_var("XDG_DATA_HOME", home.join(".local/share"));
    env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    env::set_var("XDG_CACHE_HOME", home.join(".cache"));
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .build(tauri::generate_context!())
        .unwrap();
    assert_eq!(app.config().identifier, env!("WUWA_IDENTIFIER"));
    assert_eq!(app.package_info().name, env!("WUWA_TITLE"));
    let data = home.join(".local/share").join(env!("WUWA_IDENTIFIER"));
    assert_eq!(app.path().app_data_dir().unwrap(), data);
    assert_eq!(app.path().app_log_dir().unwrap(), data.join("logs"));
    assert_eq!(
        app.path().app_cache_dir().unwrap(),
        home.join(".cache").join(env!("WUWA_IDENTIFIER"))
    );

    let autostart = home.join(".config/autostart");
    fs::create_dir_all(&autostart).unwrap();
    let entry =
        |region| -> PathBuf { autostart.join(format!("Wuwa Tappo {region} Linux.desktop")) };
    let (this, other) = if cfg!(wuwa_global) {
        ("GLOBAL", "CN")
    } else {
        ("CN", "GLOBAL")
    };
    fs::write(entry(other), "unchanged").unwrap();
    let launcher = app.autolaunch();
    assert!(!launcher.is_enabled().unwrap());
    launcher.enable().unwrap();
    assert!(launcher.is_enabled().unwrap());
    assert!(fs::read_to_string(entry(this))
        .unwrap()
        .contains(env!("WUWA_TITLE")));
    launcher.disable().unwrap();
    assert!(!entry(this).exists());
    assert_eq!(fs::read_to_string(entry(other)).unwrap(), "unchanged");
    println!("{} profile and autostart verified", env!("WUWA_TITLE"));
    fs::remove_dir_all(home).unwrap();
}
