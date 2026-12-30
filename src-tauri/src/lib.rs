mod appearance;
mod attachments;
mod commands;
mod credentials;
mod db_key;
mod error;
mod hackerone;
mod local_db;
mod playground;
mod settings;
mod sync;
mod triage;
mod triage_bot;
mod unlock;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use commands::AppContext;
use credentials::KeyringStore;
use hackerone::ReqwestClient;
use local_db::SqliteStore;
use settings::FileSettingsStore;
use tauri::Manager;
use tauri::menu::{AboutMetadataBuilder, MenuBuilder, SubmenuBuilder};

// Show a native error dialog and quit. For the startup failures the app can't run without;
// a panic here would abort with nothing on screen.
// The dialog plugin's blocking dialogs deadlock on the main thread, so this goes to rfd
// directly, which runs its own modal loop.
fn fatal(title: &str, error: &dyn std::fmt::Display) -> ! {
    log::error!("{title}: {error}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(error.to_string())
        .show();
    std::process::exit(1)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // builder is reassigned only inside the debug-only block below, so the `mut`
    // looks unnecessary in release builds.
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_window_state::Builder::new().build());

    #[cfg(debug_assertions)]
    {
        builder = builder.plugin(
            tauri_plugin_log::Builder::new()
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Stdout,
                ))
                .level(log::LevelFilter::Error)
                .build(),
        );
    }

    builder
        .setup(|app| {
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/128x128@2x.png"))?;

            let about = AboutMetadataBuilder::new()
                .name(Some("Macaroni"))
                .version(Some(env!("CARGO_PKG_VERSION")))
                .copyright(Some("© 2026 John Blackbourn"))
                .icon(Some(icon))
                .credits(Some("A desktop inbox for HackerOne bug bounty programs"))
                .build();

            let app_menu = SubmenuBuilder::new(app, "Macaroni")
                .about(Some(about))
                .separator()
                .services()
                .separator()
                .hide()
                .hide_others()
                .show_all()
                .separator()
                .quit()
                .build()?;

            // Rebuild the standard Edit and Window submenus so the usual
            // editing shortcuts keep working alongside the custom app menu.
            let edit_menu = SubmenuBuilder::new(app, "Edit")
                .undo()
                .redo()
                .separator()
                .cut()
                .copy()
                .paste()
                .select_all()
                .build()?;

            let window_menu = SubmenuBuilder::new(app, "Window")
                .minimize()
                .maximize()
                .separator()
                .close_window()
                .build()?;

            let menu = MenuBuilder::new(app)
                .item(&app_menu)
                .item(&edit_menu)
                .item(&window_menu)
                .build()?;

            app.set_menu(menu)?;

            let data_dir = app.path().app_data_dir().expect("app data dir");
            std::fs::create_dir_all(&data_dir).expect("create app data dir");

            // Gate the keychain read behind Touch ID. A refusal is the user's choice, so
            // leave quietly rather than run without the credentials.
            if let Err(reason) = unlock::require_device_owner() {
                log::error!("unlock refused: {reason}");
                std::process::exit(0);
            }

            let creds = Arc::new(KeyringStore::new());
            let api = Arc::new(
                ReqwestClient::new(creds.clone()).expect("failed to build HackerOne HTTP client"),
            );
            let db_path = data_dir.join("macaroni.db");
            let db_key = creds
                .load_or_create_db_key()
                .unwrap_or_else(|e| fatal("Couldn't read the keychain", &e));
            let reports = Arc::new(
                SqliteStore::open(&db_path, &db_key)
                    .unwrap_or_else(|e| fatal("Couldn't open the local database", &e)),
            );
            local_db::exclude_from_backups(&db_path);
            let settings = Arc::new(FileSettingsStore::new(data_dir.join("settings.json")));
            // Before the first inbox query, so the bot's verdicts are right from the first paint.
            commands::record_triage_bot_accounts(&*settings, &*reports);

            let sync_running = Arc::new(AtomicBool::new(false));
            let sync_cancel = Arc::new(AtomicBool::new(false));

            app.manage(AppContext {
                creds,
                api,
                reports,
                settings,
                triage_pids: Arc::new(Mutex::new(HashMap::new())),
                sync_running,
                sync_cancel,
            });

            // Reflect the macOS system accent colour into the UI, and keep it live when the
            // user changes it in System Settings → Appearance.
            appearance::watch_accent_changes(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::credentials_status,
            commands::credentials_save,
            commands::log_out,
            commands::list_organizations,
            commands::list_programs,
            commands::list_program_members,
            commands::query_reports,
            commands::query_discussion,
            commands::list_inboxes,
            commands::list_local_assets,
            commands::list_local_states,
            commands::list_local_programs,
            commands::synced_report_count,
            commands::start_report_sync,
            commands::get_report,
            commands::get_accent_color,
            commands::get_cached_report,
            commands::save_attachment,
            commands::save_text_file,
            commands::save_zip_file,
            commands::get_settings,
            commands::set_triage_bot_actor,
            commands::list_report_states,
            triage::get_triage,
            triage::list_triage_validity,
            triage::get_triage_prompt,
            triage::get_default_triage_prompt,
            triage::set_triage_prompt,
            triage::acknowledge_ai_notice,
            triage::run_triage,
            triage::stop_triage,
            triage::triage_resume_command,
            triage::delete_triage_file,
            triage::get_triage_site,
            triage::get_triage_sites_summary,
            triage::delete_triage_site,
            triage::delete_all_triage_sites,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
