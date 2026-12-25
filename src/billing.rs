use anyhow::{Result, ensure};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime, TimeDelta, Utc};
use rusqlite::{
    Connection,
    functions::{Aggregate, Context, FunctionFlags},
    params,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub upstream: String,
    pub model: String,
    pub label: String,
    pub currency: String,
    pub input: String,
    pub output: String,
    pub cache_read: String,
    pub cache_write: String,
    #[serde(default)]
    pub from: Option<DateTime<Utc>>,
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub daily: Option<Daily>,
    #[serde(default)]
    pub priority: i32,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Daily {
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub offset_minutes: i32,
}
fn micros(s: &str) -> Result<u64> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    ensure!(
        !whole.is_empty()
            && whole.len() <= 7
            && frac.len() <= 6
            && whole
                .bytes()
                .chain(frac.bytes())
                .all(|c| c.is_ascii_digit()),
        "价格必须是非负数字，最多 6 位小数"
    );
    let v = whole.parse::<u64>()? * 1_000_000
        + frac.parse::<u64>().unwrap_or(0) * 10_u64.pow(6 - frac.len() as u32);
    ensure!(v <= 1_000_000_000_000, "每百万 Token 的价格不能超过 100 万");
    Ok(v)
}
impl Price {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.label.trim().is_empty()
                && self.label.len() <= 100
                && !self.label.chars().any(char::is_control),
            "价格规则名称无效"
        );
        ensure!(
            self.currency.len() == 3 && self.currency.bytes().all(|c| c.is_ascii_uppercase()),
            "币种须为三个大写字母（如 CNY）"
        );
        ensure!(
            !matches!((self.from, self.until), (Some(a), Some(b)) if a >= b),
            "价格有效期起始时间必须早于结束时间"
        );
        if let Some(d) = &self.daily {
            ensure!(
                (-840..=840).contains(&d.offset_minutes) && d.start != d.end,
                "每日时段或 UTC 偏移无效"
            );
        }
        self.rates()?;
        Ok(())
    }
    fn rates(&self) -> Result<[u64; 4]> {
        Ok([
            micros(&self.input)?,
            micros(&self.output)?,
            micros(&self.cache_read)?,
            micros(&self.cache_write)?,
        ])
    }
    fn matches(&self, at: DateTime<Utc>) -> bool {
        if self.from.is_some_and(|t| at < t) || self.until.is_some_and(|t| at >= t) {
            return false;
        }
        self.daily.as_ref().is_none_or(|d| {
            let Some(zone) = FixedOffset::east_opt(d.offset_minutes * 60) else {
                return false;
            };
            let time = at.with_timezone(&zone).time();
            if d.start < d.end {
                (d.start..d.end).contains(&time)
            } else {
                time >= d.start || time < d.end
            }
        })
    }
    fn cost(&self, u: Usage) -> Option<i64> {
        // Per-million price (6 decimals) × tokens = exact picounits, no per-request rounding.
        let cost: u128 = self
            .rates()
            .ok()?
            .into_iter()
            .zip([u.input?, u.output?, u.read, u.write])
            .map(|(r, n)| r as u128 * n as u128)
            .sum();
        cost.try_into().ok()
    }
}
pub fn select<'a>(
    prices: &'a [Price],
    upstream: &str,
    model: &str,
    at: DateTime<Utc>,
) -> Option<&'a Price> {
    prices
        .iter()
        .filter(|p| p.upstream == upstream && p.model == model && p.matches(at))
        .max_by_key(|p| (p.priority, p.daily.is_some(), p.from))
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Usage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub read: u64,
    pub write: u64,
}
impl Usage {
    pub fn update(&mut self, event: &Value, anthropic: bool) {
        let usage = event
            .get("usage")
            .filter(|v| v.is_object())
            .or_else(|| event.pointer("/response/usage").filter(|v| v.is_object()))
            .or_else(|| event.pointer("/message/usage").filter(|v| v.is_object()));
        let Some(u) = usage else { return };
        // Cap absurd upstream values so they fit the database and cannot overflow arithmetic.
        let number = |key: &str| {
            u.get(key)
                .and_then(Value::as_u64)
                .filter(|&n| n <= 1_000_000_000_000)
        };
        let output = number("completion_tokens").or_else(|| number("output_tokens"));
        if output.is_some() {
            self.output = output;
        }
        if anthropic {
            if let Some(input) = number("input_tokens") {
                self.input = Some(input);
            }
            if let Some(n) = number("cache_read_input_tokens") {
                self.read = n;
            }
            if let Some(n) = number("cache_creation_input_tokens") {
                self.write = n;
            }
        } else if let Some(total) = number("prompt_tokens").or_else(|| number("input_tokens")) {
            let read = number("prompt_cache_hit_tokens")
                .or_else(|| {
                    u.pointer("/prompt_tokens_details/cached_tokens")
                        .or_else(|| u.pointer("/input_tokens_details/cached_tokens"))
                        .and_then(Value::as_u64)
                })
                .unwrap_or(0)
                .min(total);
            self.input = Some(
                number("prompt_cache_miss_tokens")
                    .filter(|&n| n + read == total)
                    .unwrap_or(total - read),
            );
            self.read = read;
        }
    }
}

pub struct Record {
    pub started: DateTime<Utc>,
    pub client: &'static str,
    pub upstream: String,
    pub upstream_name: String,
    pub model: String,
    pub alias: String,
    pub endpoint: &'static str,
    pub status: Option<u16>,
    pub outcome: &'static str,
    pub usage: Usage,
    pub price: Option<Price>,
}

// SQLite's integer SUM can overflow i64, while TOTAL loses picounit precision.
// The total of i64 picounit values across any SQLite table fits in i128.
struct ExactCost;
impl Aggregate<Option<i128>, Option<String>> for ExactCost {
    fn init(&self, _: &mut Context<'_>) -> rusqlite::Result<Option<i128>> {
        Ok(None)
    }
    fn step(&self, ctx: &mut Context<'_>, total: &mut Option<i128>) -> rusqlite::Result<()> {
        if let Some(cost) = ctx.get::<Option<i64>>(0)? {
            *total.get_or_insert(0) += i128::from(cost);
        }
        Ok(())
    }
    fn finalize(
        &self,
        _: &mut Context<'_>,
        total: Option<Option<i128>>,
    ) -> rusqlite::Result<Option<String>> {
        Ok(total.flatten().map(|cost| cost.to_string()))
    }
}

#[derive(Serialize)]
struct RequestBucket {
    start: NaiveDate,
    end: NaiveDate, // inclusive
    requests: u64,
}

#[derive(Clone)]
pub struct Ledger(Arc<Mutex<Connection>>);
impl Ledger {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.create_aggregate_function(
            "exact_cost",
            1,
            FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_UTF8,
            ExactCost,
        )?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS requests (
            id INTEGER PRIMARY KEY, started INTEGER NOT NULL, client TEXT NOT NULL,
            upstream TEXT NOT NULL, upstream_name TEXT NOT NULL, model TEXT NOT NULL,
            alias TEXT NOT NULL, endpoint TEXT NOT NULL, status INTEGER, outcome TEXT NOT NULL,
            input INTEGER, output INTEGER, cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
            rule TEXT, currency TEXT, cost INTEGER
          ); CREATE INDEX IF NOT EXISTS requests_started ON requests(started);")?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }
    fn record(&self, r: Record) -> Result<()> {
        let cost = r.price.as_ref().and_then(|p| p.cost(r.usage));
        let db = self.0.lock().map_err(|_| anyhow::anyhow!("账本锁损坏"))?;
        db.execute("INSERT INTO requests(started,client,upstream,upstream_name,model,alias,endpoint,status,outcome,input,output,cache_read,cache_write,rule,currency,cost) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![r.started.timestamp_millis(), r.client, r.upstream, r.upstream_name, r.model, r.alias, r.endpoint, r.status, r.outcome,
                r.usage.input, r.usage.output, r.usage.read, r.usage.write,
                r.price.as_ref().map(|p| &p.label), r.price.as_ref().map(|p| &p.currency), cost])?;
        Ok(())
    }
    pub fn queue(&self, record: Record) {
        let ledger = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = ledger.record(record) {
                eprintln!("Vulcan ledger: {e:#}");
            }
        });
    }
    pub fn report(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        offset: i32,
        client: Option<String>,
        page: u32,
    ) -> Result<Value> {
        ensure!(start < end, "无效的用量日期范围");
        let zone = FixedOffset::east_opt(offset * 60).expect("validated UTC offset");
        let timestamp = |d: NaiveDate| {
            d.and_hms_opt(0, 0, 0)
                .expect("midnight")
                .and_local_timezone(zone)
                .single()
                .expect("fixed offset")
                .timestamp_millis()
        };
        let days = (end - start).num_days() as u64;
        // One bar per day for typical ranges; bound both SQL result and UI work for long ranges.
        let bucket_days = days.div_ceil(31);
        let mut buckets: Vec<_> = (0..days.div_ceil(bucket_days))
            .map(|i| {
                let day = i * bucket_days;
                RequestBucket {
                    start: start + TimeDelta::days(day as i64),
                    end: start + TimeDelta::days(((day + bucket_days).min(days) - 1) as i64),
                    requests: 0,
                }
            })
            .collect();
        let start = timestamp(start);
        let end = timestamp(end);
        let db = self.0.lock().map_err(|_| anyhow::anyhow!("账本锁损坏"))?;
        let predicate = " WHERE started>=?1 AND started<?2 AND (?3 IS NULL OR client=?3)";
        let totals = db.query_row(&format!("SELECT COUNT(*), COUNT(*) FILTER (WHERE input IS NULL OR output IS NULL), COUNT(*) FILTER (WHERE input IS NOT NULL AND output IS NOT NULL AND currency IS NULL), COUNT(*) FILTER (WHERE input IS NOT NULL AND output IS NOT NULL AND currency IS NOT NULL AND cost IS NULL) FROM requests{predicate}"), params![start,end,client], |r| {
            Ok(json!({"requests":r.get::<_,u64>(0)?,"missing":r.get::<_,u64>(1)?,"unpriced":r.get::<_,u64>(2)?,"overflow":r.get::<_,u64>(3)?}))
        })?;
        let mut trend = db.prepare(&format!(
            "SELECT (started-?1)/?4 AS bucket, COUNT(*) FROM requests{predicate} GROUP BY bucket"
        ))?;
        let counts = trend
            .query_map(params![start, end, client, bucket_days * 86_400_000], |r| {
                Ok((r.get::<_, usize>(0)?, r.get::<_, u64>(1)?))
            })?;
        for count in counts {
            let (i, requests) = count?;
            buckets[i].requests = requests;
        }
        let grouped = |columns: &str, dimensions: &str, dimensional: bool| -> Result<Vec<Value>> {
            let mut statement = db.prepare(&format!("SELECT {columns},currency,COUNT(*),TOTAL(input),TOTAL(output),TOTAL(cache_read),TOTAL(cache_write),exact_cost(cost) FROM requests{predicate} GROUP BY {dimensions}currency ORDER BY COUNT(*) DESC"))?;
            Ok(statement.query_map(params![start,end,client], |r| {
                let mut value = json!({"currency":r.get::<_,Option<String>>(3)?,"requests":r.get::<_,u64>(4)?,"input":r.get::<_,f64>(5)?,"output":r.get::<_,f64>(6)?,"cache_read":r.get::<_,f64>(7)?,"cache_write":r.get::<_,f64>(8)?,"cost_pico":r.get::<_,Option<String>>(9)?});
                if dimensional { value["upstream"] = json!(r.get::<_,Option<String>>(0)?); value["upstream_name"] = json!(r.get::<_,Option<String>>(1)?); value["model"] = json!(r.get::<_,Option<String>>(2)?); }
                Ok(value)
            })?.collect::<rusqlite::Result<_>>()?)
        };
        let by_model = grouped("upstream,MAX(upstream_name),model", "upstream,model,", true)?;
        let by_currency = grouped("NULL,NULL,NULL", "", false)?;
        let mut statement = db.prepare(&format!("SELECT started,client,upstream_name,model,alias,endpoint,status,outcome,input,output,cache_read,cache_write,rule,currency,CAST(cost AS TEXT) FROM requests{predicate} ORDER BY started DESC,id DESC LIMIT 100 OFFSET ?4"))?;
        let rows: Vec<_> = statement.query_map(params![start,end,client,u64::from(page) * 100], |r| {
            Ok(json!({"started":r.get::<_,i64>(0)?,"client":r.get::<_,String>(1)?,"upstream_name":r.get::<_,String>(2)?,"model":r.get::<_,String>(3)?,"alias":r.get::<_,String>(4)?,"endpoint":r.get::<_,String>(5)?,"status":r.get::<_,Option<u16>>(6)?,"outcome":r.get::<_,String>(7)?,"input":r.get::<_,Option<u64>>(8)?,"output":r.get::<_,Option<u64>>(9)?,"cache_read":r.get::<_,u64>(10)?,"cache_write":r.get::<_,u64>(11)?,"rule":r.get::<_,Option<String>>(12)?,"currency":r.get::<_,Option<String>>(13)?,"cost_pico":r.get::<_,Option<String>>(14)?}))
        })?.collect::<rusqlite::Result<_>>()?;
        Ok(
            json!({"totals":totals,"by_model":by_model,"by_currency":by_currency,"rows":rows,
            "request_trend":{"bucket_days":bucket_days,"buckets":buckets}}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn request_trend_uses_local_midnight_includes_zero_days_and_ignores_pagination() {
        let ledger = Ledger::open(Path::new(":memory:")).unwrap();
        let record = |at: &str, client| Record {
            started: at.parse().unwrap(),
            client,
            upstream: "provider".into(),
            upstream_name: "provider".into(),
            model: "m".into(),
            alias: "alias".into(),
            endpoint: "responses",
            status: Some(200),
            outcome: "ok",
            usage: Usage::default(),
            price: None,
        };
        for (at, client) in [
            ("2026-12-20T15:59:59.999Z", "vscode"), // excluded; previous local day
            ("2026-12-20T16:00:00Z", "vscode"),
            ("2026-12-21T15:59:59.999Z", "vscode"),
            ("2026-12-21T16:00:00Z", "codex"), // filtered out
            ("2026-12-22T16:00:00Z", "vscode"),
            ("2026-12-23T16:00:00Z", "vscode"), // excluded; exclusive bound
        ] {
            ledger.record(record(at, client)).unwrap();
        }
        let start = "2026-12-21".parse().unwrap();
        let report = ledger
            .report(
                start,
                "2026-12-24".parse().unwrap(),
                480,
                Some("vscode".into()),
                1,
            )
            .unwrap();
        assert_eq!(report["totals"]["requests"], 3);
        assert_eq!(report["rows"], json!([]));
        assert_eq!(
            report["request_trend"],
            json!({"bucket_days": 1, "buckets": [
                {"start":"2026-12-21", "end":"2026-12-21", "requests":2},
                {"start":"2026-12-22", "end":"2026-12-22", "requests":0},
                {"start":"2026-12-23", "end":"2026-12-23", "requests":1},
            ]})
        );

        let report = ledger
            .report(start, start + TimeDelta::days(61), 480, None, 0)
            .unwrap();
        let trend = &report["request_trend"];
        let buckets = trend["buckets"].as_array().unwrap();
        assert_eq!(trend["bucket_days"], 2);
        assert_eq!(buckets.len(), 31);
        assert_eq!(buckets[0]["requests"], 3);
        assert_eq!(buckets[1]["requests"], 2);
        assert_eq!(buckets[30]["start"], buckets[30]["end"]);
    }
    #[test]
    fn cost_and_window() {
        let mut price = Price {
            upstream: "a".into(),
            model: "m".into(),
            label: "base".into(),
            currency: "CNY".into(),
            input: "1.25".into(),
            output: "3".into(),
            cache_read: "0.5".into(),
            cache_write: "2".into(),
            from: None,
            until: None,
            daily: None,
            priority: 0,
        };
        let base = price.clone();
        price.label = "night".into();
        price.daily = Some(Daily {
            start: "23:00:00".parse().unwrap(),
            end: "05:00:00".parse().unwrap(),
            offset_minutes: 480,
        });
        let rules = [base, price];
        for (hour, label) in [(14, "base"), (15, "night"), (20, "night"), (21, "base")] {
            let at = format!("2026-12-23T{hour:02}:00:00Z").parse().unwrap();
            assert_eq!(select(&rules, "a", "m", at).unwrap().label, label);
        }
        assert_eq!(
            rules[0].cost(Usage {
                input: Some(4),
                output: Some(1),
                read: 2,
                write: 1
            }),
            Some(11_000_000)
        );
        assert_eq!(
            rules[0].cost(Usage {
                input: Some(4),
                ..Usage::default()
            }),
            None
        );
    }
    #[test]
    fn priority_and_absolute_effective_dates() {
        let base: Price = serde_json::from_value(json!({"label":"base","upstream":"a","model":"m","currency":"CNY","input":"1","output":"2","cache_read":"0","cache_write":"0"})).unwrap();
        let from = "2026-01-01T00:00:00Z".parse().unwrap();
        let until = "2027-01-01T00:00:00Z".parse().unwrap();
        let window = Price {
            label: "window".into(),
            from: Some(from),
            until: Some(until),
            ..base.clone()
        };
        let override_rule = Price {
            label: "override".into(),
            priority: 1,
            ..base.clone()
        };
        let rules = [base, window, override_rule];
        assert_eq!(select(&rules[..2], "a", "m", from).unwrap().label, "window");
        assert_eq!(select(&rules[..2], "a", "m", until).unwrap().label, "base");
        assert_eq!(select(&rules, "a", "m", from).unwrap().label, "override");
        assert!(select(&rules, "b", "m", from).is_none());
    }
    #[test]
    fn provider_usage() {
        let mut u = Usage::default();
        u.update(&json!({"message":{"usage":{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":25,"cache_creation_input_tokens":5}}}), true);
        u.update(&json!({"usage":{"output_tokens":7}}), true);
        assert_eq!(
            u,
            Usage {
                input: Some(10),
                output: Some(7),
                read: 25,
                write: 5
            }
        );
        u = Usage::default();
        u.update(&json!({"usage":{"prompt_tokens":35,"prompt_cache_hit_tokens":25,"prompt_cache_miss_tokens":10,"completion_tokens":7}}),false);
        assert_eq!(
            u,
            Usage {
                input: Some(10),
                output: Some(7),
                read: 25,
                write: 0
            }
        );
    }
}
