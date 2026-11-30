// Curve Bench desktop app. The app never touches hardware: everything goes through
// benchd over JSON-RPC (see docs/CONTRACTS.md), or through the fake backend in `fake.rs`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod fake;
mod hub;
mod transport;

use tauri::Manager;

fn env_flag(name: &str) -> bool {
    matches!(std::env::var(name).as_deref(), Ok("1") | Ok("true") | Ok("yes"))
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let hub = hub::Hub::new(app.handle().clone());
            app.manage(hub.clone());
            hub.run(env_flag("CB_FAKE"));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            hub::rpc,
            hub::backend_status,
            hub::backend_retry,
            hub::backend_set_fake,
            config::config_load,
            config::config_save,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Curve Bench");
}
