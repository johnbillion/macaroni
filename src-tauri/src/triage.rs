// AI-assisted triage: runs `claude` against a report on a fresh WordPress Playground site (see
// `playground.rs`), streams its events to the frontend, and stores the parsed verdict.

use crate::commands::AppContext;
use crate::error::{AppError, AppResult};
use crate::local_db::TriageRecord;
use crate::playground::{Toolchain, WpChannel};
use crate::settings::{DEFAULT_TRIAGE_PROMPT, Settings};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager, State};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

// PIDs of in-flight triage processes, keyed by report id, so `stop_triage` can signal the right
// one. During setup the entry is npm or the Playground server; once claude starts, it's claude.
pub type TriagePids = Arc<Mutex<HashMap<String, u32>>>;

// Removes a report's PID from the map on every exit path (Ok, Err, panic) from `run_triage`.
// Without it, an early return would leave a stale entry and `stop_triage` would later signal an
// unrelated process.
struct PidGuard {
    pids: TriagePids,
    report_id: String,
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Ok(mut m) = self.pids.lock() {
            m.remove(&self.report_id);
        }
    }
}

#[tauri::command]
pub async fn get_triage(
    ctx: State<'_, AppContext>,
    report_id: String,
) -> AppResult<Option<TriageRecord>> {
    ctx.reports.get_triage(&report_id)
}

#[derive(serde::Serialize)]
pub struct TriageValidityEntry {
    pub id: String,
    pub validity: Option<String>,
}

#[tauri::command]
pub async fn list_triage_validity(
    ctx: State<'_, AppContext>,
    report_ids: Vec<String>,
) -> AppResult<Vec<TriageValidityEntry>> {
    let refs: Vec<&str> = report_ids.iter().map(String::as_str).collect();
    let rows = ctx.reports.list_triage_validity(&refs)?;
    Ok(rows
        .into_iter()
        .map(|(id, validity)| TriageValidityEntry { id, validity })
        .collect())
}

fn assemble_triage_prompt(template: &str, report_title: &str, report_body: &str) -> String {
    format!("{template}\n\n# {report_title}\n\n{report_body}")
}

#[tauri::command]
pub async fn get_triage_prompt(
    ctx: State<'_, AppContext>,
    report_title: String,
    report_body: String,
) -> AppResult<String> {
    let settings = ctx.settings.load()?;
    Ok(assemble_triage_prompt(
        settings.triage_prompt(),
        &report_title,
        &report_body,
    ))
}

#[tauri::command]
pub async fn get_default_triage_prompt() -> AppResult<String> {
    Ok(DEFAULT_TRIAGE_PROMPT.to_owned())
}

// An empty/whitespace string (or null) clears the override so the shipped default applies again.
#[tauri::command]
pub async fn set_triage_prompt(
    ctx: State<'_, AppContext>,
    prompt: Option<String>,
) -> AppResult<Settings> {
    let mut settings = ctx.settings.load()?;
    settings.triage_prompt = prompt.filter(|s| !s.trim().is_empty());
    ctx.settings.save(&settings)?;
    Ok(settings)
}

// Record that the user has seen the data-training notice shown before their first triage run.
// One-way — nothing clears it short of editing the settings file.
#[tauri::command]
pub async fn acknowledge_ai_notice(ctx: State<'_, AppContext>) -> AppResult<Settings> {
    let mut settings = ctx.settings.load()?;
    settings.ai_notice_acknowledged = true;
    ctx.settings.save(&settings)?;
    Ok(settings)
}

// A GUI app inherits a minimal PATH, so the usual install locations for `claude`, `node` and
// `npm` go ahead of whatever it does have.
fn tool_search_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs = vec![
        format!("{home}/.local/bin"),
        format!("{home}/.claude/local"),
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
        "/usr/bin".to_string(),
        "/bin".to_string(),
    ];
    if let Ok(inherited) = std::env::var("PATH") {
        dirs.extend(inherited.split(':').map(str::to_string));
    }
    dirs.join(":")
}

// Absolute path to a command such as `claude` or `npm`. Resolving it ourselves rather than relying
// on the child's PATH lookup means a missing install produces an error naming where we looked,
// instead of a bare "No such file or directory" from spawn.
fn find_binary(name: &str) -> AppResult<PathBuf> {
    let search_path = tool_search_path();
    for dir in search_path.split(':').filter(|d| !d.is_empty()) {
        let candidate = Path::new(dir).join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(AppError::other(format!(
        "Could not find the `{name}` command. Looked in: {search_path}"
    )))
}

fn playground_toolchain(app: &tauri::AppHandle) -> AppResult<Toolchain> {
    let data_dir = app.path().app_data_dir().map_err(AppError::other)?;
    Ok(Toolchain::new(data_dir.join("playground")))
}

// Scan `s` for balanced `{ … }` substrings and return the first one that parses as JSON
// and contains a `summary` field. Aware of string literals and `\` escapes so a `"}"`
// inside a JSON string doesn't fool the depth counter.
fn extract_triage_json(s: &str) -> Option<serde_json::Value> {
    let bytes = s.as_bytes();
    for start in 0..bytes.len() {
        if bytes[start] != b'{' {
            continue;
        }
        let mut depth: i32 = 0;
        let mut in_string = false;
        let mut escape = false;
        for end in start..bytes.len() {
            let c = bytes[end];
            if escape {
                escape = false;
                continue;
            }
            if c == b'\\' && in_string {
                escape = true;
                continue;
            }
            if c == b'"' {
                in_string = !in_string;
                continue;
            }
            if in_string {
                continue;
            }
            match c {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        let candidate = &s[start..=end];
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(candidate)
                            && v.get("summary").is_some()
                        {
                            return Some(v);
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    None
}

// Try to interpret claude's final result text as the structured JSON we asked for in the
// prompt: `{"validity": "valid|partially-valid|invalid|indeterminate", "summary": "...",
// "new_files": ["..."]}`. We don't require the JSON to be the *entire* response — claude
// often wraps it in prose or fences despite being told not to — so we scan for the first
// embedded object that has the right shape. Falls back to the raw text with no validity and
// no files when nothing parses. `new_files` is optional and defaults to empty.
fn parse_triage_result(raw: &str) -> (String, Option<String>, Vec<String>) {
    if let Some(value) = extract_triage_json(raw)
        && let Some(summary) = value.get("summary").and_then(|v| v.as_str())
    {
        let validity = value
            .get("validity")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_lowercase())
            .filter(|v| {
                matches!(
                    v.as_str(),
                    "valid" | "partially-valid" | "invalid" | "indeterminate"
                )
            });
        let new_files = value
            .get("new_files")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        return (summary.to_owned(), validity, new_files);
    }
    (raw.to_owned(), None, Vec::new())
}

#[tauri::command]
pub async fn run_triage(
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
    report_id: String,
    prompt: String,
    wp_version: WpChannel,
) -> AppResult<TriageRecord> {
    let event_name = format!("triage:event:{report_id}");
    let _guard = PidGuard {
        pids: ctx.triage_pids.clone(),
        report_id: report_id.clone(),
    };
    // Setup runs npm and the Playground server before claude starts, so registering each of
    // their PIDs lets STOP cut a slow download short too.
    let register = |pid: u32| {
        ctx.triage_pids
            .lock()
            .unwrap()
            .insert(report_id.clone(), pid);
    };
    let status = |text: &str| {
        let _ = app.emit(
            &event_name,
            serde_json::json!({ "type": "system", "subtype": "status", "status": text }),
        );
    };

    let claude = find_binary("claude")?;
    let path_env = tool_search_path();
    let toolchain = playground_toolchain(&app)?;
    toolchain
        .ensure_installed(&find_binary("npm")?, &path_env, &status, &register)
        .await?;
    let site = toolchain
        .start_site(&report_id, wp_version, &path_env, &status, &register)
        .await?;
    status(&format!("Site ready at {}", site.url()));
    let prompt = format!("{}\n\n{prompt}", site.environment_notes());

    // `--permission-mode auto` overrides whatever `defaultMode` the working directory's settings ask for.
    let mut child = tokio::process::Command::new(claude)
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "auto",
        ])
        .current_dir(&site.dir)
        .env("PATH", &path_env)
        .env("PLAYWRIGHT_MCP_HEADLESS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::other(format!("failed to spawn claude: {e}")))?;

    // Register the PID before any await so a STOP issued in the very first moment after
    // spawn signals claude rather than the server. The guard removes it on every exit path.
    if let Some(pid) = child.id() {
        register(pid);
    }

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AppError::other("failed to open claude stdin"))?;
    stdin
        .write_all(prompt.as_bytes())
        .await
        .map_err(AppError::other)?;
    stdin.shutdown().await.map_err(AppError::other)?;
    drop(stdin);

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::other("failed to open claude stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::other("failed to open claude stderr"))?;

    // Drain stderr in the background — keep the buffer empty so the process doesn't block
    // on a full pipe, and surface anything claude says if the run fails.
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = BufReader::new(stderr).read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut final_result: Option<String> = None;
    // Every stream-json event carries the session id (the `init` event first). Recording it lets
    // the UI offer a `claude --resume` command — the interactive resume picker hides sessions
    // started with `-p`, so without the id these runs are effectively unreachable.
    let mut session_id: Option<String> = None;

    let mut lines = BufReader::new(stdout).lines();
    while let Some(line) = lines.next_line().await.map_err(AppError::other)? {
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            // Forward as a raw line so the UI can still show it for debugging.
            let _ = app.emit(
                &event_name,
                serde_json::json!({ "type": "raw", "line": line }),
            );
            continue;
        };
        // Capture the final result before forwarding so the UI sees it land in the same event
        // stream it's been showing.
        if value.get("type").and_then(|v| v.as_str()) == Some("result")
            && let Some(text) = value.get("result").and_then(|v| v.as_str())
        {
            final_result = Some(text.to_string());
        }
        if session_id.is_none()
            && let Some(sid) = value.get("session_id").and_then(|v| v.as_str())
        {
            session_id = Some(sid.to_string());
        }
        let _ = app.emit(&event_name, &value);
    }

    let exit = child.wait().await.map_err(AppError::other)?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !exit.success() {
        return Err(AppError::other(format!(
            "claude exited with status {exit}: {}",
            stderr_text.trim()
        )));
    }

    let raw = final_result
        .ok_or_else(|| AppError::other("claude finished without emitting a result event"))?;
    let (summary, validity, new_files) = parse_triage_result(&raw);
    ctx.reports.set_triage(
        &report_id,
        &summary,
        validity.as_deref(),
        &new_files,
        session_id.as_deref(),
    )?;
    Ok(TriageRecord {
        summary,
        validity,
        new_files,
        session_id,
    })
}

#[tauri::command]
pub async fn stop_triage(ctx: State<'_, AppContext>, report_id: String) -> AppResult<bool> {
    let pid = ctx.triage_pids.lock().unwrap().get(&report_id).copied();
    let Some(pid) = pid else {
        return Ok(false);
    };
    // SIGTERM lets claude shut down cleanly; the run_triage loop hits EOF on stdout, wait()
    // returns a non-zero status, and the frontend gets a normal TRIAGE_RUN_FAILED.
    let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    Ok(rc == 0)
}

// The shell command that reopens a triage run's claude session, ready to paste into a terminal.
// `claude --resume` only finds sessions belonging to the current directory, so it has to cd to the
// report's Playground site first. The site's server isn't running by then; the environment notes
// tell the agent to start it with `./serve`.
#[tauri::command]
pub async fn triage_resume_command(
    app: tauri::AppHandle,
    report_id: String,
    session_id: String,
) -> AppResult<String> {
    let dir = playground_toolchain(&app)?.site_dir(&report_id)?;
    if !dir.is_dir() {
        return Err(AppError::other("This triage's site has been deleted."));
    }
    let dir = shlex::try_quote(&dir.to_string_lossy())
        .map_err(AppError::other)?
        .into_owned();
    let session = shlex::try_quote(&session_id).map_err(AppError::other)?;
    Ok(format!("cd {dir} && claude --resume {session}"))
}

// Delete one of the files claude wrote during a report's triage run, then drop it from the
// stored new-files list. Returns the remaining files. The path must be one of the report's
// recorded new files — we refuse to delete arbitrary paths the frontend hasn't been told about.
// A file that's already gone from disk is treated as success (it's still removed from the list).
#[tauri::command]
pub async fn delete_triage_file(
    ctx: State<'_, AppContext>,
    report_id: String,
    path: String,
) -> AppResult<Vec<String>> {
    let record = ctx
        .reports
        .get_triage(&report_id)?
        .ok_or_else(|| AppError::other("No triage record found for this report"))?;

    if !record.new_files.iter().any(|f| f == &path) {
        return Err(AppError::other(
            "That file is not one of this report's triage files",
        ));
    }

    match std::fs::remove_file(&path) {
        Ok(()) => {}
        // Already gone — fall through and prune it from the list anyway.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(AppError::other(format!("Failed to delete {path}: {e}"))),
    }

    let remaining: Vec<String> = record
        .new_files
        .into_iter()
        .filter(|f| f != &path)
        .collect();
    ctx.reports.set_triage_new_files(&report_id, &remaining)?;
    Ok(remaining)
}

#[derive(serde::Serialize)]
pub struct TriageSite {
    pub path: String,
    pub size: String,
}

// The report's Playground site, or None if it has never run or has been deleted.
#[tauri::command]
pub async fn get_triage_site(
    app: tauri::AppHandle,
    report_id: String,
) -> AppResult<Option<TriageSite>> {
    let toolchain = playground_toolchain(&app)?;
    let Some(bytes) = toolchain.site_size(&report_id)? else {
        return Ok(None);
    };
    Ok(Some(TriageSite {
        path: toolchain.site_dir(&report_id)?.display().to_string(),
        size: format_bytes(bytes),
    }))
}

#[derive(serde::Serialize)]
pub struct TriageSitesSummary {
    pub count: usize,
    pub size: String,
}

#[tauri::command]
pub async fn get_triage_sites_summary(app: tauri::AppHandle) -> AppResult<TriageSitesSummary> {
    let toolchain = playground_toolchain(&app)?;
    let ids = toolchain.site_ids();
    let mut bytes = 0;
    for id in &ids {
        bytes += toolchain.site_size(id)?.unwrap_or(0);
    }
    Ok(TriageSitesSummary {
        count: ids.len(),
        size: format_bytes(bytes),
    })
}

// Drops the files that lived in a deleted site from the report's triage record. Returns the
// files left, or None when the report has no triage record.
fn forget_site_files(
    ctx: &AppContext,
    report_id: &str,
    site_dir: &Path,
) -> AppResult<Option<Vec<String>>> {
    let Some(record) = ctx.reports.get_triage(report_id)? else {
        return Ok(None);
    };
    let remaining: Vec<String> = record
        .new_files
        .iter()
        .filter(|f| !Path::new(f).starts_with(site_dir))
        .cloned()
        .collect();
    if remaining.len() != record.new_files.len() {
        ctx.reports.set_triage_new_files(report_id, &remaining)?;
    }
    Ok(Some(remaining))
}

// Deletes one report's Playground site. Returns the triage's remaining new files.
#[tauri::command]
pub async fn delete_triage_site(
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
    report_id: String,
) -> AppResult<Vec<String>> {
    if ctx.triage_pids.lock().unwrap().contains_key(&report_id) {
        return Err(AppError::other(
            "This report's triage is running. Stop it before deleting its site.",
        ));
    }
    let toolchain = playground_toolchain(&app)?;
    toolchain.delete_site(&report_id)?;
    Ok(forget_site_files(&ctx, &report_id, &toolchain.site_dir(&report_id)?)?.unwrap_or_default())
}

#[derive(serde::Serialize)]
pub struct TriageFilesUpdate {
    pub report_id: String,
    pub new_files: Vec<String>,
}

// Deletes every Playground site except those of running triages, after a native confirmation.
// Returns None if the user cancelled, otherwise the new-files list of each affected triage.
#[tauri::command]
pub async fn delete_all_triage_sites(
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> AppResult<Option<Vec<TriageFilesUpdate>>> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

    let toolchain = playground_toolchain(&app)?;
    let running: Vec<String> = ctx.triage_pids.lock().unwrap().keys().cloned().collect();
    let ids: Vec<String> = toolchain
        .site_ids()
        .into_iter()
        .filter(|id| !running.contains(id))
        .collect();
    if ids.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let mut bytes = 0;
    for id in &ids {
        bytes += toolchain.site_size(id)?.unwrap_or(0);
    }

    let sites = if ids.len() == 1 { "site" } else { "sites" };
    let confirmed = app
        .dialog()
        .message(format!(
            "This deletes {} WordPress Playground {sites} ({}), along with the files triage runs created in them and the ability to resume those sessions. Sites of running triages are kept.",
            ids.len(),
            format_bytes(bytes),
        ))
        .title(format!("Delete all triage {sites}?"))
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Delete".into(),
            "Cancel".into(),
        ))
        .blocking_show();
    if !confirmed {
        return Ok(None);
    }

    let mut updates = Vec::new();
    for id in ids {
        toolchain.delete_site(&id)?;
        if let Some(new_files) = forget_site_files(&ctx, &id, &toolchain.site_dir(&id)?)? {
            updates.push(TriageFilesUpdate {
                report_id: id,
                new_files,
            });
        }
    }
    Ok(Some(updates))
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["bytes", "KB", "MB", "GB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1000.0 && unit < UNITS.len() - 1 {
        size /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_response_is_json() {
        let raw = "{\"validity\":\"valid\",\"summary\":\"## Overview\\n\\nDetails\"}";
        let (summary, validity, new_files) = parse_triage_result(raw);
        assert_eq!(summary, "## Overview\n\nDetails");
        assert_eq!(validity.as_deref(), Some("valid"));
        assert!(new_files.is_empty());
    }

    #[test]
    fn json_embedded_after_prose() {
        let raw = "Some commentary above.\n\n{\"validity\":\"invalid\",\"summary\":\"## Why\\n\\nReason\"}";
        let (summary, validity, _) = parse_triage_result(raw);
        assert_eq!(summary, "## Why\n\nReason");
        assert_eq!(validity.as_deref(), Some("invalid"));
    }

    #[test]
    fn json_wrapped_in_code_fence() {
        let raw = "```json\n{\"validity\":\"partially-valid\",\"summary\":\"Notes\"}\n```";
        let (summary, validity, _) = parse_triage_result(raw);
        assert_eq!(summary, "Notes");
        assert_eq!(validity.as_deref(), Some("partially-valid"));
    }

    #[test]
    fn unknown_validity_dropped() {
        let raw = "{\"validity\":\"maybe\",\"summary\":\"text\"}";
        let (summary, validity, _) = parse_triage_result(raw);
        assert_eq!(summary, "text");
        assert_eq!(validity, None);
    }

    #[test]
    fn no_json_falls_back_to_raw() {
        let raw = "Plain markdown with no JSON.";
        let (summary, validity, new_files) = parse_triage_result(raw);
        assert_eq!(summary, raw);
        assert_eq!(validity, None);
        assert!(new_files.is_empty());
    }

    #[test]
    fn brace_inside_string_does_not_confuse_scanner() {
        let raw = "{\"validity\":\"valid\",\"summary\":\"contains } and { inside\"}";
        let (summary, validity, _) = parse_triage_result(raw);
        assert_eq!(summary, "contains } and { inside");
        assert_eq!(validity.as_deref(), Some("valid"));
    }

    #[test]
    fn new_files_parsed_and_blanks_dropped() {
        let raw = "{\"validity\":\"valid\",\"summary\":\"s\",\"new_files\":[\"/tmp/a.php\",\"  \",\"/tmp/b.txt\"]}";
        let (_, _, new_files) = parse_triage_result(raw);
        assert_eq!(
            new_files,
            vec!["/tmp/a.php".to_string(), "/tmp/b.txt".to_string()]
        );
    }

    #[test]
    fn new_files_absent_is_empty() {
        let raw = "{\"validity\":\"valid\",\"summary\":\"s\"}";
        let (_, _, new_files) = parse_triage_result(raw);
        assert!(new_files.is_empty());
    }

    #[test]
    fn prompt_uses_the_supplied_template() {
        let assembled = assemble_triage_prompt("Custom instructions", "A title", "A body");
        assert_eq!(assembled, "Custom instructions\n\n# A title\n\nA body");
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_bytes(0), "0 bytes");
        assert_eq!(format_bytes(999), "999 bytes");
        assert_eq!(format_bytes(1_500), "1.5 KB");
        assert_eq!(format_bytes(175_000_000), "175.0 MB");
        assert_eq!(format_bytes(2_300_000_000), "2.3 GB");
    }
}
