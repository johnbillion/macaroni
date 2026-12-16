// A throwaway WordPress Playground site for each triage run. The Playground CLI isn't bundled:
// it's installed with npm into the app data dir on first use, at the version pinned here, so an
// upgrade only arrives with an app release. WordPress itself is fetched by Playground when a site
// boots, so new releases and nightlies need no app update.

use crate::error::{AppError, AppResult};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

pub const CLI_VERSION: &str = "3.1.71";
const WP_CLI_VERSION: &str = "3.0.1";
const WP_CLI_SHA256: &str = "9fa301a5a49818abc77f5a0c70656978487cefc53150c1abc3ac2562d733a161";
const PHP_VERSION: &str = "8.3";
const NIGHTLY_ZIP: &str = "https://wordpress.org/nightly-builds/wordpress-latest.zip";
const SITE_MAX_AGE: Duration = Duration::from_secs(7 * 86_400);
const NIGHTLY_CACHE_MAX_AGE: Duration = Duration::from_secs(2 * 86_400);
// Generous because the first boot of the day downloads a ~70 MB nightly.
const BOOT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const MAIL_CAPTURE_PLUGIN: &str = r#"<?php
// Written by Macaroni. Playground discards outgoing mail, so keep a copy of each message.
add_filter( 'pre_wp_mail', function ( $short_circuit, $atts ) {
	$dir = WP_CONTENT_DIR . '/mail';
	wp_mkdir_p( $dir );
	$name = sprintf( '%s-%s.json', gmdate( 'Ymd-His' ), wp_generate_password( 6, false ) );
	file_put_contents( "$dir/$name", wp_json_encode( $atts, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES ) );
	return true;
}, 10, 2 );
"#;

// Concurrent triage runs share one install, so only one of them may run npm at a time.
static INSTALL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WpChannel {
    Trunk,
    Latest,
}

impl WpChannel {
    // Playground stores `--wp=trunk` under a fixed cache name and never fetches it again. A URL's
    // cache key covers its query string, so trunk goes in as the nightly URL with the day number
    // on it, which gets a fresh download once a day. `latest` asks wordpress.org on every boot.
    fn wp_arg(self, day: u64) -> String {
        match self {
            WpChannel::Trunk => format!("{NIGHTLY_ZIP}?day={day}"),
            WpChannel::Latest => "latest".to_owned(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            WpChannel::Trunk => "trunk nightly",
            WpChannel::Latest => "latest release",
        }
    }
}

pub struct Toolchain {
    root: PathBuf,
}

impl Toolchain {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn cli(&self) -> PathBuf {
        self.root.join("node_modules/.bin/wp-playground-cli")
    }

    // Playground keeps its download cache in `~/.wordpress-playground`, so pointing HOME here
    // keeps everything it writes inside the app data dir.
    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn wp_cli_dir(&self) -> PathBuf {
        self.root.join("wp-cli")
    }

    pub fn site_dir(&self, report_id: &str) -> AppResult<PathBuf> {
        if report_id.is_empty() || !report_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::other(format!("Invalid report id {report_id:?}")));
        }
        Ok(self.root.join("sites").join(report_id))
    }

    pub fn site_size(&self, report_id: &str) -> AppResult<Option<u64>> {
        let dir = self.site_dir(report_id)?;
        Ok(dir.is_dir().then(|| dir_size(&dir)))
    }

    // Report ids of every site on disk.
    pub fn site_ids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.root.join("sites")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| self.site_dir(name).is_ok())
            .collect()
    }

    pub fn delete_site(&self, report_id: &str) -> AppResult<()> {
        let dir = self.site_dir(report_id)?;
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AppError::other(format!(
                "Failed to delete {}: {e}",
                dir.display()
            ))),
        }
    }

    fn installed_version(&self) -> Option<String> {
        let manifest = self
            .root
            .join("node_modules/@wp-playground/cli/package.json");
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(manifest).ok()?).ok()?;
        json.get("version")?.as_str().map(str::to_owned)
    }

    // Installs the pinned Playground CLI and WP-CLI if they aren't already there.
    pub async fn ensure_installed(
        &self,
        npm: &Path,
        path_env: &str,
        status: &(dyn Fn(&str) + Sync),
        on_spawn: &(dyn Fn(u32) + Sync),
    ) -> AppResult<()> {
        let _lock = INSTALL_LOCK.lock().await;
        std::fs::create_dir_all(&self.root).map_err(AppError::other)?;
        crate::local_db::exclude_from_backups(&self.root);

        if self.installed_version().as_deref() != Some(CLI_VERSION) {
            status(&format!(
                "Installing WordPress Playground CLI {CLI_VERSION}…"
            ));
            // --ignore-scripts: none of the CLI's dependencies need an install script, and
            // skipping them means installing runs no package code.
            let child = Command::new(npm)
                .args([
                    "install",
                    "--prefix",
                    &self.root.to_string_lossy(),
                    "--no-audit",
                    "--no-fund",
                    "--ignore-scripts",
                    "--save-exact",
                    "--loglevel=error",
                    &format!("@wp-playground/cli@{CLI_VERSION}"),
                ])
                .env("PATH", path_env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| AppError::other(format!("failed to run npm: {e}")))?;
            if let Some(pid) = child.id() {
                on_spawn(pid);
            }
            let output = child.wait_with_output().await.map_err(AppError::other)?;
            if !output.status.success() {
                return Err(AppError::other(format!(
                    "npm couldn't install the Playground CLI ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
        }

        let phar = self.wp_cli_dir().join("wp-cli.phar");
        if !phar.is_file() {
            status(&format!("Downloading WP-CLI {WP_CLI_VERSION}…"));
            let url = format!(
                "https://github.com/wp-cli/wp-cli/releases/download/v{WP_CLI_VERSION}/wp-cli-{WP_CLI_VERSION}.phar"
            );
            let res = reqwest::get(&url).await.map_err(AppError::other)?;
            if !res.status().is_success() {
                return Err(AppError::from_status(res.status().as_u16(), &url));
            }
            let bytes = res.bytes().await.map_err(AppError::other)?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            if digest != WP_CLI_SHA256 {
                return Err(AppError::other(format!(
                    "WP-CLI download failed its checksum (got {digest})"
                )));
            }
            std::fs::create_dir_all(self.wp_cli_dir()).map_err(AppError::other)?;
            let tmp = phar.with_extension("phar.part");
            std::fs::write(&tmp, &bytes).map_err(AppError::other)?;
            std::fs::rename(&tmp, &phar).map_err(AppError::other)?;
        }
        Ok(())
    }

    // Boots a fresh site for the report, replacing whatever an earlier run left behind.
    pub async fn start_site(
        &self,
        report_id: &str,
        channel: WpChannel,
        path_env: &str,
        status: &(dyn Fn(&str) + Sync),
        on_spawn: &(dyn Fn(u32) + Sync),
    ) -> AppResult<Site> {
        let dir = self.site_dir(report_id)?;
        prune(&self.root.join("sites"), SITE_MAX_AGE, |_| true);
        prune(
            &self.home().join(".wordpress-playground"),
            NIGHTLY_CACHE_MAX_AGE,
            // Dated nightly URLs are the only `custom-` entries; release zips are kept.
            |name| name.starts_with("custom-"),
        );
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(AppError::other)?;
        }
        std::fs::create_dir_all(dir.join("wordpress")).map_err(AppError::other)?;

        let port = free_port()?;
        let layout = SiteLayout {
            cli: self.cli(),
            home: self.home(),
            wp_cli_dir: self.wp_cli_dir(),
            dir: dir.clone(),
            port,
            path_env: path_env.to_owned(),
        };
        let day = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            / 86_400;

        status(&format!(
            "Starting a WordPress Playground site ({})…",
            channel.label()
        ));
        let mut child = Command::new(&layout.cli)
            .args(layout.server_args("download-and-install"))
            .arg(format!("--wp={}", channel.wp_arg(day)))
            .env("HOME", &layout.home)
            .env("PATH", path_env)
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AppError::other(format!("failed to start Playground: {e}")))?;
        if let Some(pid) = child.id() {
            on_spawn(pid);
        }

        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AppError::other("failed to open Playground stderr"))?;
        let stderr_text = Arc::new(Mutex::new(String::new()));
        let stderr_sink = stderr_text.clone();
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = BufReader::new(stderr).read_to_end(&mut buf).await;
            *stderr_sink.lock().unwrap() = String::from_utf8_lossy(&buf).into_owned();
        });

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::other("failed to open Playground stdout"))?;
        let mut lines = BufReader::new(stdout).lines();
        let ready = tokio::time::timeout(BOOT_TIMEOUT, async {
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                status(line);
                if line.starts_with("Ready!") {
                    return true;
                }
            }
            false
        })
        .await;

        match ready {
            Ok(true) => {}
            Ok(false) => {
                let code = child.wait().await.ok();
                // Give the stderr task a moment to store what it read before the pipe closed.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let err = stderr_text.lock().unwrap().trim().to_owned();
                return Err(AppError::other(format!(
                    "Playground stopped before the site was ready{}{}",
                    code.map(|c| format!(" ({c})")).unwrap_or_default(),
                    if err.is_empty() {
                        String::new()
                    } else {
                        format!(": {err}")
                    }
                )));
            }
            Err(_) => {
                return Err(AppError::other(format!(
                    "Playground didn't start within {} minutes",
                    BOOT_TIMEOUT.as_secs() / 60
                )));
            }
        }
        // Keep draining so the server never blocks on a full pipe.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });

        let mu_plugins = dir.join("wordpress/wp-content/mu-plugins");
        std::fs::create_dir_all(&mu_plugins).map_err(AppError::other)?;
        std::fs::write(
            mu_plugins.join("macaroni-mail-capture.php"),
            MAIL_CAPTURE_PLUGIN,
        )
        .map_err(AppError::other)?;
        write_script(&dir.join("wp"), &layout.wp_script()?)?;
        write_script(&dir.join("serve"), &layout.serve_script()?)?;

        let wp_version = read_wp_version(&dir.join("wordpress/wp-includes/version.php"))
            .unwrap_or_else(|| "unknown".to_owned());
        Ok(Site {
            dir,
            port,
            channel,
            wp_version,
            _child: child,
        })
    }
}

// The server dies with this value (`kill_on_drop`), so every way out of a triage run stops it.
pub struct Site {
    pub dir: PathBuf,
    port: u16,
    channel: WpChannel,
    wp_version: String,
    _child: Child,
}

impl Site {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    // Goes ahead of the user's prompt so the agent knows where the site is and how to drive it.
    pub fn environment_notes(&self) -> String {
        format!(
            "# Triage environment

A fresh WordPress Playground site has been started for this triage. It replaces any other local development environment, Docker setup, or `npm run env:*` command mentioned in the instructions below.

* Site URL: {url} (use `127.0.0.1`, not `localhost`). The first page load logs the browser in as the `admin` user, whose password is `password`.
* WordPress {version} ({channel}) on PHP {php}, running in WebAssembly with a SQLite database instead of MySQL. There's no `mysql` client: read and write data with WP-CLI or `$wpdb`.
* The current directory holds the site. WordPress is in `./wordpress` and is served from there, so file changes take effect on the next request. Put mu-plugins in `./wordpress/wp-content/mu-plugins/`.
* Run WP-CLI as `./wp <command>`, for example `./wp user list`. Each call boots a new PHP process and takes a few seconds, so put a sequence of steps in one PHP file and run it with `./wp eval-file <absolute path>`. Run calls one at a time, never in parallel, because they share the SQLite database file. Any path passed to WP-CLI must be an absolute path inside the current directory.
* Email isn't sent. Each message passed to `wp_mail()` is written as a JSON file in `./wordpress/wp-content/mail/`.
* If the site stops responding, start it again with `./serve` in the background.",
            url = self.url(),
            version = self.wp_version,
            channel = self.channel.label(),
            php = PHP_VERSION,
        )
    }
}

struct SiteLayout {
    cli: PathBuf,
    home: PathBuf,
    wp_cli_dir: PathBuf,
    dir: PathBuf,
    port: u16,
    path_env: String,
}

impl SiteLayout {
    fn wordpress_mount(&self) -> String {
        format!(
            "--mount-before-install={}:/wordpress",
            self.dir.join("wordpress").display()
        )
    }

    fn server_args(&self, install_mode: &str) -> Vec<String> {
        vec![
            "server".into(),
            format!("--port={}", self.port),
            format!("--php={PHP_VERSION}"),
            self.wordpress_mount(),
            format!("--wordpress-install-mode={install_mode}"),
            "--login".into(),
        ]
    }

    fn script(&self, args: &[String]) -> AppResult<String> {
        let quote = |s: &str| {
            shlex::try_quote(s)
                .map(|q| q.into_owned())
                .map_err(AppError::other)
        };
        let mut cmd = vec![quote(&self.cli.to_string_lossy())?];
        for a in args {
            cmd.push(quote(a)?);
        }
        Ok(format!(
            "#!/bin/sh\nexport HOME={}\nexport PATH={}\nexec {} \"$@\"\n",
            quote(&self.home.to_string_lossy())?,
            quote(&self.path_env)?,
            cmd.join(" "),
        ))
    }

    // The site dir is also mounted at its own host path, so absolute paths the agent passes to
    // `eval-file` resolve inside PHP too.
    fn wp_script(&self) -> AppResult<String> {
        let dir = self.dir.to_string_lossy();
        self.script(&[
            "php".into(),
            format!("--php={PHP_VERSION}"),
            "--verbosity=quiet".into(),
            format!("--site-url=http://127.0.0.1:{}", self.port),
            self.wordpress_mount(),
            format!("--mount={dir}:{dir}"),
            format!("--mount={}:/wp-cli", self.wp_cli_dir.display()),
            "--wordpress-install-mode=install-from-existing-files".into(),
            "--".into(),
            "/wp-cli/wp-cli.phar".into(),
            "--path=/wordpress".into(),
        ])
    }

    fn serve_script(&self) -> AppResult<String> {
        self.script(&self.server_args("install-from-existing-files"))
    }
}

fn write_script(path: &Path, content: &str) -> AppResult<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, content).map_err(AppError::other)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).map_err(AppError::other)
}

fn free_port() -> AppResult<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(AppError::other)?;
    Ok(listener.local_addr().map_err(AppError::other)?.port())
}

fn read_wp_version(path: &Path) -> Option<String> {
    let source = std::fs::read_to_string(path).ok()?;
    let rest = source.split("$wp_version = '").nth(1)?;
    Some(rest.split('\'').next()?.to_owned())
}

// Total size of the files under `path`. Symlinks are counted as links, not followed.
fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => dir_size(&entry.path()),
            _ => entry.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

// Deletes entries of `dir` that haven't been modified within `max_age`. Best effort: a failure
// only means the entry lingers until the next run.
fn prune(dir: &Path, max_age: Duration, matches: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !matches(&name.to_string_lossy()) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= max_age);
        if !stale {
            continue;
        }
        let path = entry.path();
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> SiteLayout {
        SiteLayout {
            cli: PathBuf::from("/data/playground/node_modules/.bin/wp-playground-cli"),
            home: PathBuf::from("/data/playground/home"),
            wp_cli_dir: PathBuf::from("/data/playground/wp-cli"),
            dir: PathBuf::from("/App Support/playground/sites/123"),
            port: 9500,
            path_env: "/opt/homebrew/bin:/usr/bin".into(),
        }
    }

    #[test]
    fn trunk_url_changes_daily() {
        assert_eq!(
            WpChannel::Trunk.wp_arg(20_000),
            format!("{NIGHTLY_ZIP}?day=20000")
        );
        assert_ne!(WpChannel::Trunk.wp_arg(1), WpChannel::Trunk.wp_arg(2));
        assert_eq!(WpChannel::Latest.wp_arg(1), "latest");
    }

    #[test]
    fn channel_deserializes_lowercase() {
        let c: WpChannel = serde_json::from_str("\"trunk\"").unwrap();
        assert_eq!(c, WpChannel::Trunk);
        let c: WpChannel = serde_json::from_str("\"latest\"").unwrap();
        assert_eq!(c, WpChannel::Latest);
    }

    #[test]
    fn site_dir_rejects_non_numeric_ids() {
        let tc = Toolchain::new(PathBuf::from("/data/playground"));
        assert_eq!(
            tc.site_dir("123").unwrap(),
            PathBuf::from("/data/playground/sites/123")
        );
        assert!(tc.site_dir("../etc").is_err());
        assert!(tc.site_dir("").is_err());
    }

    #[test]
    fn wp_script_quotes_paths_and_passes_args_through() {
        let script = layout().wp_script().unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("export HOME=/data/playground/home\n"));
        assert!(script.contains(
            "'--mount-before-install=/App Support/playground/sites/123/wordpress:/wordpress'"
        ));
        assert!(script.contains(
            "'--mount=/App Support/playground/sites/123:/App Support/playground/sites/123'"
        ));
        assert!(script.contains("--site-url=http://127.0.0.1:9500"));
        assert!(
            script.ends_with("-- /wp-cli/wp-cli.phar '--path=/wordpress' \"$@\"\n"),
            "{script}"
        );
    }

    #[test]
    fn serve_script_reuses_the_installed_site() {
        let script = layout().serve_script().unwrap();
        assert!(script.contains(" server '--port=9500' "), "{script}");
        assert!(script.contains("--wordpress-install-mode=install-from-existing-files"));
    }

    #[test]
    fn reads_wp_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("version.php");
        std::fs::write(&path, "<?php\n$wp_version = '7.3-alpha-66029';\n").unwrap();
        assert_eq!(read_wp_version(&path).as_deref(), Some("7.3-alpha-66029"));
        assert_eq!(read_wp_version(&dir.path().join("missing.php")), None);
    }

    #[test]
    fn lists_sizes_and_deletes_sites() {
        let root = tempfile::tempdir().unwrap();
        let tc = Toolchain::new(root.path().to_path_buf());
        assert!(tc.site_ids().is_empty());
        assert_eq!(tc.site_size("1").unwrap(), None);

        let site = tc.site_dir("1").unwrap();
        std::fs::create_dir_all(site.join("wordpress")).unwrap();
        std::fs::write(site.join("wordpress/a.php"), "12345").unwrap();
        std::fs::write(site.join("wp"), "123").unwrap();
        std::fs::create_dir_all(root.path().join("sites/not-a-report")).unwrap();

        assert_eq!(tc.site_ids(), vec!["1".to_string()]);
        assert_eq!(tc.site_size("1").unwrap(), Some(8));

        tc.delete_site("1").unwrap();
        assert!(!site.exists());
        // Deleting a site that's already gone is not an error.
        tc.delete_site("1").unwrap();
    }

    #[test]
    fn prune_removes_only_matching_stale_entries() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("custom-a.zip"), "x").unwrap();
        std::fs::write(dir.path().join("7.0.zip"), "x").unwrap();
        prune(dir.path(), Duration::ZERO, |n| n.starts_with("custom-"));
        assert!(!dir.path().join("custom-a.zip").exists());
        assert!(dir.path().join("7.0.zip").exists());
    }
}
