use crate::credentials::{CredentialStore, Credentials};
use crate::error::{AppError, AppResult};
use async_trait::async_trait;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroize as _;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub const BASE_URL: &str = "https://api.hackerone.com/v1";

/// The only host we will ever attach the user's credentials to. `get_json` follows
/// `links.next` cursor URLs returned by the API verbatim; this guards against a tampered
/// response redirecting the `Authorization` header to an attacker-controlled host.
const API_HOST: &str = "api.hackerone.com";

#[derive(Debug, Clone, Serialize)]
pub struct Organization {
    pub id: String,
    pub handle: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Program {
    pub id: String,
    pub handle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportSummary {
    pub id: String,
    pub title: String,
    // The full report description. The /reports list endpoint already returns this, so we carry
    // it on the summary to populate the detail pane immediately on selection (before get_report
    // returns). It's a large field, so it noticeably inflates list responses.
    pub vulnerability_information: String,
    pub state: String,
    pub severity_rating: Option<String>,
    pub created_at: String,
    pub last_activity_at: Option<String>,
    pub issue_tracker_reference_id: Option<String>,
    pub issue_tracker_reference_url: Option<String>,
    pub asset: Option<AssetRef>,
    pub weakness: Option<WeaknessRef>,
    pub reporter: UserRef,
    pub assignee: Option<AssigneeRef>,
    pub inboxes: Vec<InboxRef>,
    pub bounty: Option<BountyTotal>,
}

// Total awarded bounty for a report, summed across all bounty awards (a report can
// have several when an award is split between collaborators). The list endpoint only
// carries actually-awarded amounts; HackerOne's API has no "suggested bounty" field here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BountyTotal {
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReportPage {
    pub items: Vec<ReportSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRef {
    pub id: String,
    pub username: String,
    pub name: Option<String>,
    pub profile_picture_url: Option<String>,
    /// HackerOne's `user_type`: `hacker`, `company`, or `automation` for bot accounts. Absent on
    /// rows mirrored before the field was captured, and null for hackbot.
    #[serde(default)]
    pub user_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssigneeRef {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub username: Option<String>,
    pub name: Option<String>,
    pub profile_picture_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeaknessRef {
    pub id: String,
    pub name: String,
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetRef {
    pub id: String,
    pub asset_identifier: String,
    pub asset_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxRef {
    pub id: String,
    pub name: String,
    /// `default` for the program's built-in inbox, `custom` for a custom inbox.
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TeamMember {
    pub id: String,
    pub username: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgramTeam {
    /// The live member list, for the assignee filter.
    pub members: Vec<TeamMember>,
    /// Every user id recorded as program team, former members included, for telling team
    /// activity apart.
    pub member_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub file_name: String,
    pub content_type: Option<String>,
    pub file_size: Option<u64>,
    pub expiring_url: String,
    // Not part of the API record: probed from the file itself (see `attachments.rs`) and kept in
    // the `attachment_dimensions` table, so this is None on anything parsed from the API or read
    // from the detail blob until the store fills it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<ImageDimensions>,
}

// `Event` carries far more fields than `Comment`, so the variants differ a lot in size. These are
// short-lived API DTOs held in small per-report `Vec`s, so the disparity isn't worth boxing fields
// (which would only uglify the polymorphic match in `parse_activity` and the frontend serde shape).
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Activity {
    Comment {
        id: String,
        created_at: String,
        message: String,
        internal: bool,
        actor: Option<UserRef>,
        attachments: Vec<Attachment>,
    },
    Event {
        id: String,
        created_at: String,
        kind: String,
        message: Option<String>,
        internal: bool,
        actor: Option<UserRef>,
        /// `email` attr on `activity-external-user-invited` and
        /// `activity-report-collaborator-invited` — actually a username string.
        invitee: Option<String>,
        /// `duplicate_report_id` attr on `activity-external-user-joined` when the user
        /// joined as a result of filing a duplicate report.
        duplicate_report_id: Option<String>,
        /// `original_report_id` attr on `activity-bug-duplicate` — the canonical report
        /// this one was closed as a duplicate of.
        original_report_id: Option<String>,
        /// `old_scope` / `new_scope` asset identifiers on `activity-changed-scope`.
        old_scope: Option<String>,
        new_scope: Option<String>,
        /// `new_weakness` name on `activity-report-vulnerability-types-updated`.
        new_weakness: Option<String>,
        /// `group` name on `activity-group-assigned-to-bug` (sometimes null).
        group_name: Option<String>,
        /// `old_severity` / `new_severity` ratings on `activity-report-severity-updated`.
        old_severity: Option<String>,
        new_severity: Option<String>,
        /// `old_title` / `new_title` on `activity-report-title-updated`.
        old_title: Option<String>,
        new_title: Option<String>,
        /// `bounty_amount` / `bonus_amount` on `activity-bounty-suggested` (the suggested
        /// award and report-quality bonus) and `activity-bounty-awarded` (the actual award).
        bounty_amount: Option<f64>,
        bonus_amount: Option<f64>,
        /// Who received the award on `activity-bounty-awarded`. The activity itself names no
        /// recipient, so this is matched from the report's `bounties` relationship (see
        /// `attach_bounty_recipients`); `None` when the detail predates this field or no bounty
        /// record lines up. Matters when an award is split between collaborators, which
        /// produces one activity per recipient with the same actor and message.
        #[serde(default)]
        awarded_user: Option<UserRef>,
        /// `assigned_user` on `activity-user-assigned-to-bug` — the user the report was
        /// assigned to (distinct from `actor`, who performed the assignment).
        assigned_user: Option<UserRef>,
        /// `reference` on `activity-reference-id-added` — the external issue-tracker
        /// reference id linked to the report (sometimes a bare id, sometimes a full URL).
        reference: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportDetail {
    pub id: String,
    /// Handle of the program the report was filed to. `None` when the source didn't say (an older
    /// mirrored row, or a response without the program relationship).
    #[serde(default)]
    pub program_handle: Option<String>,
    pub title: String,
    pub state: String,
    pub main_state: String,
    pub severity_rating: Option<String>,
    pub created_at: String,
    pub vulnerability_information: String,
    pub issue_tracker_reference_id: Option<String>,
    pub issue_tracker_reference_url: Option<String>,
    pub reporter: UserRef,
    pub weakness: Option<WeaknessRef>,
    pub asset: Option<AssetRef>,
    pub inboxes: Vec<InboxRef>,
    /// `None` when the stored detail predates this field and hasn't been re-fetched yet.
    pub cve_ids: Option<Vec<String>>,
    pub activities: Vec<Activity>,
    pub attachments: Vec<Attachment>,
}

// Parameters for a `/reports` list fetch. This is now an internal type used only by the sync
// engine (the UI queries the local DB via `query_reports`), so it carries just what the sync
// needs: the program, an optional state filter, a cursor, and a sort. All the per-facet filters
// the old UI used are gone — filtering happens locally in SQL now.
#[derive(Debug, Clone, Default)]
pub struct ReportQuery {
    pub program_handle: String,
    pub states: Vec<String>,
    pub page_cursor: Option<String>,
    /// HackerOne sort expression, e.g. `-reports.created_at` (default) or
    /// `-reports.last_activity_at`. Only applied on a first-page (no-cursor) request; a cursor
    /// URL already carries the sort it was built with.
    pub sort: Option<String>,
    /// Page size for a first-page (no-cursor) request. Defaults to 100 (HackerOne's max) for
    /// initial-population and backfill passes; the on-focus refresh uses a smaller page to keep
    /// each request fast. Ignored when a cursor is supplied.
    pub page_size: Option<u32>,
}

#[async_trait]
pub trait HackerOneApi: Send + Sync {
    async fn validate(&self) -> AppResult<()>;
    async fn list_organizations(&self) -> AppResult<Vec<Organization>>;
    async fn list_programs(&self, org_id: &str) -> AppResult<Vec<Program>>;
    async fn list_program_members(&self, program_id: &str) -> AppResult<Vec<TeamMember>>;
    async fn list_reports(&self, query: ReportQuery) -> AppResult<ReportPage>;
    async fn get_report(&self, report_id: &str) -> AppResult<ReportDetail>;
}

pub struct ReqwestClient {
    http: reqwest::Client,
    creds: Arc<dyn CredentialStore>,
}

impl ReqwestClient {
    pub fn new(creds: Arc<dyn CredentialStore>) -> AppResult<Self> {
        let http = reqwest::Client::builder()
            .user_agent("Macaroni/0.1")
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(AppError::from)?;
        Ok(Self { http, creds })
    }

    fn auth_header(creds: &Credentials) -> String {
        let mut raw = format!("{}:{}", creds.username, creds.token);
        let mut encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
        raw.zeroize();
        let header = format!("Basic {encoded}");
        encoded.zeroize();
        header
    }

    /// Reject any URL that isn't HTTPS to the HackerOne API host before we attach credentials.
    fn ensure_api_url(url: &str) -> AppResult<()> {
        let parsed = reqwest::Url::parse(url)
            .map_err(|e| AppError::other(format!("invalid request URL: {e}")))?;
        if parsed.scheme() != "https" || parsed.host_str() != Some(API_HOST) {
            return Err(AppError::Other {
                message: "Refusing to send credentials to a non-HackerOne URL".into(),
            });
        }
        Ok(())
    }

    async fn get_json(&self, url: &str) -> AppResult<serde_json::Value> {
        Self::ensure_api_url(url)?;

        let creds = self.creds.load()?.ok_or(AppError::Unauthorized {
            message: "No credentials saved".into(),
        })?;

        // Built fresh per request and wiped immediately after the builder copies it into the
        // request's header map, so the base64'd secret isn't left sitting on the heap.
        let mut auth = Self::auth_header(&creds);
        let res = self
            .http
            .get(url)
            .header("Authorization", auth.as_str())
            .header("Accept", "application/json")
            .send()
            .await;
        auth.zeroize();
        let res = res?;

        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(AppError::from_status(status.as_u16(), &body));
        }
        Ok(res.json::<serde_json::Value>().await?)
    }
}

#[async_trait]
impl HackerOneApi for ReqwestClient {
    async fn validate(&self) -> AppResult<()> {
        self.get_json(&format!("{BASE_URL}/me/organizations"))
            .await?;
        Ok(())
    }

    async fn list_organizations(&self) -> AppResult<Vec<Organization>> {
        let body = self
            .get_json(&format!("{BASE_URL}/me/organizations?page%5Bsize%5D=100"))
            .await?;
        let data = body
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AppError::Other {
                message: "Unexpected response shape from /me/organizations".into(),
            })?;
        Ok(data
            .iter()
            .filter_map(|item| {
                Some(Organization {
                    id: item.get("id")?.as_str()?.to_string(),
                    handle: item.get("attributes")?.get("handle")?.as_str()?.to_string(),
                })
            })
            .collect())
    }

    async fn list_programs(&self, org_id: &str) -> AppResult<Vec<Program>> {
        let url = format!("{BASE_URL}/organizations/{org_id}/programs?page%5Bsize%5D=100");
        let body = self.get_json(&url).await?;
        let data = body
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AppError::Other {
                message: "Unexpected response shape from /programs".into(),
            })?;
        Ok(data
            .iter()
            .filter_map(|item| {
                Some(Program {
                    id: item.get("id")?.as_str()?.to_string(),
                    handle: item.get("attributes")?.get("handle")?.as_str()?.to_string(),
                })
            })
            .collect())
    }

    async fn list_program_members(&self, program_id: &str) -> AppResult<Vec<TeamMember>> {
        let mut url = format!("{BASE_URL}/programs/{program_id}/members?page%5Bsize%5D=100");
        let mut members: Vec<TeamMember> = Vec::new();
        loop {
            let body = self.get_json(&url).await?;
            let data =
                body.get("data")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| AppError::Other {
                        message: "Unexpected response shape from /programs/.../members".into(),
                    })?;
            for item in data {
                let Some(attrs) = item.get("attributes") else {
                    continue;
                };
                let Some(user_id) = attrs.get("user_id").and_then(|v| {
                    v.as_str()
                        .map(String::from)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                }) else {
                    continue;
                };
                let Some(username) = attrs.get("username").and_then(|v| v.as_str()) else {
                    continue;
                };
                members.push(TeamMember {
                    id: user_id,
                    username: username.to_string(),
                });
            }
            match body
                .get("links")
                .and_then(|l| l.get("next"))
                .and_then(|n| n.as_str())
            {
                Some(next) => url = next.to_string(),
                None => break,
            }
        }
        Ok(members)
    }

    async fn list_reports(&self, query: ReportQuery) -> AppResult<ReportPage> {
        let url = match query.page_cursor.as_deref() {
            Some(cursor) => cursor.to_string(),
            None => {
                let mut params = vec![
                    (
                        "filter[program][]".to_string(),
                        query.program_handle.clone(),
                    ),
                    (
                        "sort".to_string(),
                        query
                            .sort
                            .clone()
                            .unwrap_or_else(|| "-reports.created_at".to_string()),
                    ),
                    // 100 is HackerOne's hard maximum for page[size] (anything higher 400s).
                    (
                        "page[size]".to_string(),
                        query.page_size.unwrap_or(100).to_string(),
                    ),
                ];
                for state in &query.states {
                    params.push(("filter[state][]".to_string(), state.clone()));
                }
                let qs = serde_urlencoded::to_string(&params).map_err(AppError::other)?;
                format!("{BASE_URL}/reports?{qs}")
            }
        };

        #[cfg(debug_assertions)]
        println!("[reports] GET {url}");

        let body = self.get_json(&url).await?;
        let data = body
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AppError::Other {
                message: "Unexpected response shape from /reports".into(),
            })?;

        let items = data
            .iter()
            .filter_map(|item| {
                let attrs = item.get("attributes")?;
                let rel = item.get("relationships");
                Some(ReportSummary {
                    id: item.get("id")?.as_str()?.to_string(),
                    title: attrs.get("title")?.as_str()?.to_string(),
                    vulnerability_information: attrs
                        .get("vulnerability_information")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    state: attrs
                        .get("state")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    severity_rating: parse_severity_rating(rel),
                    created_at: attrs
                        .get("created_at")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    last_activity_at: attrs
                        .get("last_activity_at")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    issue_tracker_reference_id: attrs
                        .get("issue_tracker_reference_id")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    issue_tracker_reference_url: attrs
                        .get("issue_tracker_reference_url")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    asset: rel
                        .and_then(|r| r.get("structured_scope"))
                        .and_then(parse_asset_ref),
                    weakness: rel
                        .and_then(|r| r.get("weakness"))
                        .and_then(parse_weakness_ref),
                    reporter: rel
                        .and_then(|r| r.get("reporter"))
                        .and_then(parse_user_ref)?,
                    assignee: rel
                        .and_then(|r| r.get("assignee"))
                        .and_then(parse_assignee_ref),
                    inboxes: parse_inboxes(rel),
                    bounty: parse_bounty(rel),
                })
            })
            .collect();

        let next_cursor = body
            .get("links")
            .and_then(|l| l.get("next"))
            .and_then(|n| n.as_str())
            .map(String::from);

        Ok(ReportPage { items, next_cursor })
    }

    async fn get_report(&self, report_id: &str) -> AppResult<ReportDetail> {
        let url = format!("{BASE_URL}/reports/{report_id}");

        #[cfg(debug_assertions)]
        println!("[report] GET {url}");

        let body = self.get_json(&url).await?;
        parse_report_detail(&body).ok_or_else(|| AppError::Other {
            message: format!("Could not parse report {report_id}"),
        })
    }
}

fn parse_user_ref(rel: &serde_json::Value) -> Option<UserRef> {
    let data = rel.get("data")?;
    let attrs = data.get("attributes")?;
    let profile_picture_url = attrs
        .get("profile_picture")
        .and_then(|p| p.get("62x62"))
        .and_then(|v| v.as_str())
        .map(String::from);
    Some(UserRef {
        id: data.get("id")?.as_str()?.to_string(),
        username: attrs.get("username")?.as_str()?.to_string(),
        name: attrs.get("name").and_then(|v| v.as_str()).and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }),
        profile_picture_url,
        user_type: attrs
            .get("user_type")
            .and_then(|v| v.as_str())
            .map(String::from),
    })
}

fn parse_assignee_ref(rel: &serde_json::Value) -> Option<AssigneeRef> {
    let data = rel.get("data")?;
    let kind = data.get("type")?.as_str()?.to_string();
    let id = data.get("id")?.as_str()?.to_string();
    let attrs = data.get("attributes")?;
    let username = attrs
        .get("username")
        .and_then(|v| v.as_str())
        .map(String::from);
    let name = attrs.get("name").and_then(|v| v.as_str()).and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let profile_picture_url = attrs
        .get("profile_picture")
        .and_then(|p| p.get("62x62"))
        .and_then(|v| v.as_str())
        .map(String::from);
    Some(AssigneeRef {
        kind,
        id,
        username,
        name,
        profile_picture_url,
    })
}

fn parse_weakness_ref(rel: &serde_json::Value) -> Option<WeaknessRef> {
    let data = rel.get("data")?;
    let attrs = data.get("attributes")?;
    Some(WeaknessRef {
        id: data.get("id")?.as_str()?.to_string(),
        name: attrs.get("name")?.as_str()?.to_string(),
        external_id: attrs
            .get("external_id")
            .and_then(|v| v.as_str())
            .map(String::from),
    })
}

fn parse_severity_rating(relationships: Option<&serde_json::Value>) -> Option<String> {
    relationships?
        .get("severity")?
        .get("data")?
        .get("attributes")?
        .get("rating")?
        .as_str()
        .map(String::from)
}

fn parse_inboxes(rel: Option<&serde_json::Value>) -> Vec<InboxRef> {
    rel.and_then(|r| r.get("inboxes"))
        .and_then(|i| i.get("data"))
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let attrs = item.get("attributes")?;
                    Some(InboxRef {
                        id: item.get("id")?.as_str()?.to_string(),
                        name: attrs.get("name")?.as_str()?.to_string(),
                        kind: attrs.get("type").and_then(|v| v.as_str()).map(String::from),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

// HackerOne returns money as JSON strings ("450.00"); tolerate numbers too.
fn parse_money(v: Option<&serde_json::Value>) -> f64 {
    match v {
        Some(serde_json::Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
        Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

// Sum the awarded amount (base + bonus) across every bounty on a report. Returns None
// when there are no bounties so the frontend can render an empty cell rather than $0.
fn parse_bounty(rel: Option<&serde_json::Value>) -> Option<BountyTotal> {
    let arr = rel?.get("bounties")?.get("data")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut amount = 0.0;
    for item in arr {
        let Some(attrs) = item.get("attributes") else {
            continue;
        };
        amount += parse_money(attrs.get("awarded_amount"));
        amount += parse_money(attrs.get("awarded_bonus_amount"));
    }
    Some(BountyTotal { amount })
}

fn parse_asset_ref(rel: &serde_json::Value) -> Option<AssetRef> {
    let data = rel.get("data")?;
    let attrs = data.get("attributes")?;
    Some(AssetRef {
        id: data.get("id")?.as_str()?.to_string(),
        asset_identifier: attrs.get("asset_identifier")?.as_str()?.to_string(),
        asset_type: attrs
            .get("asset_type")
            .and_then(|v| v.as_str())
            .map(String::from),
    })
}

fn parse_attachment(item: &serde_json::Value) -> Option<Attachment> {
    let id = item.get("id")?.as_str()?.to_string();
    let attrs = item.get("attributes")?;
    Some(Attachment {
        id,
        file_name: attrs
            .get("file_name")
            .and_then(|v| v.as_str())
            .unwrap_or("attachment")
            .to_string(),
        content_type: attrs
            .get("content_type")
            .and_then(|v| v.as_str())
            .map(String::from),
        file_size: attrs.get("file_size").and_then(|v| v.as_u64()),
        expiring_url: attrs
            .get("expiring_url")
            .and_then(|v| v.as_str())?
            .to_string(),
        dimensions: None,
    })
}

fn parse_attachments(rel: Option<&serde_json::Value>) -> Vec<Attachment> {
    rel.and_then(|r| r.get("attachments"))
        .and_then(|a| a.get("data"))
        .and_then(|d| d.as_array())
        .map(|arr| arr.iter().filter_map(parse_attachment).collect())
        .unwrap_or_default()
}

fn parse_activity(item: &serde_json::Value) -> Option<Activity> {
    let id = item.get("id")?.as_str()?.to_string();
    let kind = item.get("type")?.as_str()?.to_string();
    let attrs = item.get("attributes")?;
    let created_at = attrs.get("created_at")?.as_str()?.to_string();
    let internal = attrs
        .get("internal")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let message = attrs
        .get("message")
        .and_then(|v| v.as_str())
        .map(String::from);
    let relationships = item.get("relationships");
    let actor = relationships
        .and_then(|r| r.get("actor"))
        .and_then(parse_user_ref);

    if kind == "activity-comment" {
        Some(Activity::Comment {
            id,
            created_at,
            message: message.unwrap_or_default(),
            internal,
            actor,
            attachments: parse_attachments(relationships),
        })
    } else {
        let kind_short = kind.strip_prefix("activity-").unwrap_or(&kind).to_string();
        let invitee = if matches!(
            kind_short.as_str(),
            "external-user-invited" | "report-collaborator-invited"
        ) {
            attrs
                .get("email")
                .and_then(|v| v.as_str())
                .map(String::from)
        } else {
            None
        };
        let duplicate_report_id = if kind_short == "external-user-joined" {
            attrs.get("duplicate_report_id").and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(String::from))
            })
        } else {
            None
        };
        let original_report_id = if kind_short == "bug-duplicate" {
            attrs.get("original_report_id").and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(String::from))
            })
        } else {
            None
        };
        let scope_identifier = |key: &str| -> Option<String> {
            relationships?
                .get(key)?
                .get("data")?
                .get("attributes")?
                .get("asset_identifier")?
                .as_str()
                .map(String::from)
        };
        let (old_scope, new_scope) = if kind_short == "changed-scope" {
            (scope_identifier("old_scope"), scope_identifier("new_scope"))
        } else {
            (None, None)
        };
        let new_weakness = if kind_short == "report-vulnerability-types-updated" {
            relationships
                .and_then(|r| r.get("new_weakness"))
                .and_then(|w| w.get("data"))
                .and_then(|d| d.get("attributes"))
                .and_then(|a| a.get("name"))
                .and_then(|v| v.as_str())
                .map(String::from)
        } else {
            None
        };
        let group_name = if kind_short == "group-assigned-to-bug" {
            relationships
                .and_then(|r| r.get("group"))
                .and_then(|g| g.get("data"))
                .and_then(|d| d.get("attributes"))
                .and_then(|a| a.get("name"))
                .and_then(|v| v.as_str())
                .map(String::from)
        } else {
            None
        };
        let severity_rating = |key: &str| -> Option<String> {
            relationships?
                .get(key)?
                .get("data")?
                .get("attributes")?
                .get("rating")?
                .as_str()
                .map(String::from)
        };
        let (old_severity, new_severity) = if kind_short == "report-severity-updated" {
            (
                severity_rating("old_severity"),
                severity_rating("new_severity"),
            )
        } else {
            (None, None)
        };
        let (old_title, new_title) = if kind_short == "report-title-updated" {
            (
                attrs
                    .get("old_title")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                attrs
                    .get("new_title")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            )
        } else {
            (None, None)
        };
        let (bounty_amount, bonus_amount) =
            if kind_short == "bounty-suggested" || kind_short == "bounty-awarded" {
                (
                    attrs.get("bounty_amount").map(|v| parse_money(Some(v))),
                    attrs.get("bonus_amount").map(|v| parse_money(Some(v))),
                )
            } else {
                (None, None)
            };
        let assigned_user = if kind_short == "user-assigned-to-bug" {
            relationships
                .and_then(|r| r.get("assigned_user"))
                .and_then(parse_user_ref)
        } else {
            None
        };
        let reference = if kind_short == "reference-id-added" {
            attrs
                .get("reference")
                .and_then(|v| v.as_str())
                .map(String::from)
        } else {
            None
        };
        Some(Activity::Event {
            id,
            created_at,
            kind: kind_short,
            message,
            internal,
            actor,
            invitee,
            duplicate_report_id,
            original_report_id,
            old_scope,
            new_scope,
            new_weakness,
            group_name,
            old_severity,
            new_severity,
            old_title,
            new_title,
            bounty_amount,
            bonus_amount,
            awarded_user: None,
            assigned_user,
            reference,
        })
    }
}

// The `activity-bounty-awarded` event carries the amount but not the recipient; the report's
// `bounties` relationship carries both. HackerOne creates the bounty records and then the
// activities in the same order, so the nth award activity is the nth bounty. The amounts are
// checked as a guard against the two lists drifting apart (a cancelled bounty, say).
fn attach_bounty_recipients(activities: &mut [Activity], rel: Option<&serde_json::Value>) {
    let Some(arr) = rel
        .and_then(|r| r.get("bounties"))
        .and_then(|b| b.get("data"))
        .and_then(|d| d.as_array())
    else {
        return;
    };
    let mut bounties: Vec<(&str, f64, f64, Option<UserRef>)> = arr
        .iter()
        .filter_map(|item| {
            let attrs = item.get("attributes")?;
            Some((
                attrs
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
                parse_money(attrs.get("awarded_amount")),
                parse_money(attrs.get("awarded_bonus_amount")),
                item.get("relationships")
                    .and_then(|r| r.get("awarded_user"))
                    .and_then(parse_user_ref),
            ))
        })
        .collect();
    bounties.sort_by(|a, b| a.0.cmp(b.0));

    let awards = activities
        .iter_mut()
        .filter(|a| matches!(a, Activity::Event { kind, .. } if kind == "bounty-awarded"));
    for (activity, (_, amount, bonus, user)) in awards.zip(bounties) {
        let Activity::Event {
            bounty_amount,
            bonus_amount,
            awarded_user,
            ..
        } = activity
        else {
            continue;
        };
        let same = |a: Option<f64>, b: f64| (a.unwrap_or(0.0) - b).abs() < 0.005;
        if same(*bounty_amount, amount) && same(*bonus_amount, bonus) {
            *awarded_user = user;
        }
    }
}

fn parse_report_detail(body: &serde_json::Value) -> Option<ReportDetail> {
    let data = body.get("data")?;
    let attrs = data.get("attributes")?;
    let rel = data.get("relationships");

    let mut activities: Vec<Activity> = rel
        .and_then(|r| r.get("activities"))
        .and_then(|a| a.get("data"))
        .and_then(|d| d.as_array())
        .map(|arr| arr.iter().filter_map(parse_activity).collect())
        .unwrap_or_default();
    attach_bounty_recipients(&mut activities, rel);

    Some(ReportDetail {
        id: data.get("id")?.as_str()?.to_string(),
        program_handle: rel
            .and_then(|r| r.get("program"))
            .and_then(|p| p.get("data"))
            .and_then(|d| d.get("attributes"))
            .and_then(|a| a.get("handle"))
            .and_then(|v| v.as_str())
            .map(String::from),
        title: attrs.get("title")?.as_str()?.to_string(),
        state: attrs
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        main_state: attrs
            .get("main_state")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        severity_rating: parse_severity_rating(rel),
        created_at: attrs
            .get("created_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        vulnerability_information: attrs
            .get("vulnerability_information")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        issue_tracker_reference_id: attrs
            .get("issue_tracker_reference_id")
            .and_then(|v| v.as_str())
            .map(String::from),
        issue_tracker_reference_url: attrs
            .get("issue_tracker_reference_url")
            .and_then(|v| v.as_str())
            .map(String::from),
        reporter: rel
            .and_then(|r| r.get("reporter"))
            .and_then(parse_user_ref)?,
        weakness: rel
            .and_then(|r| r.get("weakness"))
            .and_then(parse_weakness_ref),
        asset: rel
            .and_then(|r| r.get("structured_scope"))
            .and_then(parse_asset_ref),
        inboxes: parse_inboxes(rel),
        cve_ids: Some(
            attrs
                .get("cve_ids")
                .and_then(|v| v.as_array())
                .map(|ids| {
                    ids.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        ),
        activities,
        attachments: parse_attachments(rel),
    })
}

#[cfg(test)]
mod parse_activity_tests {
    use super::*;

    fn invite(kind: &str) -> Option<Activity> {
        parse_activity(&serde_json::json!({
            "type": kind,
            "id": "1",
            "attributes": {
                "created_at": "2026-09-30T19:09:42.188Z",
                "internal": false,
                "email": "mr4bugs"
            },
            "relationships": {}
        }))
    }

    #[test]
    fn invitee_is_read_for_both_invite_kinds() {
        for kind in [
            "activity-external-user-invited",
            "activity-report-collaborator-invited",
        ] {
            match invite(kind) {
                Some(Activity::Event { invitee, .. }) => {
                    assert_eq!(invitee.as_deref(), Some("mr4bugs"), "{kind}");
                }
                other => panic!("{kind}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn invitee_is_ignored_on_other_kinds() {
        match invite("activity-report-collaborator-joined") {
            Some(Activity::Event { invitee, .. }) => assert_eq!(invitee, None),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn award(id: &str, amount: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "activity-bounty-awarded",
            "id": id,
            "attributes": {
                "created_at": "2026-10-01T11:36:08.073Z",
                "internal": false,
                "bounty_amount": amount,
                "bonus_amount": "0.00"
            },
            "relationships": {}
        })
    }

    fn bounty(created_at: &str, amount: &str, username: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "bounty",
            "id": username,
            "attributes": {
                "awarded_amount": amount,
                "awarded_bonus_amount": "0.00",
                "created_at": created_at
            },
            "relationships": {
                "awarded_user": {
                    "data": { "id": username, "type": "user", "attributes": { "username": username } }
                }
            }
        })
    }

    fn recipients(activities: &[Activity]) -> Vec<Option<String>> {
        activities
            .iter()
            .filter_map(|a| match a {
                Activity::Event { awarded_user, .. } => {
                    Some(awarded_user.as_ref().map(|u| u.username.clone()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn split_award_names_each_recipient_in_order() {
        let mut activities: Vec<Activity> = [award("1", "50.00"), award("2", "50.00")]
            .iter()
            .filter_map(parse_activity)
            .collect();
        // Listed newest-first to check the pairing sorts by creation time rather than trusting
        // the order the API happens to return.
        let rel = serde_json::json!({
            "bounties": { "data": [
                bounty("2026-10-01T11:36:04.998Z", "50.00", "ari-gato"),
                bounty("2026-10-01T11:36:01.527Z", "50.00", "mappymappy123"),
            ] }
        });
        attach_bounty_recipients(&mut activities, Some(&rel));
        assert_eq!(
            recipients(&activities),
            vec![Some("mappymappy123".into()), Some("ari-gato".into())]
        );
    }

    #[test]
    fn mismatched_amount_leaves_recipient_unset() {
        let mut activities: Vec<Activity> = [award("1", "100.00"), award("2", "50.00")]
            .iter()
            .filter_map(parse_activity)
            .collect();
        let rel = serde_json::json!({
            "bounties": { "data": [
                bounty("2026-10-01T11:36:01.527Z", "100.00", "mappymappy123"),
                bounty("2026-10-01T11:36:04.998Z", "25.00", "ari-gato"),
            ] }
        });
        attach_bounty_recipients(&mut activities, Some(&rel));
        assert_eq!(
            recipients(&activities),
            vec![Some("mappymappy123".into()), None]
        );
    }

    #[test]
    fn no_bounties_relationship_is_a_no_op() {
        let mut activities: Vec<Activity> = [award("1", "50.00")]
            .iter()
            .filter_map(parse_activity)
            .collect();
        attach_bounty_recipients(&mut activities, None);
        assert_eq!(recipients(&activities), vec![None]);
    }
}

#[cfg(test)]
mod auth_url_tests {
    use super::*;

    #[test]
    fn accepts_hackerone_https_urls() {
        assert!(ReqwestClient::ensure_api_url(&format!("{BASE_URL}/reports")).is_ok());
        assert!(
            ReqwestClient::ensure_api_url("https://api.hackerone.com/v1/me/organizations").is_ok()
        );
    }

    #[test]
    fn rejects_other_hosts_and_schemes() {
        // A tampered `links.next` pointing elsewhere must not receive the credentials.
        assert!(ReqwestClient::ensure_api_url("https://evil.example.com/v1/reports").is_err());
        // Look-alike hosts.
        assert!(ReqwestClient::ensure_api_url("https://api.hackerone.com.evil.com/v1").is_err());
        // Downgraded scheme.
        assert!(ReqwestClient::ensure_api_url("http://api.hackerone.com/v1/reports").is_err());
        // Garbage.
        assert!(ReqwestClient::ensure_api_url("not a url").is_err());
    }
}
