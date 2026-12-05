use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;
use std::{collections::HashMap, time::Duration};

pub(super) const LABEL: &str = "Grok Build (Cursor)";
const API: &str = "https://api2.cursor.sh";
const PAGE_SIZE: usize = 1000;

pub(crate) struct Account {
    key: String,
    rows: Vec<UsageRecord>,
}

pub(crate) async fn read_configured() -> Option<Result<Account, String>> {
    let key = crate::external_agents::overrides::env_for("grok")
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("CURSOR_API_KEY"))
        .map(|(_, v)| v)
        .or_else(|| std::env::var("CURSOR_API_KEY").ok())?;
    if key.trim().is_empty() {
        return None;
    }
    Some(
        read(
            API,
            key.trim(),
            chrono::Utc::now().timestamp_millis(),
            PAGE_SIZE,
        )
        .await,
    )
}

async fn post(
    client: &reqwest::Client,
    url: String,
    token: &str,
    body: Value,
) -> Result<Value, String> {
    let response = client
        .post(url)
        .bearer_auth(token)
        .header("connect-protocol-version", "1")
        .json(&body)
        .send()
        .await
        .map_err(|_| "Cursor account request failed")?;
    if !response.status().is_success() {
        return Err(format!(
            "Cursor account returned HTTP {}",
            response.status().as_u16()
        ));
    }
    let data: Value = response
        .json()
        .await
        .map_err(|_| "Invalid Cursor account response")?;
    if !data.is_object()
        || ["error", "code", "message"]
            .iter()
            .any(|k| data.get(k).is_some())
    {
        return Err("Invalid Cursor account response".into());
    }
    Ok(data)
}

async fn read(api: &str, key: &str, end: i64, page_size: usize) -> Result<Account, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "Cursor HTTP client unavailable")?;
    let auth = post(
        &client,
        format!("{api}/auth/exchange_user_api_key"),
        key,
        json!({}),
    )
    .await?;
    let token = auth["accessToken"]
        .as_str()
        .ok_or("Invalid Cursor authentication")?;
    let claims = token
        .split('.')
        .nth(1)
        .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .ok_or("Invalid Cursor authentication")?;
    let subject = claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing Cursor account")?;
    let account = identity(&["cursor-account", subject]);
    let rpc = |method: &str, body| {
        post(
            &client,
            format!("{api}/aiserver.v1.DashboardService/{method}"),
            token,
            body,
        )
    };
    let (me, teams) = tokio::try_join!(rpc("GetMe", json!({})), rpc("GetTeams", json!({})))?;
    let user = me["userId"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or("Missing Cursor user")?;
    let mut scopes = std::collections::BTreeSet::from([None]);
    if let Some(teams) = teams.get("teams") {
        for team in teams.as_array().ok_or("Invalid Cursor teams")? {
            scopes.insert(Some(
                team["id"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or("Invalid Cursor team")?,
            ));
        }
    }
    let mut rows = Vec::new();
    for team in scopes {
        let mut pages = Vec::new();
        let mut prior = Vec::new();
        let mut total = None;
        let mut count = 0;
        for page in 1usize.. {
            let bound = total.map_or(1000, |n: usize| {
                n.div_ceil(page_size).saturating_mul(2).saturating_add(1)
            });
            if page > bound {
                return Err("Cursor usage pagination exceeded its expected size".into());
            }
            let mut body =
                json!({"page":page,"pageSize":page_size,"startDate":"0","endDate":end.to_string()});
            if let Some(id) = team {
                body["teamId"] = json!(id);
                body["userId"] = json!(user);
            }
            let mut data = rpc("GetFilteredUsageEvents", body).await?;
            let empty = data.as_object().is_some_and(|d| d.is_empty());
            if let Some(n) = data.get("totalUsageEventsCount") {
                let n = n
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("Invalid Cursor usage count")?;
                if total.is_some_and(|prev| prev != n) {
                    return Err("Cursor usage changed during pagination".into());
                }
                total = Some(n);
            } else if empty && total.is_none() {
                total = Some(0);
            }
            let count_only = data
                .as_object()
                .is_some_and(|d| d.len() == 1 && d.contains_key("totalUsageEventsCount"));
            let events = match data.get_mut("usageEventsDisplay").map(Value::take) {
                Some(Value::Array(events)) if events.len() <= page_size => events,
                None if empty || count_only => Vec::new(),
                _ => return Err("Invalid Cursor usage page".into()),
            };
            let overlap = (1..=prior.len().min(events.len()))
                .rev()
                .find(|&n| prior[prior.len() - n..] == events[..n])
                .unwrap_or(0);
            let normalized = events
                .iter()
                .map(|v| billed_event(&account, team, v, end))
                .collect::<Result<Vec<_>, _>>()?;
            count += events.len();
            let last = events.len() < page_size;
            pages.push((overlap, normalized));
            prior = events;
            if last {
                break;
            }
        }
        let mut excess = count
            .checked_sub(total.unwrap_or(count))
            .ok_or("Incomplete Cursor usage pages")?;
        let mut occurrences = HashMap::new();
        for (overlap, events) in pages {
            let skip = excess.min(overlap);
            excess -= skip;
            for mut row in events.into_iter().skip(skip).flatten() {
                let occurrence = occurrences.entry(row.id.clone()).or_insert(0usize);
                row.id = format!("{}:{occurrence}", row.id);
                *occurrence += 1;
                rows.push(row);
            }
        }
        if excess != 0 {
            return Err("Inconsistent Cursor page boundaries".into());
        }
    }
    Ok(Account { key: account, rows })
}

fn billed_event(
    account: &str,
    team: Option<u64>,
    event: &Value,
    end: i64,
) -> Result<Option<UsageRecord>, String> {
    let u = &event["tokenUsage"];
    if u.is_null() {
        return Ok(None);
    }
    if !u.is_object() {
        return Err("Invalid Cursor token totals".into());
    }
    for key in [
        "inputTokens",
        "outputTokens",
        "cacheReadTokens",
        "cacheWriteTokens",
        "totalCents",
    ] {
        if u.get(key)
            .is_some_and(|v| v.as_f64().is_none_or(|n| n < 0.0))
        {
            return Err("Invalid Cursor token totals".into());
        }
    }
    let at = event["timestamp"]
        .as_i64()
        .or_else(|| event["timestamp"].as_str()?.parse().ok())
        .ok_or("Invalid Cursor event timestamp")?;
    let model = event["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing Cursor event model")?;
    if at < 1 || at > end {
        return Ok(None);
    }
    let session = string(event, "conversationId");
    let n = |k: &str| u[k].as_f64().unwrap_or(0.) as u64;
    let counts = [
        n("inputTokens"),
        n("outputTokens"),
        n("cacheReadTokens"),
        n("cacheWriteTokens"),
    ];
    let usd = u["totalCents"].as_f64().map(|v| v / 100.);
    let key = identity(&[
        account,
        &json!([team, at, model, session, counts, usd]).to_string(),
    ]);
    let mut row = record(
        "cursor",
        session,
        &key,
        model,
        at,
        tokens(counts[0], counts[1], counts[2], counts[3], false),
        usd,
    );
    if let Some(row) = &mut row {
        row.conversation_id = (!session.is_empty()).then(|| format!("{account}:{session}"));
    }
    Ok(row)
}

pub(crate) fn save(
    db: &mut rusqlite::Connection,
    account: Result<Account, String>,
) -> SourceReport {
    let mut report = SourceReport {
        id: "cursor".into(),
        label: LABEL.into(),
        ..Default::default()
    };
    let result = account.and_then(|account| {
        let mut hash = Sha256::new();
        for row in &account.rows {
            hash.update(row.id.as_bytes());
            hash.update([0]);
        }
        let stamp = format!("{:x}", hash.finalize());
        if !store::cli_file_unchanged(db, &account.key, &stamp)? {
            store::save_cli_file(db, &account.key, &stamp, &account.rows, &[])?;
            report.records = account.rows.len();
        }
        Ok(())
    });
    if let Err(error) = result {
        report.errors.push(error);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path as Route, http::HeaderMap, routing::post, Json, Router};

    #[tokio::test]
    async fn account_pages_keep_identical_charges_but_remove_proven_boundary_replays() {
        async fn rpc(
            Route(method): Route<String>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            assert!(headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("Bearer fake."));
            let event = json!({"timestamp":"1700000000000","model":"cursor-grok-test-fast","tokenUsage":{
                "inputTokens":4,"cacheReadTokens":7,"outputTokens":3,"totalCents":2.5}});
            Json(match method.as_str() {
                "GetTeams" => json!({"teams":[{"id":7},{"id":7}]}),
                "GetMe" => json!({"userId":33}),
                "GetFilteredUsageEvents" if body["teamId"] == 7 => {
                    assert_eq!(body["userId"], 33);
                    json!({"totalUsageEventsCount":1,"usageEventsDisplay":[event]})
                }
                "GetFilteredUsageEvents" => {
                    assert!(body.get("userId").is_none());
                    match body["page"].as_u64().unwrap() {
                        1 => json!({"totalUsageEventsCount":3,"usageEventsDisplay":[event,event]}),
                        2 => {
                            json!({"totalUsageEventsCount":3,"usageEventsDisplay":[event,{"timestamp":5}]})
                        }
                        _ => json!({"totalUsageEventsCount":3}),
                    }
                }
                _ => panic!("unexpected RPC"),
            })
        }
        let app=Router::new().route("/auth/exchange_user_api_key",post(|headers:HeaderMap|async move {
            assert_eq!(headers["authorization"],"Bearer fixture");
            Json(json!({"accessToken":format!("fake.{}.sig",URL_SAFE_NO_PAD.encode(br#"{"sub":"one-account"}"#))}))
        })).route("/aiserver.v1.DashboardService/{method}",post(rpc));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let temp = tempfile::tempdir().unwrap();
        let mut db = store::open(temp.path()).unwrap();
        for expected in [3, 0] {
            let account = read(&api, "fixture", 1700000000001, 2).await.unwrap();
            assert_eq!(account.rows.len(), 3);
            assert!(account.rows.iter().all(|r| r.conversation_id.is_none()));
            assert!(account
                .rows
                .iter()
                .all(|r| r.total_tokens == Some(14) && r.cost_usd == Some(0.025)));
            assert_eq!(
                account
                    .rows
                    .iter()
                    .map(|r| &r.id)
                    .collect::<HashSet<_>>()
                    .len(),
                3
            );
            let report = save(&mut db, Ok(account));
            assert_eq!(report.records, expected);
            assert!(report.errors.is_empty());
        }
        server.abort();
    }
}
