use serde::Serialize;
use serde_json::Value;

/// One row in the report: a single metric for a provider.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub provider: String,
    pub metric: String,
    pub value: String,
    pub detail: String,
    /// Prepaid USD balance for this row, when the metric is a balance
    /// denominated in USD (used by `--total`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
    /// Fraction of a limit/allowance already consumed, 0.0–100.0, for rows
    /// that report one (used by `--warn`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
}

impl Row {
    pub fn ok(
        provider: impl Into<String>,
        metric: impl Into<String>,
        value: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            metric: metric.into(),
            value: value.into(),
            detail: detail.into(),
            usd: None,
            percent: None,
        }
    }

    /// Builder-style: attach a prepaid USD amount to this row.
    pub fn with_usd(mut self, v: f64) -> Self {
        self.usd = Some(v);
        self
    }

    /// Builder-style: attach the used fraction of a limit (0.0–100.0) to
    /// this row.
    pub fn with_percent(mut self, v: f64) -> Self {
        self.percent = Some(v);
        self
    }

    pub fn err(provider: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            metric: "error".into(),
            value: "—".into(),
            detail: error.into(),
            usd: None,
            percent: None,
        }
    }

    pub fn note(
        provider: impl Into<String>,
        metric: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            metric: metric.into(),
            value: "n/a".into(),
            detail: detail.into(),
            usd: None,
            percent: None,
        }
    }
}

pub type ProviderResult = Vec<Row>;

const HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// GET `url` and return the HTTP status without parsing the body.
/// Used by custom providers, whose endpoints may not return JSON.
pub(crate) async fn http_status(
    url: &str,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<u16, String> {
    let mut req = client().get(url);
    if let Some(token) = bearer {
        req = req.bearer_auth(token);
    }
    for (k, v) in extra_headers {
        req = req.header(*k, *v);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    Ok(resp.status().as_u16())
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent(concat!("inference-usage/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build HTTP client")
}

async fn get_json(
    url: &str,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<Value, String> {
    let mut req = client().get(url);
    if let Some(token) = bearer {
        req = req.bearer_auth(token);
    }
    for (k, v) in extra_headers {
        req = req.header(*k, *v);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed to read body: {e}"))?;
    if !status.is_success() {
        let snippet: String = body.chars().take(200).collect();
        return Err(format!("HTTP {status}: {snippet}"));
    }
    serde_json::from_str(&body).map_err(|e| format!("invalid JSON: {e}"))
}

/// Look up a credential: the environment first (in order), then the
/// `[credentials]` table of the user config written by `inference-usage add`.
pub(crate) fn env_opt(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))
        .or_else(|| crate::custom::stored_credential(names))
}

fn fmt_usd(v: f64) -> String {
    format!("${v:.2}")
}

fn fmt_micro_cents(v: f64) -> String {
    // OpenCode amounts are in micro-cents: 100_000_000 = $1
    fmt_usd(v / 100_000_000.0)
}

// ---------- OpenRouter ----------

pub async fn openrouter() -> ProviderResult {
    const P: &str = "OpenRouter";
    let key = env_opt(&["OPENROUTER_API_KEY"]);
    let management_key = env_opt(&["OPENROUTER_MANAGEMENT_KEY"]);
    if key.is_none() && management_key.is_none() {
        return vec![Row::note(
            P,
            "status",
            "set OPENROUTER_API_KEY (and optionally OPENROUTER_MANAGEMENT_KEY) to enable",
        )];
    }

    let mut rows = Vec::new();

    // Account-wide credits (requires a management key).
    let has_mgmt = management_key.is_some();
    if let Some(mgmt) = management_key.or_else(|| key.clone()) {
        match get_json("https://openrouter.ai/api/v1/credits", Some(&mgmt), &[]).await {
            Ok(json) => {
                let data = &json["data"];
                let total = data["total_credits"].as_f64();
                let used = data["total_usage"].as_f64();
                match (total, used) {
                    (Some(t), Some(u)) => {
                        rows.push(
                            Row::ok(
                                P,
                                "balance",
                                fmt_usd(t - u),
                                format!("{} purchased − {} used", fmt_usd(t), fmt_usd(u)),
                            )
                            .with_usd(t - u),
                        );
                        rows.push(Row::ok(
                            P,
                            "total usage",
                            fmt_usd(u),
                            "account-wide, all time",
                        ));
                    }
                    _ => rows.push(Row::err(P, format!("unexpected credits payload: {data}"))),
                }
            }
            Err(e) => {
                if has_mgmt {
                    rows.push(Row::err(P, format!("credits endpoint: {e}")));
                } else {
                    // The key we tried was a regular key, which cannot read account credits.
                    rows.push(Row::note(
                        P,
                        "credits",
                        "requires a management key (set OPENROUTER_MANAGEMENT_KEY); skipping",
                    ));
                }
            }
        }
    }

    // Per-key usage and limit (works with any key).
    if let Some(k) = key {
        match get_json("https://openrouter.ai/api/v1/auth/key", Some(&k), &[]).await {
            Ok(json) => {
                let d = &json["data"];
                if let Some(limit) = d["limit"].as_f64() {
                    let remaining = d["limit_remaining"].as_f64().unwrap_or(limit);
                    let mut row = Row::ok(
                        P,
                        "key limit",
                        fmt_usd(remaining),
                        format!(
                            "of {} limit remaining; resets {}",
                            fmt_usd(limit),
                            d["limit_reset"].as_str().unwrap_or("n/a")
                        ),
                    );
                    if limit > 0.0 {
                        row = row.with_percent((limit - remaining) / limit * 100.0);
                    }
                    rows.push(row);
                } else {
                    rows.push(Row::ok(
                        P,
                        "key limit",
                        "unlimited",
                        "no limit set on this key",
                    ));
                }
                rows.push(Row::ok(
                    P,
                    "usage (daily)",
                    fmt_usd(d["usage_daily"].as_f64().unwrap_or(0.0)),
                    String::new(),
                ));
                rows.push(Row::ok(
                    P,
                    "usage (weekly)",
                    fmt_usd(d["usage_weekly"].as_f64().unwrap_or(0.0)),
                    String::new(),
                ));
                rows.push(Row::ok(
                    P,
                    "usage (monthly)",
                    fmt_usd(d["usage_monthly"].as_f64().unwrap_or(0.0)),
                    String::new(),
                ));
            }
            Err(e) => rows.push(Row::err(P, format!("key endpoint: {e}"))),
        }
    }

    rows
}

// ---------- Ollama Cloud ----------

pub async fn ollama_cloud() -> ProviderResult {
    const P: &str = "Ollama Cloud";
    let Some(key) = env_opt(&["OLLAMA_API_KEY"]) else {
        return vec![Row::note(P, "status", "set OLLAMA_API_KEY to enable")];
    };

    let mut rows = Vec::new();

    match get_json("https://ollama.com/api/balance", Some(&key), &[]).await {
        Ok(json) => {
            if let Some(inc) = json.get("included") {
                let bal = inc["balance_usd"].as_f64().unwrap_or(0.0);
                let allow = inc["allowance_usd"].as_f64().unwrap_or(0.0);
                let until = inc["period"]["until"].as_str().unwrap_or("?").to_string();
                let mut row = Row::ok(
                    P,
                    "included balance",
                    format!("{} / {}", fmt_usd(bal), fmt_usd(allow)),
                    format!("resets {until}"),
                );
                if allow > 0.0 {
                    row = row.with_percent(((allow - bal) / allow * 100.0).max(0.0));
                }
                rows.push(row);
            }
            if let Some(p) = json.get("purchased") {
                let purchased = p["balance_usd"].as_f64().unwrap_or(0.0);
                rows.push(
                    Row::ok(
                        P,
                        "purchased balance",
                        fmt_usd(purchased),
                        "pay-as-you-go credits",
                    )
                    .with_usd(purchased),
                );
            }
        }
        Err(e) => rows.push(Row::err(P, format!("balance endpoint: {e}"))),
    }

    match get_json("https://ollama.com/api/usage?range=30d", Some(&key), &[]).await {
        Ok(json) => {
            if let Some(t) = json.get("totals") {
                let reqs = t["request_count"].as_u64().unwrap_or(0);
                let cost = t["usage_usd"].as_f64().unwrap_or(0.0);
                let tin = t["input_tokens"].as_u64().unwrap_or(0);
                let tout = t["output_tokens"].as_u64().unwrap_or(0);
                rows.push(Row::ok(
                    P,
                    "usage (30d)",
                    fmt_usd(cost),
                    format!("{reqs} requests · {tin} in / {tout} out tokens"),
                ));
            }
        }
        Err(e) => rows.push(Row::err(P, format!("usage endpoint: {e}"))),
    }

    rows
}

// ---------- OpenCode Go (subscription windows) ----------

pub async fn opencode_go() -> ProviderResult {
    const P: &str = "OpenCode Go";
    let Some(key) = env_opt(&["OPENCODE_GO_API_KEY", "OPENCODE_API_KEY"]) else {
        return vec![Row::note(
            P,
            "status",
            "set OPENCODE_GO_API_KEY (or OPENCODE_API_KEY) to enable",
        )];
    };

    match get_json("https://opencode.ai/zen/go/v1/usage", Some(&key), &[]).await {
        Ok(json) => parse_go_usage(P, &json),
        Err(e) if e.starts_with("HTTP 403") || e.starts_with("HTTP 401") => {
            vec![Row::note(
                P,
                "status",
                "key has no Go subscription (or it expired) — see opencode.ai/console",
            )]
        }
        Err(e) => vec![Row::err(P, format!("usage endpoint: {e}"))],
    }
}

/// The exact schema of /zen/go/v1/usage is not officially documented, so parse
/// defensively: look for rolling/weekly/monthly objects at the top level or
/// under common wrapper keys.
fn parse_go_usage(p: &'static str, json: &Value) -> ProviderResult {
    let root = ["usage", "data", "windows"]
        .iter()
        .find_map(|k| json.get(*k))
        .unwrap_or(json);

    let mut rows = Vec::new();
    for (label, keys) in [
        (
            "5h window",
            &["rolling", "five_hour", "fiveHour", "session", "5h"][..],
        ),
        ("weekly", &["weekly", "week"][..]),
        ("monthly", &["monthly", "month"][..]),
    ] {
        let Some(window) = keys.iter().find_map(|k| root.get(*k)) else {
            continue;
        };
        let percent = window
            .get("percent")
            .and_then(Value::as_f64)
            .or_else(|| window.get("percentUsed").and_then(Value::as_f64))
            .or_else(|| {
                let used = window.get("usedMicroCents").and_then(Value::as_f64)?;
                let limit = window.get("limitMicroCents").and_then(Value::as_f64)?;
                (limit > 0.0).then(|| used / limit * 100.0)
            });
        let resets = window
            .get("resetsAt")
            .or_else(|| window.get("resets_at"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        match percent {
            Some(pct) => rows.push(
                Row::ok(
                    p,
                    label,
                    format!("{pct:.0}% used"),
                    format!("resets {resets}"),
                )
                .with_percent(pct),
            ),
            None => rows.push(Row::note(
                p,
                label,
                format!("unrecognized window shape: {window}"),
            )),
        }
    }

    if rows.is_empty() {
        rows.push(Row::err(p, format!("unrecognized usage payload: {json}")));
    }
    rows
}

// ---------- OpenCode Zen (prepaid balance) ----------

pub async fn opencode_zen() -> ProviderResult {
    const P: &str = "OpenCode Zen";

    // Path 1: bearer API key against the console billing endpoint.
    if let Some(key) = env_opt(&["OPENCODE_ZEN_API_KEY", "OPENCODE_API_KEY"]) {
        match get_json(
            "https://opencode.ai/console/api/billing/status",
            Some(&key),
            &[],
        )
        .await
        {
            Ok(json) => return parse_zen_billing(P, &json),
            Err(e) => {
                if env_opt(&["OPENCODE_CONSOLE_COOKIE"]).is_none() {
                    return vec![Row::err(P, format!("billing endpoint: {e}"))];
                }
            }
        }
    }

    // Path 2: console session cookie + workspace id.
    if let Some(cookie) = env_opt(&["OPENCODE_CONSOLE_COOKIE"]) {
        let cookie_header = if cookie.contains('=') {
            cookie
        } else {
            format!("__Host-console_session={cookie}")
        };
        let org = match env_opt(&["OPENCODE_WORKSPACE_ID"]) {
            Some(id) => Some(id),
            None => match get_json(
                "https://opencode.ai/console/api/orgs",
                None,
                &[("cookie", &cookie_header)],
            )
            .await
            {
                Ok(json) => first_org_id(&json),
                Err(e) => return vec![Row::err(P, format!("orgs endpoint: {e}"))],
            },
        };
        let Some(org) = org else {
            return vec![Row::err(
                P,
                "no workspace found in /console/api/orgs (set OPENCODE_WORKSPACE_ID)",
            )];
        };
        return match get_json(
            "https://opencode.ai/console/api/billing/status",
            None,
            &[("cookie", &cookie_header), ("x-org-id", &org)],
        )
        .await
        {
            Ok(json) => parse_zen_billing(P, &json),
            Err(e) => vec![Row::err(P, format!("billing endpoint: {e}"))],
        };
    }

    vec![Row::note(
        P,
        "status",
        "set OPENCODE_API_KEY (bearer) or OPENCODE_CONSOLE_COOKIE to enable",
    )]
}

fn first_org_id(json: &Value) -> Option<String> {
    // Tolerate either a bare array or { data/orgs/workspaces: [...] }
    let arr = json.as_array().cloned().or_else(|| {
        ["data", "orgs", "workspaces", "organizations"]
            .iter()
            .find_map(|k| json.get(*k).and_then(Value::as_array).cloned())
    })?;
    let first = arr.first()?;
    first
        .get("id")
        .or_else(|| first.get("orgId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn parse_zen_billing(p: &'static str, json: &Value) -> ProviderResult {
    let balance = json
        .get("balanceMicroCents")
        .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()));
    let available = json
        .get("availableMicroCents")
        .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()));
    match balance {
        Some(b) => {
            let mut detail = json
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("prepaid")
                .to_string();
            if let Some(a) = available {
                detail.push_str(&format!(" · available {}", fmt_micro_cents(a)));
            }
            vec![Row::ok(p, "balance", fmt_micro_cents(b), detail).with_usd(b / 100_000_000.0)]
        }
        None => vec![Row::err(p, format!("unrecognized billing payload: {json}"))],
    }
}

// ---------- DeepSeek (prepaid balance) ----------

pub async fn deepseek() -> ProviderResult {
    const P: &str = "DeepSeek";
    let Some(key) = env_opt(&["DEEPSEEK_API_KEY"]) else {
        return vec![Row::note(P, "status", "set DEEPSEEK_API_KEY to enable")];
    };

    match get_json("https://api.deepseek.com/user/balance", Some(&key), &[]).await {
        Ok(json) => parse_deepseek_balance(P, &json),
        Err(e) => vec![Row::err(P, format!("balance endpoint: {e}"))],
    }
}

/// Parse the /user/balance payload. Amounts are strings and the currency comes
/// from the payload (CNY or USD), so format them as "<currency> <amount>"
/// rather than with the hardcoded-$ fmt_usd helper.
fn parse_deepseek_balance(p: &'static str, json: &Value) -> ProviderResult {
    let Some(infos) = json.get("balance_infos").and_then(Value::as_array) else {
        return vec![Row::err(p, format!("unexpected balance payload: {json}"))];
    };

    let mut rows = Vec::new();
    for info in infos {
        let (Some(currency), Some(total)) = (
            info.get("currency").and_then(Value::as_str),
            info.get("total_balance").and_then(Value::as_str),
        ) else {
            rows.push(Row::err(p, format!("unexpected balance entry: {info}")));
            continue;
        };
        let granted = info
            .get("granted_balance")
            .and_then(Value::as_str)
            .unwrap_or("0");
        let topped_up = info
            .get("topped_up_balance")
            .and_then(Value::as_str)
            .unwrap_or("0");
        let mut row = Row::ok(
            p,
            "balance",
            format!("{currency} {total}"),
            format!("granted {currency} {granted} · topped up {currency} {topped_up}"),
        );
        if currency == "USD" {
            if let Ok(v) = total.parse::<f64>() {
                row = row.with_usd(v);
            }
        }
        rows.push(row);
    }
    if rows.is_empty() {
        rows.push(Row::err(
            p,
            format!("no balance entries in payload: {json}"),
        ));
    }

    if json
        .get("is_available")
        .and_then(Value::as_bool)
        .map(|a| !a)
        .unwrap_or(false)
    {
        rows.push(Row::note(
            p,
            "availability",
            "account has no available balance",
        ));
    }
    rows.push(Row::ok(
        p,
        "api key",
        "valid",
        "authenticated against api.deepseek.com",
    ));
    rows
}

// ---------- Cerebras ----------

pub async fn cerebras() -> ProviderResult {
    const P: &str = "Cerebras";
    let Some(key) = env_opt(&["CEREBRAS_API_KEY"]) else {
        return vec![Row::note(
            P,
            "status",
            "set CEREBRAS_API_KEY to enable (auth check only)",
        )];
    };

    // Cerebras has no public usage/billing API; it only exposes an
    // OpenAI-compatible surface. We verify the key and point at the console.
    match get_json("https://api.cerebras.ai/v1/models", Some(&key), &[]).await {
        Ok(_) => vec![
            Row::ok(
                P,
                "api key",
                "valid",
                "authenticated against api.cerebras.ai",
            ),
            Row::note(
                P,
                "usage & credits",
                "no public API — check cloud.cerebras.ai → Analytics / Billing",
            ),
        ],
        Err(e) => vec![Row::err(P, format!("auth check failed: {e}"))],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_usd_sets_amount_and_defaults_to_none() {
        let row = Row::ok("P", "balance", "$1.50", "prepaid").with_usd(1.5);
        assert_eq!(row.usd, Some(1.5));
        // Constructors default to None.
        assert_eq!(Row::ok("P", "m", "v", "d").usd, None);
        assert_eq!(Row::err("P", "boom").usd, None);
        assert_eq!(Row::note("P", "status", "set X to enable").usd, None);
    }

    #[test]
    fn deepseek_balance_cny() {
        let json: Value = serde_json::from_str(
            r#"{"is_available": true, "balance_infos": [{"currency": "CNY", "total_balance": "110.00", "granted_balance": "10.00", "topped_up_balance": "100.00"}]}"#,
        )
        .unwrap();
        let rows = parse_deepseek_balance("DeepSeek", &json);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].metric, "balance");
        assert_eq!(rows[0].value, "CNY 110.00");
        assert_eq!(rows[0].detail, "granted CNY 10.00 · topped up CNY 100.00");
        assert_eq!(rows[0].usd, None);
        assert_eq!(rows[1].metric, "api key");
        assert_eq!(rows[1].value, "valid");
    }

    #[test]
    fn deepseek_balance_usd() {
        let json: Value = serde_json::from_str(
            r#"{"is_available": true, "balance_infos": [{"currency": "USD", "total_balance": "14.23", "granted_balance": "0.00", "topped_up_balance": "14.23"}]}"#,
        )
        .unwrap();
        let rows = parse_deepseek_balance("DeepSeek", &json);
        assert_eq!(rows[0].value, "USD 14.23");
        assert_eq!(rows[0].detail, "granted USD 0.00 · topped up USD 14.23");
        assert_eq!(rows[0].usd, Some(14.23));
    }

    #[test]
    fn deepseek_balance_unavailable() {
        let json: Value = serde_json::from_str(
            r#"{"is_available": false, "balance_infos": [{"currency": "CNY", "total_balance": "0.00", "granted_balance": "0.00", "topped_up_balance": "0.00"}]}"#,
        )
        .unwrap();
        let rows = parse_deepseek_balance("DeepSeek", &json);
        assert!(
            rows.iter()
                .any(|r| r.metric == "availability" && r.value == "n/a"),
            "expected an availability note when is_available is false"
        );
    }

    #[test]
    fn deepseek_balance_missing_infos_errors() {
        let json: Value = serde_json::from_str(r#"{"is_available": true}"#).unwrap();
        let rows = parse_deepseek_balance("DeepSeek", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].metric, "error");
        assert!(rows[0].detail.contains("unexpected balance payload"));
    }
}

#[cfg(test)]
mod parser_tests {
    use super::{first_org_id, parse_go_usage, parse_zen_billing};
    use serde_json::json;

    // ---------- parse_go_usage ----------

    #[test]
    fn parse_go_usage_top_level_windows() {
        let json = json!({
            "rolling": { "percent": 42.0, "resetsAt": "2026-01-01T00:00:00Z" },
            "weekly": { "percent": 10.0, "resetsAt": "2026-01-07T00:00:00Z" },
            "monthly": { "percent": 5.0, "resetsAt": "2026-02-01T00:00:00Z" },
        });
        let rows = parse_go_usage("OpenCode Go", &json);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].provider, "OpenCode Go");
        assert_eq!(rows[0].metric, "5h window");
        assert_eq!(rows[0].value, "42% used");
        assert_eq!(rows[0].detail, "resets 2026-01-01T00:00:00Z");
        assert_eq!(rows[1].metric, "weekly");
        assert_eq!(rows[1].value, "10% used");
        assert_eq!(rows[2].metric, "monthly");
        assert_eq!(rows[2].value, "5% used");
        assert!(rows.iter().all(|r| r.provider == "OpenCode Go"));
    }

    #[test]
    fn parse_go_usage_wrapped_usage_microcents() {
        let json = json!({
            "usage": {
                "rolling": { "usedMicroCents": 25, "limitMicroCents": 100 }
            }
        });
        let rows = parse_go_usage("OpenCode Go", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].metric, "5h window");
        // 25 / 100 * 100 = 25%
        assert_eq!(rows[0].value, "25% used");
        assert_eq!(rows[0].detail, "resets ?");
    }

    #[test]
    fn parse_go_usage_percent_used_camel_case() {
        let json = json!({
            "weekly": { "percentUsed": 60.0, "resets_at": "2026-01-08T00:00:00Z" }
        });
        let rows = parse_go_usage("OpenCode Go", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].metric, "weekly");
        assert_eq!(rows[0].value, "60% used");
        assert_eq!(rows[0].detail, "resets 2026-01-08T00:00:00Z");
    }

    #[test]
    fn parse_go_usage_window_without_percent_is_noted() {
        let json = json!({ "rolling": { "foo": "bar" } });
        let rows = parse_go_usage("OpenCode Go", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].metric, "5h window");
        assert_eq!(rows[0].value, "n/a");
        assert!(rows[0].detail.contains("unrecognized window shape"));
    }

    #[test]
    fn parse_go_usage_unrecognized_payload_errors() {
        let json = json!({ "unexpected": true });
        let rows = parse_go_usage("OpenCode Go", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "OpenCode Go");
        assert_eq!(rows[0].metric, "error");
        assert_eq!(rows[0].value, "—");
        assert!(rows[0].detail.starts_with("unrecognized usage payload: "));
    }

    // ---------- first_org_id ----------

    #[test]
    fn first_org_id_bare_array() {
        let json = json!([
            { "id": "org_123" },
            { "id": "org_456" }
        ]);
        assert_eq!(first_org_id(&json).as_deref(), Some("org_123"));
    }

    #[test]
    fn first_org_id_orgs_wrapper() {
        let json = json!({ "orgs": [ { "orgId": "org_789" } ] });
        assert_eq!(first_org_id(&json).as_deref(), Some("org_789"));
    }

    #[test]
    fn first_org_id_empty_array_is_none() {
        let json = json!([]);
        assert_eq!(first_org_id(&json), None);
    }

    #[test]
    fn first_org_id_entry_without_id_is_none() {
        let json = json!([{ "name": "Acme" }]);
        assert_eq!(first_org_id(&json), None);
        let json = json!({ "orgs": [] });
        assert_eq!(first_org_id(&json), None);
        let json = json!({});
        assert_eq!(first_org_id(&json), None);
    }

    // ---------- parse_zen_billing ----------

    #[test]
    fn parse_zen_billing_numeric_balance() {
        let json = json!({ "balanceMicroCents": 100_000_000 });
        let rows = parse_zen_billing("OpenCode Zen", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "OpenCode Zen");
        assert_eq!(rows[0].metric, "balance");
        assert_eq!(rows[0].value, "$1.00");
        assert_eq!(rows[0].detail, "prepaid");
    }

    #[test]
    fn parse_zen_billing_string_balance() {
        let json = json!({ "balanceMicroCents": "250000000" });
        let rows = parse_zen_billing("OpenCode Zen", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value, "$2.50");
    }

    #[test]
    fn parse_zen_billing_mode_and_available_in_detail() {
        let json = json!({
            "balanceMicroCents": 50_000_000,
            "availableMicroCents": 30_000_000,
            "mode": "paygo"
        });
        let rows = parse_zen_billing("OpenCode Zen", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value, "$0.50");
        assert_eq!(rows[0].detail, "paygo · available $0.30");
    }

    #[test]
    fn parse_zen_billing_missing_balance_errors() {
        let json = json!({ "mode": "prepaid" });
        let rows = parse_zen_billing("OpenCode Zen", &json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].metric, "error");
        assert_eq!(rows[0].value, "—");
        assert!(rows[0].detail.starts_with("unrecognized billing payload: "));
    }
}
