use chrono::Utc;
use serde_json::{Map, Value};
use ureq::http::StatusCode;
use widget_common::{ProviderError, Usage, UsageLimit, utils::parse_iso_datetime};

use crate::auth::{AuthError, OAuthToken, refresh_token};
use crate::config::USAGE_URL;
use crate::http::{ClaudeRequest, ClaudeResponse, usage_request};
use widget_common::utils::{readable_limit_name, truthy};

pub fn fetch_usage(
    mut token: OAuthToken,
    send: &impl Fn(ClaudeRequest) -> Result<ClaudeResponse, ProviderError>,
) -> Result<(Usage, OAuthToken), AuthError> {
    if token.is_expired(Utc::now().timestamp_millis()) {
        token = refresh_token(token, send)?;
    }
    let mut response = send(usage_request(&token.access_token())?)?;
    if response.status == StatusCode::UNAUTHORIZED {
        token = refresh_token(token, send)?;
        response = send(usage_request(&token.access_token())?)?;
    }
    let (limits, primary_key) = parse_limits(&response.json(USAGE_URL)?)?;
    Ok((
        Usage {
            limits,
            fetched_at: Utc::now(),
            primary_key,
            details: Vec::new(),
        },
        token,
    ))
}

const LEGACY_WINDOWS: [(&str, &str); 2] = [("five_hour", "session"), ("seven_day", "weekly_all")];

fn parse_limits(payload: &Value) -> Result<(Vec<UsageLimit>, Option<String>), ProviderError> {
    let invalid = || ProviderError::new("TypeError: Expected a recognizable usage response");
    let payload = payload.as_object().ok_or_else(invalid)?;
    let items = payload.get("limits").and_then(Value::as_array);
    if let Some(items) = items {
        let mut limits: Vec<_> = items.iter().filter_map(parse_limit).collect();
        if !limits.is_empty() {
            let primary = primary_key(&limits);
            limits.sort_by_key(|limit| !known_kind(&limit.key));
            return Ok((limits, primary));
        }
    }

    let known = LEGACY_WINDOWS.into_iter().filter_map(|(key, kind)| {
        let block = payload.get(key)?.as_object()?;
        let (label, short_label) = limit_labels(kind, None);
        legacy_limit(key, block, false, label, short_label)
    });
    let unknown = payload.iter().filter_map(|(key, value)| {
        if LEGACY_WINDOWS.iter().any(|(known, _)| known == key) {
            return None;
        }
        let block = value.as_object()?;
        let label = readable_limit_name(key).unwrap_or_else(|| "Limit".into());
        legacy_limit(key, block, true, label.clone(), label)
    });
    let limits: Vec<_> = known.chain(unknown).collect();
    if items.is_some()
        || !limits.is_empty()
        || LEGACY_WINDOWS
            .iter()
            .any(|(key, _)| payload.contains_key(*key))
    {
        let primary = primary_key(&limits);
        Ok((limits, primary))
    } else {
        Err(invalid())
    }
}

fn primary_key(limits: &[UsageLimit]) -> Option<String> {
    limits
        .iter()
        .find(|limit| limit.key == "session")
        .or_else(|| limits.first())
        .map(|limit| limit.key.clone())
}

fn known_kind(kind: &str) -> bool {
    matches!(kind, "session" | "weekly_all" | "weekly_scoped")
}

fn parse_limit(item: &Value) -> Option<UsageLimit> {
    let item = item.as_object()?;
    let kind = match item.get("kind") {
        None | Some(Value::Null) => "",
        Some(kind) => kind.as_str()?,
    };
    let name = item
        .get("scope")
        .and_then(|scope| scope.get("model"))
        .and_then(|model| model.get("display_name"));
    let utilization = percentage(item.get("percent"), known_kind(kind))?;
    let (label, short_label) = limit_labels(kind, Some(string_or(name, "scoped")));
    Some(UsageLimit {
        key: kind.into(),
        label,
        short_label,
        utilization,
        resets_at: parse_iso_datetime(item.get("resets_at")),
        severity: string_or(item.get("severity"), "normal").into(),
        is_active: item.get("is_active").is_some_and(truthy),
    })
}

fn legacy_limit(
    key: &str,
    block: &Map<String, Value>,
    numeric_only: bool,
    label: String,
    short_label: String,
) -> Option<UsageLimit> {
    let value = block.get("utilization");
    let utilization = if numeric_only {
        value?.as_f64()? / 100.0
    } else {
        percentage(value, true)?
    };
    Some(UsageLimit {
        key: key.into(),
        label,
        short_label,
        utilization,
        resets_at: parse_iso_datetime(block.get("resets_at")),
        severity: "normal".into(),
        is_active: true,
    })
}

fn limit_labels(kind: &str, name: Option<&str>) -> (String, String) {
    match kind {
        "session" => ("5-hour window".into(), "5h".into()),
        "weekly_all" => ("7-day window".into(), "7d".into()),
        "weekly_scoped" => {
            let name = name.unwrap_or("scoped");
            (format!("7-day · {name}"), name.into())
        }
        _ => {
            let label = readable_limit_name(kind).unwrap_or_else(|| "Limit".into());
            (label.clone(), label)
        }
    }
}

fn percentage(value: Option<&Value>, allow_missing: bool) -> Option<f64> {
    let value = match value {
        None | Some(Value::Null) if allow_missing => 0.0,
        Some(Value::Number(number)) => number.as_f64()?,
        Some(Value::String(text)) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    value.is_finite().then_some(value / 100.0)
}

fn string_or<'a>(value: Option<&'a Value>, default: &'a str) -> &'a str {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(payload: &str) -> Vec<UsageLimit> {
        parse_limits(&serde_json::from_str(payload).unwrap())
            .unwrap()
            .0
    }

    #[test]
    fn parses_current_limits_array() {
        let limits = fixture(include_str!("../tests/fixtures/limits-current.json"));
        assert_eq!(
            limits.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            ["session", "weekly_scoped"]
        );
        assert_eq!(limits[0].label, "5-hour window");
        assert_eq!(limits[0].short_label, "5h");
        assert!((limits[0].utilization - 0.37).abs() < f64::EPSILON);
        assert_eq!(
            limits[0].resets_at.unwrap().to_rfc3339(),
            "2026-09-21T18:30:00+00:00"
        );
        assert!(limits[0].is_active);
        assert_eq!(limits[1].label, "7-day · Opus");
        assert_eq!(limits[1].short_label, "Opus");
        assert_eq!(limits[1].resets_at, None);
        assert!(!limits[1].is_active);
        assert_eq!(limits[1].severity, "normal");
    }

    #[test]
    fn parses_legacy_blocks() {
        let limits = fixture(include_str!("../tests/fixtures/limits-legacy.json"));
        assert_eq!(
            limits.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            ["five_hour", "seven_day"]
        );
        assert!((limits[0].utilization - 0.125).abs() < f64::EPSILON);
        assert_eq!(limits[1].resets_at, None);
    }

    #[test]
    fn unknown_limit_kind_is_kept() {
        let limits = fixture(include_str!("../tests/fixtures/limits-unknown.json"));
        let [limit] = limits.as_slice() else {
            panic!("expected one limit");
        };
        assert_eq!(limit.label, "Future Quota");
        assert_eq!(limit.utilization, 0.25);
    }

    #[test]
    fn skips_non_objects_and_keeps_unclamped_limits() {
        let (limits, _) = parse_limits(&json!({
            "limits": [
                false,
                {"kind": "weekly_all", "percent": "140.5", "severity": "reached", "is_active": "yes"},
                {"kind": "weekly_scoped", "scope": {"model": {}}},
                {},
                {"kind": false, "percent": 1},
                {"kind": null, "percent": 1},
                {"kind": "session", "percent": "bad"},
                {"kind": "future_without_percent"},
                {"kind": "futureNull", "percent": null}
            ]
        }))
        .unwrap();
        assert_eq!(limits.len(), 3);
        assert_eq!(limits[0].label, "7-day window");
        assert_eq!(limits[0].utilization, 1.405);
        assert_eq!(limits[0].severity, "reached");
        assert!(limits[0].is_active);
        assert_eq!(limits[1].label, "7-day · scoped");
        assert_eq!(limits[2].label, "Limit");
        assert_eq!(limits[2].utilization, 0.01);
    }

    #[test]
    fn malformed_cosmetic_fields_keep_windows_with_defaults() {
        let (limits, _) = parse_limits(&json!({"limits": [
            {"kind": "weekly_scoped", "percent": 10, "scope": false},
            {"kind": "weekly_scoped", "percent": 20, "scope": {"model": 1}},
            {"kind": "weekly_scoped", "percent": 30, "scope": {"model": {"display_name": []}}, "severity": {}},
            {"kind": "future", "percent": 40, "scope": [], "severity": false}
        ]}))
        .unwrap();

        assert_eq!(limits.len(), 4);
        for (limit, utilization) in limits[..3].iter().zip([0.1, 0.2, 0.3]) {
            assert_eq!(limit.label, "7-day · scoped");
            assert_eq!(limit.short_label, "scoped");
            assert_eq!(limit.severity, "normal");
            assert_eq!(limit.utilization, utilization);
        }
        assert_eq!(limits[3].label, "Future");
        assert_eq!(limits[3].severity, "normal");
        assert_eq!(limits[3].utilization, 0.4);
    }

    #[test]
    fn null_percentage_defaults_to_zero_for_known_windows() {
        for (payload, key) in [
            (
                json!({"limits": [
                    {"kind": "weekly_all", "percent": null},
                    {"kind": "future", "percent": null}
                ]}),
                "weekly_all",
            ),
            (
                json!({
                    "seven_day": {"utilization": null},
                    "future": {"utilization": null}
                }),
                "seven_day",
            ),
        ] {
            let (limits, _) = parse_limits(&payload).unwrap();
            assert_eq!(limits.len(), 1);
            assert_eq!(limits[0].key, key);
            assert_eq!(limits[0].utilization, 0.0);
        }
    }

    #[test]
    fn primary_prefers_session_then_the_first_valid_limit_in_response_order() {
        let mut payload = json!({"limits": [
            {"kind": "session", "percent": "bad"},
            {"kind": "future", "percent": 80},
            {"kind": "weekly_all", "percent": 10}
        ]});

        let (limits, primary) = parse_limits(&payload).unwrap();

        assert_eq!(limits[0].key, "weekly_all");
        assert_eq!(primary.as_deref(), Some("future"));

        payload["limits"][0]["percent"] = json!(30);
        let (_, primary) = parse_limits(&payload).unwrap();

        assert_eq!(primary.as_deref(), Some("session"));
    }

    #[test]
    fn keeps_only_reported_windows_in_known_then_response_order() {
        let (limits, _) = parse_limits(&json!({"limits": [
            {"kind": "zFuture", "percent": 4},
            {"kind": "weekly_all"},
            {"kind": "a-future", "percent": 2},
            {"kind": "session", "percent": 3}
        ]}))
        .unwrap();
        let keys: Vec<_> = limits.iter().map(|limit| limit.key.as_str()).collect();
        assert_eq!(keys, ["weekly_all", "session", "zFuture", "a-future"]);
        assert_eq!(limits[0].utilization, 0.0);
        assert_eq!(limits[2].label, "Z Future");

        let (weekly, _) =
            parse_limits(&json!({"five_hour": null, "seven_day": {"utilization": 8}})).unwrap();
        assert_eq!(weekly.len(), 1);
        assert_eq!(weekly[0].label, "7-day window");

        let (legacy, _) = parse_limits(&json!({
            "newQuota": {"utilization": 3},
            "seven_day": {},
            "extra_usage": {"utilization": null}
        }))
        .unwrap();
        let keys: Vec<_> = legacy.iter().map(|limit| limit.key.as_str()).collect();
        assert_eq!(keys, ["seven_day", "newQuota"]);
        assert_eq!(legacy[1].label, "New Quota");
    }

    #[test]
    fn legacy_blocks_are_selected_by_numeric_utilization() {
        let (limits, _) = parse_limits(&json!({
            "spend": {"utilization": 10},
            "meter": {"utilization": 20},
            "seven_day_breakdown": {"utilization": 30},
            "weekly_scoped_shares": {"utilization": 40},
            "metadata": {"amount": 100}
        }))
        .unwrap();

        assert_eq!(
            limits
                .iter()
                .map(|limit| (limit.key.as_str(), limit.utilization))
                .collect::<Vec<_>>(),
            [
                ("spend", 0.1),
                ("meter", 0.2),
                ("seven_day_breakdown", 0.3),
                ("weekly_scoped_shares", 0.4)
            ]
        );
    }

    #[test]
    fn accepts_empty_containers_and_rejects_unrecognizable_responses() {
        for payload in [
            json!({"limits": [null, false]}),
            json!({"limits": []}),
            json!({"five_hour": null}),
        ] {
            let (limits, primary) = parse_limits(&payload).unwrap();
            assert!(limits.is_empty());
            assert!(primary.is_none());
        }
        assert!(
            parse_limits(&json!({"limits": {}, "extra_usage": {"utilization": null}})).is_err()
        );
    }
}
