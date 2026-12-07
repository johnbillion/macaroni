use serde::Serialize;

// A triage bot posts an internal comment with its verdict on new reports, from the HackerOne
// account named in the `triage_bot_actor` setting. That account may post other comments too, so
// only ones carrying this marker count.
pub const COMMENT_MARKER: &str = "auto-triage";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "kebab-case")]
pub enum Verdict {
    Duplicate,
    Informative,
    NotApplicable,
    Valid { severity: Option<String> },
    NeedsHuman,
    Pending,
    Indeterminate,
}

// The verdict for a report from the bot's latest comment on it. A report with no comment is
// pending when it was opened after the bot's first comment anywhere in the program, and `None`
// when it predates the bot.
pub fn verdict_for(
    latest_comment: Option<&str>,
    report_created_at: &str,
    bot_first_comment_at: Option<&str>,
) -> Option<Verdict> {
    match (latest_comment, bot_first_comment_at) {
        (Some(message), _) => Some(parse(message)),
        (None, Some(started)) if report_created_at >= started => Some(Verdict::Pending),
        _ => None,
    }
}

// The first line of every comment is one of two forms, optionally with a fallback-model note in
// parentheses after "auto-triage":
//   Bot auto-triage — **Verdict: Valid – Medium**
//   Bot auto-triage could not reach a verdict (NEEDS-HUMAN). <free text>
fn parse(message: &str) -> Verdict {
    let first_line = message.lines().next().unwrap_or("");
    if first_line.contains("could not reach a verdict (NEEDS-HUMAN)") {
        return Verdict::NeedsHuman;
    }
    let Some(label) = first_line
        .split_once("**Verdict:")
        .and_then(|(_, rest)| rest.split_once("**"))
        .map(|(label, _)| label.trim())
    else {
        return Verdict::Indeterminate;
    };
    match label.to_ascii_lowercase().as_str() {
        "duplicate" => Verdict::Duplicate,
        "informative" => Verdict::Informative,
        "not applicable" => Verdict::NotApplicable,
        other => match other.strip_prefix("valid") {
            Some(rest) => {
                let severity = rest.trim_start_matches([' ', '–', '—', '-']).trim();
                Verdict::Valid {
                    severity: match severity {
                        "low" | "medium" | "high" | "critical" => Some(severity.to_string()),
                        _ => None,
                    },
                }
            }
            None => Verdict::Indeterminate,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(severity: &str) -> Verdict {
        Verdict::Valid {
            severity: Some(severity.into()),
        }
    }

    #[test]
    fn parses_each_verdict_form() {
        let cases = [
            (
                "Bot auto-triage — **Verdict: Duplicate**\nMethod: …",
                Verdict::Duplicate,
            ),
            (
                "Bot auto-triage — **Verdict: Informative**",
                Verdict::Informative,
            ),
            (
                "Bot auto-triage — **Verdict: Not Applicable**",
                Verdict::NotApplicable,
            ),
            (
                "Bot auto-triage — **Verdict: Valid – Medium**",
                valid("medium"),
            ),
            (
                "Bot auto-triage (on zai-org/GLM-5.3, fallback model — confirm before acting) — **Verdict: Valid – Critical**",
                valid("critical"),
            ),
            (
                "Bot auto-triage (on zai-org/GLM-5.3-Flash, fallback model — confirm before acting) — **Verdict: Duplicate**",
                Verdict::Duplicate,
            ),
            (
                "Bot auto-triage could not reach a verdict (NEEDS-HUMAN). This looks like a duplicate of #1, but …",
                Verdict::NeedsHuman,
            ),
            (
                "Bot auto-triage — **Verdict: Valid**",
                Verdict::Valid { severity: None },
            ),
            (
                "Bot auto-triage — **Verdict: Spam**",
                Verdict::Indeterminate,
            ),
            ("Bot auto-triage hit an error.", Verdict::Indeterminate),
        ];
        for (message, expected) in cases {
            assert_eq!(parse(message), expected, "{message}");
        }
    }

    #[test]
    fn a_report_without_a_comment_is_pending_only_after_the_bot_started() {
        let started = Some("2026-09-29T00:00:00.000Z");
        assert_eq!(
            verdict_for(None, "2026-11-01T00:00:00.000Z", started),
            Some(Verdict::Pending)
        );
        assert_eq!(verdict_for(None, "2026-01-01T00:00:00.000Z", started), None);
        assert_eq!(verdict_for(None, "2026-11-01T00:00:00.000Z", None), None);
        assert_eq!(
            verdict_for(
                Some("Bot auto-triage — **Verdict: Duplicate**"),
                "2025-01-01T00:00:00.000Z",
                started
            ),
            Some(Verdict::Duplicate)
        );
    }
}
