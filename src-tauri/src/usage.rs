//! Token usage and plan limits, read from the same session files as everything else.
//!
//! - Every session keeps its token usage in 5-minute buckets, so windows like "the last
//!   5 hours" or "this week" can be summed without re-reading files.
//! - Codex writes the server's own limit numbers (5-hour and weekly percentages, reset times,
//!   plan) into its sessions; the newest snapshot is the current state of the account.
//! - Claude Code doesn't record its limits, only token counts and the moments a limit was hit.
//!   Its 5-hour window is estimated: it starts with the first message after the last window
//!   ended, and lasts 5 hours.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const BUCKET_SECS: i64 = 300;
const FIVE_HOURS: i64 = 5 * 3600;
const WEEK: i64 = 7 * 86400;

/// One 5-minute bucket: (unix time / 300, input, output, cache read, cache write).
/// Input never includes cache reads or cache writes.
pub type Bucket = (u32, u64, u64, u64, u64);

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Usage {
    #[serde(default)]
    pub buckets: Vec<Bucket>,
    #[serde(default)]
    pub hits: Vec<LimitHit>,
    #[serde(default)]
    pub codex_limits: Option<CodexLimits>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LimitHit {
    pub ts: i64,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct CodexLimits {
    pub ts: i64,
    pub plan: Option<String>,
    pub primary: Option<Window>,
    pub secondary: Option<Window>,
    /// Set by Codex when a limit has been reached.
    pub reached: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub used_percent: f64,
    pub window_minutes: u32,
    pub resets_at: i64,
}

/// Collects usage while a session file is read.
#[derive(Default)]
pub struct Acc {
    buckets: BTreeMap<u32, [u64; 4]>,
    seen: HashSet<String>,
    hits: Vec<LimitHit>,
    codex: Option<CodexLimits>,
    codex_prev_total: Option<[u64; 4]>,
}

impl Acc {
    fn add(&mut self, ts: i64, t: [u64; 4]) {
        if ts <= 0 || t.iter().all(|&x| x == 0) {
            return;
        }
        let b = self.buckets.entry((ts / BUCKET_SECS) as u32).or_default();
        for i in 0..4 {
            b[i] += t[i];
        }
    }

    /// A Claude assistant record. The same reply is written on several lines (one per content
    /// block), each repeating the reply's usage, so each message id is counted once.
    pub fn claude_line(&mut self, d: &serde_json::Value) {
        let Some(msg) = d.get("message") else { return };
        let ts = d
            .get("timestamp")
            .and_then(|v| v.as_str())
            .map(parse_ts)
            .unwrap_or(0);
        if d.get("error").and_then(|v| v.as_str()) == Some("rate_limit") {
            let text = msg
                .get("content")
                .and_then(|c| c.as_array())
                .and_then(|c| {
                    c.iter()
                        .find_map(|b| b.get("text").and_then(|t| t.as_str()))
                })
                .unwrap_or("Usage limit reached");
            // The CLI retries; keep one hit per message text per 10 minutes.
            if !self
                .hits
                .iter()
                .any(|h| h.text == text && (ts - h.ts).abs() < 600)
            {
                self.hits.push(LimitHit {
                    ts,
                    text: crate::parse::clip(text, 300),
                });
            }
            return;
        }
        if msg.get("model").and_then(|v| v.as_str()) == Some("<synthetic>") {
            return;
        }
        let Some(u) = msg.get("usage") else { return };
        let id = msg
            .get("id")
            .and_then(|v| v.as_str())
            .or_else(|| d.get("requestId").and_then(|v| v.as_str()))
            .or_else(|| d.get("uuid").and_then(|v| v.as_str()))
            .unwrap_or("");
        if !id.is_empty() && !self.seen.insert(id.to_string()) {
            return;
        }
        let n = |k: &str| u.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        self.add(
            ts,
            [
                n("input_tokens"),
                n("output_tokens"),
                n("cache_read_input_tokens"),
                n("cache_creation_input_tokens"),
            ],
        );
    }

    /// A Codex `token_count` event. Usage is the growth of the running total, so a repeated
    /// event adds nothing; the rate-limit snapshot is kept if it's the newest.
    pub fn codex_token_count(&mut self, d: &serde_json::Value) {
        let ts = d
            .get("timestamp")
            .and_then(|v| v.as_str())
            .map(parse_ts)
            .unwrap_or(0);
        let Some(p) = d.get("payload") else { return };
        if let Some(t) = p.pointer("/info/total_token_usage") {
            let n = |k: &str| t.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            let cached = n("cached_input_tokens");
            let total = [
                n("input_tokens").saturating_sub(cached + n("cache_write_input_tokens")),
                n("output_tokens"),
                cached,
                n("cache_write_input_tokens"),
            ];
            let prev = self.codex_prev_total.unwrap_or([0; 4]);
            // A smaller total means a new count (e.g. after compaction): take it as fresh usage.
            let delta = if total.iter().zip(prev.iter()).any(|(a, b)| a < b) {
                total
            } else {
                [0, 1, 2, 3].map(|i| total[i] - prev[i])
            };
            self.add(ts, delta);
            self.codex_prev_total = Some(total);
        }
        if let Some(r) = p.get("rate_limits").filter(|r| !r.is_null()) {
            let w = |k: &str| {
                let w = r.get(k)?;
                Some(Window {
                    used_percent: w.get("used_percent")?.as_f64()?,
                    window_minutes: w
                        .get("window_minutes")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32,
                    resets_at: w.get("resets_at").and_then(|v| v.as_i64()).unwrap_or(0),
                })
            };
            let snap = CodexLimits {
                ts,
                plan: r
                    .get("plan_type")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                primary: w("primary"),
                secondary: w("secondary"),
                reached: r
                    .get("rate_limit_reached_type")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            };
            if (snap.primary.is_some() || snap.secondary.is_some())
                && self.codex.as_ref().is_none_or(|c| c.ts <= ts)
            {
                self.codex = Some(snap);
            }
        }
    }

    pub fn finish(self) -> Usage {
        Usage {
            buckets: self
                .buckets
                .into_iter()
                .map(|(t, v)| (t, v[0], v[1], v[2], v[3]))
                .collect(),
            hits: self.hits,
            codex_limits: self.codex,
        }
    }
}

/// "2026-09-21T18:41:37.295Z" (or with an offset) → unix seconds. 0 if it can't be read.
pub fn parse_ts(s: &str) -> i64 {
    let b = s.as_bytes();
    if b.len() < 19 {
        return 0;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) = (
        num(0..4),
        num(5..7),
        num(8..10),
        num(11..13),
        num(14..16),
        num(17..19),
    ) else {
        return 0;
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut t = days * 86400 + h * 3600 + mi * 60 + se;
    // Offset like +02:00 after optional fraction.
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = rest.chars().next().filter(|c| *c == '+' || *c == '-') {
        let oh = rest
            .get(1..3)
            .and_then(|x| x.parse::<i64>().ok())
            .unwrap_or(0);
        let om = rest
            .get(4..6)
            .and_then(|x| x.parse::<i64>().ok())
            .unwrap_or(0);
        let off = oh * 3600 + om * 60;
        t -= if sign == '+' { off } else { -off };
    }
    t
}

// ---------- summary for the UI ----------

/// What the summary needs to know about one session.
pub struct Input<'a> {
    pub tool: &'a str,
    pub id: &'a str,
    pub remote: bool,
    pub agent: bool,
    pub project_key: &'a str,
    pub project_name: &'a str,
    pub project_path: &'a str,
    pub title: &'a str,
    pub key: String,
    pub usage: &'a Usage,
}

/// Token totals split the way the UI shows them.
#[derive(Serialize, Default, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    fn add(&mut self, b: &Bucket) {
        self.input += b.1;
        self.output += b.2;
        self.cache_read += b.3;
        self.cache_write += b.4;
    }
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUse {
    pub key: String,
    pub name: String,
    pub path: String,
    pub claude: Tokens,
    pub codex: Tokens,
    /// Part of the total (both tools) used by agent tasks.
    pub agent: Tokens,
    pub sessions: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUse {
    pub key: String,
    pub title: String,
    pub tool: String,
    pub agent: bool,
    pub project: String,
    pub tokens: Tokens,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Period {
    pub claude: Tokens,
    pub codex: Tokens,
    pub projects: Vec<ProjectUse>,
    pub sessions: Vec<SessionUse>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeWindow {
    pub start: i64,
    pub resets_at: i64,
    pub tokens: Tokens,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HitView {
    pub ts: i64,
    pub text: String,
    /// Claude tokens in the 5 hours before the hit: roughly what the window held when it filled.
    pub window_tokens: Tokens,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub now: i64,
    pub codex_limits: Option<CodexLimits>,
    /// Current Claude 5-hour window, if one is open.
    pub claude_window: Option<ClaudeWindow>,
    pub claude_hits: Vec<HitView>,
    /// Usage in the last 5 hours and the last 7 days.
    pub five_hours: Period,
    pub week: Period,
    /// Hourly totals for the last 28 days: (hour start, claude, codex), counting input + output + cache writes.
    pub hourly: Vec<(i64, u64, u64)>,
}

/// The number shown as "tokens": what a request cost to process, leaving out cache reads,
/// which are cheap and would otherwise dwarf everything else.
pub fn weight(b: &Bucket) -> u64 {
    b.1 + b.2 + b.4
}

fn period(inputs: &[&Input], from: i64) -> Period {
    let from_b = (from / BUCKET_SECS) as u32;
    let mut claude = Tokens::default();
    let mut codex = Tokens::default();
    let mut projects: HashMap<&str, ProjectUse> = HashMap::new();
    let mut sessions = Vec::new();
    for s in inputs {
        let mut t = Tokens::default();
        for b in s.usage.buckets.iter().filter(|b| b.0 >= from_b) {
            t.add(b);
        }
        if t.input + t.output + t.cache_read + t.cache_write == 0 {
            continue;
        }
        let tool_total = if s.tool == "claude" {
            &mut claude
        } else {
            &mut codex
        };
        add_tokens(tool_total, &t);
        let p = projects.entry(s.project_key).or_insert_with(|| ProjectUse {
            key: s.project_key.into(),
            name: s.project_name.into(),
            path: s.project_path.into(),
            ..Default::default()
        });
        add_tokens(
            if s.tool == "claude" {
                &mut p.claude
            } else {
                &mut p.codex
            },
            &t,
        );
        if s.agent {
            add_tokens(&mut p.agent, &t);
        }
        p.sessions += 1;
        sessions.push(SessionUse {
            key: s.key.clone(),
            title: s.title.into(),
            tool: s.tool.into(),
            agent: s.agent,
            project: s.project_name.into(),
            tokens: t,
        });
    }
    let w = |t: &Tokens| t.input + t.output + t.cache_write;
    let mut projects: Vec<_> = projects.into_values().collect();
    projects.sort_by_key(|p| std::cmp::Reverse(w(&p.claude) + w(&p.codex)));
    sessions.sort_by_key(|s| std::cmp::Reverse(w(&s.tokens)));
    sessions.truncate(50);
    Period {
        claude,
        codex,
        projects,
        sessions,
    }
}

fn add_tokens(a: &mut Tokens, b: &Tokens) {
    a.input += b.input;
    a.output += b.output;
    a.cache_read += b.cache_read;
    a.cache_write += b.cache_write;
}

pub fn summarize(all: &[Input], now: i64) -> Summary {
    // The same session can appear twice (Claude desktop over SSH keeps a copy on Windows).
    let mut by_id: HashMap<(&str, &str), &Input> = HashMap::new();
    for s in all {
        let k = (s.tool, s.id);
        match by_id.get(&k) {
            Some(prev) if !prev.remote || s.remote => {}
            _ => {
                by_id.insert(k, s);
            }
        }
    }
    let inputs: Vec<&Input> = by_id.into_values().collect();

    // Merged Claude activity, for the 5-hour window and the hits.
    let mut claude_b: BTreeMap<u32, Bucket> = BTreeMap::new();
    let mut codex_b: BTreeMap<u32, u64> = BTreeMap::new();
    let mut hits = Vec::new();
    let mut codex_limits: Option<CodexLimits> = None;
    for s in &inputs {
        if s.tool == "claude" {
            for b in &s.usage.buckets {
                let e = claude_b.entry(b.0).or_insert((b.0, 0, 0, 0, 0));
                e.1 += b.1;
                e.2 += b.2;
                e.3 += b.3;
                e.4 += b.4;
            }
            hits.extend(s.usage.hits.iter().cloned());
        } else {
            for b in &s.usage.buckets {
                *codex_b.entry(b.0).or_default() += weight(b);
            }
            if let Some(c) = &s.usage.codex_limits {
                if codex_limits.as_ref().is_none_or(|x| x.ts < c.ts) {
                    codex_limits = Some(c.clone());
                }
            }
        }
    }

    // Claude windows: each starts at the first activity after the previous one ended.
    let mut window: Option<(i64, i64)> = None;
    for &t in claude_b.keys() {
        let ts = t as i64 * BUCKET_SECS;
        if window.is_none_or(|(_, end)| ts >= end) {
            window = Some((ts, ts + FIVE_HOURS));
        }
    }
    let claude_window = window.filter(|(_, end)| *end > now).map(|(start, end)| {
        let mut tokens = Tokens::default();
        for b in claude_b
            .range((start / BUCKET_SECS) as u32..)
            .map(|(_, b)| b)
        {
            tokens.add(b);
        }
        ClaudeWindow {
            start,
            resets_at: end,
            tokens,
        }
    });

    // Limit hits: the CLI repeats the message on every retry; keep one per 30 minutes.
    hits.sort_by_key(|h| h.ts);
    let mut claude_hits: Vec<HitView> = Vec::new();
    for h in hits {
        if claude_hits.last().is_some_and(|l| h.ts - l.ts < 1800) {
            continue;
        }
        let mut window_tokens = Tokens::default();
        let from = ((h.ts - FIVE_HOURS) / BUCKET_SECS) as u32;
        let to = (h.ts / BUCKET_SECS) as u32;
        for b in claude_b.range(from..=to).map(|(_, b)| b) {
            window_tokens.add(b);
        }
        claude_hits.push(HitView {
            ts: h.ts,
            text: h.text,
            window_tokens,
        });
    }

    let five_hours = period(&inputs, now - FIVE_HOURS);
    let week = period(&inputs, now - WEEK);

    let start_hour = (now - 28 * 86400) / 3600;
    let mut hourly: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
    for (t, b) in claude_b.range(((start_hour * 3600) / BUCKET_SECS) as u32..) {
        hourly.entry(*t as i64 * BUCKET_SECS / 3600).or_default().0 += weight(b);
    }
    for (t, w) in codex_b.range(((start_hour * 3600) / BUCKET_SECS) as u32..) {
        hourly.entry(*t as i64 * BUCKET_SECS / 3600).or_default().1 += w;
    }
    let hourly = hourly
        .into_iter()
        .map(|(h, (a, b))| (h * 3600, a, b))
        .collect();

    Summary {
        now,
        codex_limits,
        claude_window,
        claude_hits,
        five_hours,
        week,
        hourly,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(parse_ts("1970-01-01T00:00:00Z"), 0);
        assert_eq!(parse_ts("2026-09-21T18:41:37.295Z"), 1790016097);
        assert_eq!(parse_ts("2026-09-21T20:41:37+02:00"), 1790016097);
        assert_eq!(parse_ts("bad"), 0);
    }

    #[test]
    fn claude_dedupes_message_ids() {
        let mut a = Acc::default();
        let line = serde_json::json!({"type":"assistant","timestamp":"2026-09-21T18:41:37Z",
            "message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":20}}});
        a.claude_line(&line);
        a.claude_line(&line);
        let u = a.finish();
        assert_eq!(u.buckets.len(), 1);
        assert_eq!(
            (
                u.buckets[0].1,
                u.buckets[0].2,
                u.buckets[0].3,
                u.buckets[0].4
            ),
            (10, 5, 100, 20)
        );
    }

    #[test]
    fn codex_counts_growth_once() {
        let mut a = Acc::default();
        let ev = |inp: u64, out: u64| {
            serde_json::json!({"timestamp":"2026-09-21T18:41:37Z","payload":{"type":"token_count",
            "info":{"total_token_usage":{"input_tokens":inp,"cached_input_tokens":0,"output_tokens":out}}}})
        };
        a.codex_token_count(&ev(100, 10));
        a.codex_token_count(&ev(100, 10));
        a.codex_token_count(&ev(150, 20));
        let u = a.finish();
        assert_eq!((u.buckets[0].1, u.buckets[0].2), (150, 20));
    }
}
