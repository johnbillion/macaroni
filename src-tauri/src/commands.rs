use crate::credentials::{CredentialStore, Credentials};
use crate::error::{AppError, AppResult};
use crate::hackerone::{
    AssetRef, HackerOneApi, InboxRef, Organization, Program, ProgramTeam, ReportDetail,
};
use crate::local_db::{
    DiscussionItem, LocalQuery, ReportListItem, ReportStore, report_id_term, summary_from_detail,
};
use crate::settings::{Settings, SettingsStore};
use crate::triage::TriagePids;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::State;

pub struct AppContext {
    pub creds: Arc<dyn CredentialStore>,
    pub api: Arc<dyn HackerOneApi>,
    pub reports: Arc<dyn ReportStore>,
    pub settings: Arc<dyn SettingsStore>,
    pub triage_pids: TriagePids,
    // Guards the background report sync so overlapping `start_report_sync` calls no-op.
    pub sync_running: Arc<AtomicBool>,
    // Set to ask an in-flight sync to stop before its next write. Cleared when a sync starts.
    pub sync_cancel: Arc<AtomicBool>,
}

#[derive(serde::Serialize)]
pub struct CredentialsStatus {
    pub has_credentials: bool,
    pub username: Option<String>,
}

#[tauri::command]
pub async fn credentials_status(ctx: State<'_, AppContext>) -> AppResult<CredentialsStatus> {
    let loaded = ctx.creds.load()?;
    Ok(CredentialsStatus {
        has_credentials: loaded.is_some(),
        username: loaded.map(|c| c.username.clone()),
    })
}

#[tauri::command]
pub async fn credentials_save(
    ctx: State<'_, AppContext>,
    username: String,
    token: String,
) -> AppResult<()> {
    let creds = Credentials { username, token };
    ctx.creds.save(&creds)?;
    if let Err(e) = ctx.api.validate().await {
        let _ = ctx.creds.clear();
        return Err(match e {
            AppError::Unauthorized { .. } => AppError::Unauthorized {
                message: "Invalid username or token".into(),
            },
            other => other,
        });
    }
    Ok(())
}

// Forget the API credentials, optionally deleting the local mirror on the way out. The keychain
// item itself survives either way — it also holds the database key (see `credentials::KeyringStore`).
#[tauri::command]
pub async fn log_out(ctx: State<'_, AppContext>, delete_database: bool) -> AppResult<()> {
    // Cancel the sync before clearing the credentials it's using: a run that already has a
    // response in hand would otherwise write those reports back after the wipe.
    ctx.sync_cancel.store(true, Ordering::SeqCst);
    ctx.creds.clear()?;
    if delete_database {
        wait_for_sync_to_stop(&ctx.sync_running).await;
        ctx.reports.wipe()?;
    }
    Ok(())
}

// Give a cancelled sync a moment to unwind so the wipe is the last write. With the credentials
// gone every further request fails immediately, so this resolves as soon as the in-flight ones
// land; the cap keeps a wedged request from blocking the wipe indefinitely (the cancel flag
// still stops such a run from writing).
async fn wait_for_sync_to_stop(running: &AtomicBool) {
    const POLL_MS: u64 = 50;
    const MAX_WAIT_MS: u64 = 5_000;
    let mut waited = 0;
    while running.load(Ordering::SeqCst) && waited < MAX_WAIT_MS {
        tokio::time::sleep(std::time::Duration::from_millis(POLL_MS)).await;
        waited += POLL_MS;
    }
}

#[tauri::command]
pub async fn list_organizations(ctx: State<'_, AppContext>) -> AppResult<Vec<Organization>> {
    ctx.api.list_organizations().await
}

#[tauri::command]
pub async fn list_programs(ctx: State<'_, AppContext>, org_id: String) -> AppResult<Vec<Program>> {
    ctx.api.list_programs(&org_id).await
}

#[tauri::command]
pub async fn list_program_members(
    ctx: State<'_, AppContext>,
    program_handle: String,
    program_id: String,
) -> AppResult<ProgramTeam> {
    let members = ctx.api.list_program_members(&program_id).await?;
    let current_ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let member_ids = ctx
        .reports
        .record_team_member_ids(&program_handle, &current_ids)?;
    Ok(ProgramTeam {
        members,
        member_ids,
    })
}

// Query the local SQLite mirror. This is the app's primary report source — the frontend never
// lists reports from the HackerOne API directly anymore; the background sync (see `sync.rs`)
// keeps the mirror current. Returns every matching report (no pagination).
#[tauri::command]
pub async fn query_reports(
    ctx: State<'_, AppContext>,
    query: LocalQuery,
) -> AppResult<Vec<ReportListItem>> {
    let query = LocalQuery {
        triage_bot_actor: ctx.settings.load()?.triage_bot_actor,
        ..query
    };
    let hits = ctx.reports.query(&query)?;
    let Some(id) = query.keyword.as_deref().and_then(report_id_term) else {
        return Ok(hits);
    };
    if !hits.is_empty() {
        return Ok(hits);
    }
    fetch_unmirrored_report(
        &*ctx.api,
        &*ctx.reports,
        &query.program_handle,
        id,
        query.triage_bot_actor.clone(),
    )
    .await
}

// A report-number search that misses the mirror asks HackerOne for the report: the backfill may
// not have reached it yet. A hit is written through under the program and re-read so its row is
// built the same way as any other. A report filed to a different program isn't this inbox's,
// so it's neither stored nor shown; a 404 is an ordinary empty result rather than an error.
async fn fetch_unmirrored_report(
    api: &dyn HackerOneApi,
    store: &dyn ReportStore,
    program_handle: &str,
    id: &str,
    triage_bot_actor: Option<String>,
) -> AppResult<Vec<ReportListItem>> {
    let detail = match api.get_report(id).await {
        Ok(detail) => detail,
        Err(AppError::NotFound { .. }) => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    if detail
        .program_handle
        .as_deref()
        .is_some_and(|h| h != program_handle)
    {
        return Ok(vec![]);
    }
    store.upsert_summaries(program_handle, &[summary_from_detail(&detail)])?;
    store.upsert_detail(&detail)?;
    crate::attachments::probe_images(store, &detail).await;
    store.query(&LocalQuery {
        program_handle: program_handle.to_string(),
        keyword: Some(id.to_string()),
        triage_bot_actor,
        ..Default::default()
    })
}

// The newest comments and notable events (triage, closure, bounties, disclosure, …) across a
// program's synced reports, for the discussion view. Fully derived from the activities already
// mirrored in each report's detail blob — nothing is fetched from HackerOne or stored for it.
// Capped by `limit`: it's a recent-activity feed, not an archive.
#[tauri::command]
pub async fn query_discussion(
    ctx: State<'_, AppContext>,
    program_handle: String,
    limit: i64,
    team_member_ids: Vec<String>,
    hide_triage_bot: bool,
) -> AppResult<Vec<DiscussionItem>> {
    let bot = if hide_triage_bot {
        ctx.settings.load()?.triage_bot_actor
    } else {
        None
    };
    ctx.reports
        .recent_discussion(&program_handle, limit, &team_member_ids, bot.as_deref())
}

// Distinct inboxes seen across all reports synced for a program, for the sidebar inbox filter.
// HackerOne has no endpoint to enumerate a program's inboxes, so the set is derived locally.
#[tauri::command]
pub async fn list_inboxes(
    ctx: State<'_, AppContext>,
    program_handle: String,
) -> AppResult<Vec<InboxRef>> {
    ctx.reports.distinct_inboxes(&program_handle)
}

// The states a program's synced reports are in, so the sidebar state filter can hide the rest.
#[tauri::command]
pub async fn list_local_states(
    ctx: State<'_, AppContext>,
    program_handle: String,
) -> AppResult<Vec<String>> {
    ctx.reports.distinct_states(&program_handle)
}

// The assets a program's synced reports are filed against, for the sidebar asset filter. Derived
// locally rather than from the organization's assets endpoint, whose asset ids don't match the
// structured scope ids that reports carry.
#[tauri::command]
pub async fn list_local_assets(
    ctx: State<'_, AppContext>,
    program_handle: String,
) -> AppResult<Vec<AssetRef>> {
    ctx.reports.distinct_assets(&program_handle)
}

// Program handles already mirrored into the local DB. The frontend calls this at launch so it can
// select the program and query reports off the mirror without waiting for `list_programs` (and the
// organizations call before it) to come back from HackerOne.
#[tauri::command]
pub async fn list_local_programs(ctx: State<'_, AppContext>) -> AppResult<Vec<String>> {
    ctx.reports.distinct_program_handles()
}

// Total reports mirrored locally for a program, for the Topbar's idle "N synced" indicator.
#[tauri::command]
pub async fn synced_report_count(
    ctx: State<'_, AppContext>,
    program_handle: String,
) -> AppResult<i64> {
    ctx.reports.count_reports(&program_handle)
}

// Kick off (or resume) the background sync for a program. Idempotent — a no-op if a sync is
// already in flight. Progress is reported via the `sync:status` and `sync:changed` events.
#[tauri::command]
pub async fn start_report_sync(
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
    program_handle: String,
) -> AppResult<()> {
    record_triage_bot_accounts(&*ctx.settings, &*ctx.reports);
    let api = ctx.api.clone();
    let store = ctx.reports.clone();
    let running = ctx.sync_running.clone();
    let cancel = ctx.sync_cancel.clone();
    tokio::spawn(async move {
        crate::sync::run_sync(app, api, store, running, cancel, program_handle).await;
    });
    Ok(())
}

// Fetch a report's full detail from the HackerOne API and write it through to the local DB so
// the mirror stays current. Used for the initial detail load and the background poll of the
// selected report.
#[tauri::command]
pub async fn get_report(ctx: State<'_, AppContext>, report_id: String) -> AppResult<ReportDetail> {
    let mut detail = ctx.api.get_report(&report_id).await?;
    // Best-effort persistence — a DB hiccup shouldn't block showing the freshly fetched report.
    let _ = ctx.reports.upsert_detail(&detail);
    // Sizes are probed before the detail is returned so a report viewed before the sync reaches
    // it still renders its images with their boxes reserved.
    crate::attachments::probe_images(&*ctx.reports, &detail).await;
    let _ = crate::attachments::apply_dimensions(&*ctx.reports, &mut detail);
    Ok(detail)
}

// The macOS system accent colour, resolved to a hex value plus a contrasting foreground, for the
// frontend to feed into its `--accent` / `--on-accent` CSS variables. Synchronous — it hops onto
// the main thread internally to read `NSColor.controlAccentColor` correctly.
#[tauri::command]
pub fn get_accent_color(app: tauri::AppHandle) -> crate::appearance::AccentColor {
    crate::appearance::accent_color(&app)
}

// The locally-cached full detail for a report, if the sync has fetched it. Lets the detail pane
// render activities/attachments instantly from the DB before (or without) a network round-trip.
#[tauri::command]
pub async fn get_cached_report(
    ctx: State<'_, AppContext>,
    report_id: String,
) -> AppResult<Option<ReportDetail>> {
    ctx.reports.get_detail(&report_id)
}

#[derive(serde::Serialize)]
pub struct ReportStateEntry {
    pub id: String,
    pub state: String,
}

// The current state of each of `report_ids` that is mirrored locally, for the status pill on
// inline `#<id>` report references. Unknown ids are simply absent.
#[tauri::command]
pub async fn list_report_states(
    ctx: State<'_, AppContext>,
    report_ids: Vec<String>,
) -> AppResult<Vec<ReportStateEntry>> {
    let refs: Vec<&str> = report_ids.iter().map(String::as_str).collect();
    let rows = ctx.reports.list_report_states(&refs)?;
    Ok(rows
        .into_iter()
        .map(|(id, state)| ReportStateEntry { id, state })
        .collect())
}

#[tauri::command]
pub async fn get_settings(ctx: State<'_, AppContext>) -> AppResult<Settings> {
    ctx.settings.load()
}

// Best-effort: without it the bot is still recognised by its current username.
pub fn record_triage_bot_accounts(settings: &dyn SettingsStore, reports: &dyn ReportStore) {
    let recorded = settings.load().and_then(|s| match s.triage_bot_actor {
        Some(username) => reports.record_triage_bot_accounts(&username),
        None => Ok(()),
    });
    if let Err(e) = recorded {
        log::error!("couldn't record the triage bot's accounts: {e}");
    }
}

// An empty/whitespace string (or null) clears it, which hides the triage bot's verdicts.
#[tauri::command]
pub async fn set_triage_bot_actor(
    ctx: State<'_, AppContext>,
    actor: Option<String>,
) -> AppResult<Settings> {
    let mut settings = ctx.settings.load()?;
    settings.triage_bot_actor = actor.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    ctx.settings.save(&settings)?;
    record_triage_bot_accounts(&*ctx.settings, &*ctx.reports);
    Ok(settings)
}

// Show a native save-file dialog for an attachment and, if the user confirms a path,
// fetch the bytes from the (presigned) URL on the Rust side and write them to disk.
// Returns true if a file was written, false if the user cancelled.
#[tauri::command]
pub async fn save_attachment(
    app: tauri::AppHandle,
    url: String,
    suggested_filename: String,
) -> AppResult<bool> {
    use tauri_plugin_dialog::DialogExt;

    #[cfg(debug_assertions)]
    println!("[attachments] save dialog for {suggested_filename}");

    let path = app
        .dialog()
        .file()
        .set_file_name(&suggested_filename)
        .blocking_save_file();
    let Some(path) = path else {
        return Ok(false);
    };
    let path = path.into_path().map_err(AppError::other)?;

    #[cfg(debug_assertions)]
    println!("[attachments] GET {url}");
    let res = reqwest::get(&url).await?;
    let status = res.status();
    if !status.is_success() {
        let body = res.text().await.unwrap_or_default();
        return Err(AppError::from_status(status.as_u16(), &body));
    }
    let bytes = res.bytes().await?;
    std::fs::write(&path, &bytes).map_err(AppError::other)?;
    Ok(true)
}

// Show a native save-file dialog for arbitrary text content and, if the user confirms a path,
// write the text to disk. Returns true if a file was written, false if the user cancelled.
#[tauri::command]
pub async fn save_text_file(
    app: tauri::AppHandle,
    contents: String,
    suggested_filename: String,
) -> AppResult<bool> {
    use tauri_plugin_dialog::DialogExt;

    #[cfg(debug_assertions)]
    println!("[save] save dialog for {suggested_filename}");

    let path = app
        .dialog()
        .file()
        .set_file_name(&suggested_filename)
        .blocking_save_file();
    let Some(path) = path else {
        return Ok(false);
    };
    let path = path.into_path().map_err(AppError::other)?;

    std::fs::write(&path, contents.as_bytes()).map_err(AppError::other)?;
    Ok(true)
}

// A single named text document destined for a zip archive built by `save_zip_file`.
#[derive(serde::Deserialize)]
pub struct ZipEntry {
    pub filename: String,
    pub contents: String,
}

// Show a native save-file dialog and, if the user confirms a path, write the given named text
// documents into a single deflate-compressed zip archive at that path. Returns true if a file
// was written, false if the user cancelled.
#[tauri::command]
pub async fn save_zip_file(
    app: tauri::AppHandle,
    entries: Vec<ZipEntry>,
    suggested_filename: String,
) -> AppResult<bool> {
    use std::io::Write as _;
    use tauri_plugin_dialog::DialogExt;

    #[cfg(debug_assertions)]
    println!(
        "[save] zip save dialog for {suggested_filename} ({} entries)",
        entries.len()
    );

    let path = app
        .dialog()
        .file()
        .set_file_name(&suggested_filename)
        .blocking_save_file();
    let Some(path) = path else {
        return Ok(false);
    };
    let path = path.into_path().map_err(AppError::other)?;

    let mut cursor = std::io::Cursor::new(Vec::<u8>::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for entry in &entries {
            zip.start_file(&entry.filename, options)
                .map_err(AppError::other)?;
            zip.write_all(entry.contents.as_bytes())
                .map_err(AppError::other)?;
        }
        zip.finish().map_err(AppError::other)?;
    }

    std::fs::write(&path, cursor.into_inner()).map_err(AppError::other)?;
    Ok(true)
}

#[cfg(test)]
mod report_lookup_tests {
    use super::*;
    use crate::hackerone::{ReportPage, ReportQuery, TeamMember, UserRef};
    use crate::local_db::SqliteStore;

    // Serves one report by id; everything else is a 404.
    struct OneReportApi(ReportDetail);

    #[async_trait::async_trait]
    impl HackerOneApi for OneReportApi {
        async fn validate(&self) -> AppResult<()> {
            Ok(())
        }
        async fn list_organizations(&self) -> AppResult<Vec<Organization>> {
            Ok(vec![])
        }
        async fn list_programs(&self, _org_id: &str) -> AppResult<Vec<Program>> {
            Ok(vec![])
        }
        async fn list_program_members(&self, _program_id: &str) -> AppResult<Vec<TeamMember>> {
            Ok(vec![])
        }
        async fn list_reports(&self, _query: ReportQuery) -> AppResult<ReportPage> {
            Ok(ReportPage {
                items: vec![],
                next_cursor: None,
            })
        }
        async fn get_report(&self, report_id: &str) -> AppResult<ReportDetail> {
            if report_id == self.0.id {
                Ok(self.0.clone())
            } else {
                Err(AppError::NotFound {
                    message: report_id.into(),
                })
            }
        }
    }

    fn detail(id: &str, program_handle: Option<&str>) -> ReportDetail {
        ReportDetail {
            id: id.into(),
            program_handle: program_handle.map(String::from),
            title: "Stored XSS".into(),
            state: "new".into(),
            main_state: "open".into(),
            severity_rating: Some("high".into()),
            created_at: "2024-01-01T00:00:00.000Z".into(),
            vulnerability_information: "body".into(),
            issue_tracker_reference_id: None,
            issue_tracker_reference_url: None,
            reporter: UserRef {
                id: "u1".into(),
                username: "alice".into(),
                name: None,
                profile_picture_url: None,
                user_type: None,
            },
            weakness: None,
            asset: None,
            inboxes: vec![],
            cve_ids: None,
            activities: vec![],
            attachments: vec![],
        }
    }

    #[tokio::test]
    async fn missing_report_is_fetched_and_mirrored() {
        let store = SqliteStore::in_memory();
        let api = OneReportApi(detail("31337", Some("wp")));

        let hits = fetch_unmirrored_report(&api, &store, "wp", "31337", None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].summary.title, "Stored XSS");
        assert!(store.get_detail("31337").unwrap().is_some());
        assert_eq!(store.count_reports("wp").unwrap(), 1);
    }

    #[tokio::test]
    async fn unknown_report_is_an_empty_result() {
        let store = SqliteStore::in_memory();
        let api = OneReportApi(detail("31337", Some("wp")));

        let hits = fetch_unmirrored_report(&api, &store, "wp", "999", None)
            .await
            .unwrap();
        assert!(hits.is_empty());
        assert_eq!(store.count_reports("wp").unwrap(), 0);
    }

    #[tokio::test]
    async fn another_programs_report_is_not_filed_here() {
        let store = SqliteStore::in_memory();
        let api = OneReportApi(detail("31337", Some("elsewhere")));

        let hits = fetch_unmirrored_report(&api, &store, "wp", "31337", None)
            .await
            .unwrap();
        assert!(hits.is_empty());
        assert_eq!(store.count_reports("wp").unwrap(), 0);
        assert!(store.get_detail("31337").unwrap().is_none());
    }
}
