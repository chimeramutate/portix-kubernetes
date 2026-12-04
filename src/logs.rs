//! A pod's log over time: which lines to ask kubectl for, and new lines from
//! a live log added without repeating any. kubectl runs with --timestamps,
//! so each line starts with its RFC 3339 time, in UTC.

use portix_extension::ui::{LogLine, Status};

/// Most lines kept and asked for; extension.toml allows this `--tail`.
pub const LINES: usize = 2000;
pub const LINES_ARG: &str = "2000";

/// The time choices, as the select shows them.
pub const WINDOWS: [&str; 5] = ["Newest 2000 lines", "Last 5 minutes", "Last hour", "Last 24 hours", "From a time…"];
pub const FROM: &str = "From a time…";

/// kubectl's arguments after `--timestamps` for a choice; `from` is the
/// time typed for "From a time…", already checked.
pub fn window_args(window: &str, from: Option<&str>) -> Vec<String> {
    let since = match window {
        "Last 5 minutes" => Some("5m"),
        "Last hour" => Some("1h"),
        "Last 24 hours" => Some("24h"),
        _ => None,
    };
    match (since, window == FROM, from) {
        (Some(s), ..) => vec!["--since".into(), s.into(), "--tail".into(), LINES_ARG.into()],
        (None, true, Some(t)) => vec!["--since-time".into(), t.into(), "--tail".into(), LINES_ARG.into()],
        _ => vec!["--tail".into(), LINES_ARG.into()],
    }
}

/// `2026-12-04 09:30` (or with seconds, or a `T`) as RFC 3339 in UTC.
pub fn parse_from(input: &str) -> Result<String, String> {
    let t = input.trim().replace('T', " ");
    let (date, time) = t.split_once(' ').unwrap_or((&t, "00:00"));
    let d: Vec<&str> = date.split('-').collect();
    let mut h: Vec<&str> = time.trim_end_matches('Z').split(':').collect();
    if h.len() == 2 {
        h.push("00");
    }
    let num = |s: &str, len: usize, max: u32| s.len() == len && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok_and(|n| n <= max);
    let ok = d.len() == 3 && h.len() == 3 && num(d[0], 4, 9999) && num(d[1], 2, 12) && num(d[2], 2, 31) && d[1] != "00" && d[2] != "00" && num(h[0], 2, 23) && num(h[1], 2, 59) && num(h[2], 2, 59);
    if ok { Ok(format!("{date}T{}:{}:{}Z", h[0], h[1], h[2])) } else { Err("Type the time as 2026-12-04 09:30, in UTC.".into()) }
}

/// Matches every pod: a pod without this label is "not x", so kubectl
/// logs all the pods of a namespace in one call.
pub const ALL_PODS: &str = "portix-any!=x";

/// kubectl's arguments for every pod of a namespace, before the time ones:
/// each line starts with `[pod/<name>/<container>]`, and a pod that cannot
/// give its log (still starting) does not stop the others.
pub const ALL_PODS_ARGS: [&str; 6] = ["--selector", ALL_PODS, "--all-containers", "--prefix", "--ignore-errors", "--timestamps"];

/// A line's `[pod/name/container] ` prefix, if `--prefix` added one, and the rest.
fn split_prefix(line: &str) -> (&str, &str) {
    match line.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((p, rest)) if p.starts_with("pod/") => (&line[..p.len() + 2], rest),
        _ => ("", line),
    }
}

/// kubectl's RFC 3339 time: `2026-12-04T10:00:01.5Z`, or with the
/// cluster's offset, `2026-12-04T17:00:01.5+07:00`.
fn is_stamp(t: &str) -> bool {
    let b = t.as_bytes();
    let offset = b.len() >= 6 && matches!(b[b.len() - 6], b'+' | b'-') && b[b.len() - 3] == b':';
    b.len() >= 20 && b[4] == b'-' && b[10] == b'T' && (t.ends_with('Z') || offset)
}

/// A line's timestamp, if it has one.
fn time_of(line: &str) -> Option<&str> {
    let (_, line) = split_prefix(line);
    line.split_once(' ').map(|(t, _)| t).filter(|t| is_stamp(t))
}

/// The lines of kubectl's output in time order: several pods come one pod
/// after another. A line without a time stays after the one before it.
/// Several logs as one, in time order, only the newest [`LINES`]: more are
/// never shown, so with many pods of long lines nothing more is copied.
pub fn sorted_newest(texts: &[&str]) -> String {
    let mut lines: Vec<(&str, &str)> = Vec::new();
    for text in texts {
        let mut last = "";
        for l in text.lines() {
            if let Some(t) = time_of(l) {
                last = t;
            }
            lines.push((last, l));
        }
    }
    lines.sort_by(|a, b| a.0.cmp(b.0));
    let skip = lines.len().saturating_sub(LINES);
    lines[skip..].iter().map(|(_, l)| format!("{l}\n")).collect()
}

pub fn sorted(text: &str) -> String {
    let mut last = "";
    let mut lines: Vec<(&str, &str)> = text
        .lines()
        .map(|l| {
            if let Some(t) = time_of(l) {
                last = t;
            }
            (last, l)
        })
        .collect();
    lines.sort_by(|a, b| a.0.cmp(b.0));
    lines.into_iter().map(|(_, l)| format!("{l}\n")).collect()
}

/// The newest line's time: where a live log asks from next.
pub fn last_time(lines: &[String]) -> Option<&str> {
    lines.iter().rev().find_map(|l| time_of(l))
}

/// Adds what kubectl returned for `--since-time <last>`: that second comes
/// again, so a line not newer than the last one is skipped when it is
/// already there. Only the newest [`LINES`] are kept.
pub fn merge(lines: &mut Vec<String>, new: &str) {
    let last = last_time(lines).map(str::to_owned);
    for line in new.lines() {
        let repeat = match (&last, time_of(line)) {
            (Some(last), Some(t)) => t < last.as_str() || (t == last.as_str() && lines.iter().rev().take_while(|l| time_of(l) == Some(t)).any(|l| l == line)),
            _ => false,
        };
        if !repeat {
            lines.push(keep(line));
        }
    }
    let extra = lines.len().saturating_sub(LINES);
    lines.drain(..extra);
}

/// Most bytes of a line kept: more than [`CLIP`] characters shown, and a few
/// huge lines cannot fill the extension's memory.
const LINE_BYTES: usize = 16 * 1024;

fn keep(line: &str) -> String {
    let mut end = line.len().min(LINE_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_owned()
}

/// The lines as shown: kubectl's time (Portix shows it in local time),
/// the level, the pod and container for a namespace's log, and the
/// message without the app's own time and level, which have their columns.
pub fn shown(lines: &[String]) -> Vec<LogLine> {
    let mut shown: Vec<LogLine> = lines
        .iter()
        .map(|l| {
            let (prefix, rest) = split_prefix(l);
            // `[pod/web-1/web]` reads as `web-1/web`.
            let source = prefix.get(5..prefix.len().saturating_sub(1)).unwrap_or_default().to_owned();
            let (time, text) = match time_of(l) {
                Some(t) => (t.to_owned(), rest[t.len()..].strip_prefix(' ').unwrap_or(&rest[t.len()..])),
                None => (String::new(), rest),
            };
            let text = skip_stamp(text);
            let (found, text) = match leading_level(text) {
                Some((found, after)) => (Some(found), after),
                None => (level(text), text),
            };
            let (level, status) = found.map_or((String::new(), None), |(word, s)| (word.to_owned(), Some(s)));
            LogLine { time, level, source, text: clip(text), status }
        })
        .collect();
    // Portix draws a view of at most 4 MB: past the budget, the oldest lines go.
    // Counted as sent, escapes and all: a JSON log's quotes double in size.
    let size = |l: &LogLine| serde_json::to_string(l).map_or(0, |j| j.len() + 1);
    let mut total: usize = shown.iter().map(size).sum();
    let mut drop = 0;
    while total > BUDGET && drop < shown.len() {
        total -= size(&shown[drop]);
        drop += 1;
    }
    shown.drain(..drop);
    shown
}

/// Most characters of a message shown; a longer one ends in `…`.
pub const CLIP: usize = 2000;

/// Bytes of log lines sent to Portix at most, under its 4 MB for a view.
const BUDGET: usize = 3 * 1024 * 1024;

fn clip(text: &str) -> String {
    match text.char_indices().nth(CLIP) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The text after an app's own time at its start, like
/// `2026-12-01 10:23:48.813 ` or `2026/08/18 06:25:18.429395 `.
fn skip_stamp(text: &str) -> &str {
    let b = text.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let shape = b.len() >= 19
        && digits(0..4) && matches!(b[4], b'-' | b'/') && digits(5..7) && b[7] == b[4] && digits(8..10)
        && matches!(b[10], b' ' | b'T') && digits(11..13) && b[13] == b':' && digits(14..16) && b[16] == b':' && digits(17..19);
    if !shape {
        return text;
    }
    let mut i = 19;
    if matches!(b.get(i), Some(b'.' | b',')) {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if b.get(i) == Some(&b'Z') {
        i += 1;
    } else if matches!(b.get(i), Some(b'+' | b'-')) && digits(i + 1..i + 3) {
        i += 3;
        if b.get(i) == Some(&b':') {
            i += 1;
        }
        if digits(i..i + 2) {
            i += 2;
        }
    }
    text[i..].trim_start()
}

/// A level word at the start, alone or in brackets (`[ERROR] `, `WARN: `,
/// `INF `), and the message after it.
fn leading_level(text: &str) -> Option<((&'static str, Status), &str)> {
    let rest = text.strip_prefix('[').map_or(text, str::trim_start);
    let end = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
    let found = word_level(&rest[..end].to_ascii_lowercase())?;
    let mut after = rest[end..].trim_start();
    if text.starts_with('[') {
        after = after.strip_prefix(']')?.trim_start();
    }
    let after = after.strip_prefix(['-', ':', '|']).unwrap_or(after).trim_start();
    Some((found, after))
}

fn word_level(word: &str) -> Option<(&'static str, Status)> {
    Some(match word {
        "fatal" | "panic" | "critical" | "crit" | "emerg" | "alert" | "error" | "err" | "eror" => ("ERROR", Status::Error),
        "warning" | "warn" | "wrn" => ("WARN", Status::Warning),
        "info" | "inf" | "notice" => ("INFO", Status::Ok),
        "debug" | "dbg" | "trace" | "trc" => ("DEBUG", Status::Neutral),
        _ => return None,
    })
}

/// A line's level when it does not start with one: a structured one
/// (`level=warn`, `"level":"error"`, klog's `E1204`, `[INF]`) wins; else an
/// error or warning word anywhere.
pub fn level(text: &str) -> Option<(&'static str, Status)> {
    let b = text.as_bytes();
    if b.len() > 5 && b[1..5].iter().all(u8::is_ascii_digit) && b[5] == b' ' {
        match b[0] {
            b'E' | b'F' => return Some(("ERROR", Status::Error)),
            b'W' => return Some(("WARN", Status::Warning)),
            b'I' => return Some(("INFO", Status::Ok)),
            _ => {}
        }
    }
    let lower = text.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if let Some(w) = words.windows(2).find(|w| matches!(w[0], "level" | "lvl" | "severity" | "loglevel")) {
        return word_level(w[1]);
    }
    // A bracketed short level inside the line, like NATS's `[INF]` after its pid.
    for (open, close) in lower.match_indices('[').filter_map(|(i, _)| Some((i, lower[i..].find(']')? + i))) {
        if let Some(found) = word_level(lower[open + 1..close].trim()) {
            return Some(found);
        }
    }
    words.iter().find_map(|w| match *w {
        "exception" | "traceback" => Some(("ERROR", Status::Error)),
        _ if w.ends_with("exception") => Some(("ERROR", Status::Error)),
        w => word_level(w).filter(|(_, s)| matches!(s, Status::Error | Status::Warning)),
    })
}

/// kubectl's answer when the namespace has no pod: not a log line.
pub fn no_pods(text: &str) -> bool {
    text.trim().starts_with("No resources found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_line_is_kept_clipped() {
        let mut lines = Vec::new();
        merge(&mut lines, &format!("2026-12-04T10:00:01.000000001Z {}\n", "é".repeat(LINE_BYTES)));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].len() <= LINE_BYTES && lines[0].starts_with("2026-12-04T10:00:01"));
    }

    #[test]
    fn many_logs_keep_the_newest_lines_in_time_order() {
        let a = "2026-12-04T10:00:01Z a1\n2026-12-04T10:00:03Z a3\n";
        let b = "2026-12-04T10:00:02Z b2\n  more of b2\n";
        assert_eq!(sorted_newest(&[a, b]), "2026-12-04T10:00:01Z a1\n2026-12-04T10:00:02Z b2\n  more of b2\n2026-12-04T10:00:03Z a3\n");
        let many: String = (0..LINES + 50).map(|i| format!("2026-12-04T10:{:02}:{:02}Z n{i}\n", i / 60 % 60, i % 60)).collect();
        let kept = sorted_newest(&[&many]);
        assert_eq!(kept.lines().count(), LINES);
        assert!(kept.ends_with(&format!("n{}\n", LINES + 49)), "the newest stay");
    }

    #[test]
    fn each_choice_asks_kubectl_for_its_lines() {
        assert_eq!(window_args("Newest 2000 lines", None), ["--tail", "2000"]);
        assert_eq!(window_args("Last hour", None), ["--since", "1h", "--tail", "2000"]);
        assert_eq!(window_args(FROM, Some("2026-12-04T09:30:00Z")), ["--since-time", "2026-12-04T09:30:00Z", "--tail", "2000"]);
        assert_eq!(window_args(FROM, None), ["--tail", "2000"], "no time typed yet");
    }

    #[test]
    fn typed_times_become_rfc3339() {
        assert_eq!(parse_from(" 2026-12-04 09:30 ").unwrap(), "2026-12-04T09:30:00Z");
        assert_eq!(parse_from("2026-12-04T09:30:15").unwrap(), "2026-12-04T09:30:15Z");
        assert_eq!(parse_from("2026-12-04").unwrap(), "2026-12-04T00:00:00Z");
        for bad in ["", "yesterday", "2026-13-01 10:00", "2026-12-04 25:00", "2026-12-04 9:30", "2026-12-04 09:30;id"] {
            assert!(parse_from(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn live_lines_are_added_once() {
        let mut lines: Vec<String> = vec!["2026-12-04T10:00:01.000000001Z a".into(), "2026-12-04T10:00:02.000000001Z b".into()];
        // kubectl repeats the last second, then the new lines.
        merge(&mut lines, "2026-12-04T10:00:02.000000001Z b\n2026-12-04T10:00:02.000000001Z b2\n2026-12-04T10:00:03.5Z c\n");
        assert_eq!(lines.iter().map(|l| l.rsplit(' ').next().unwrap()).collect::<Vec<_>>(), ["a", "b", "b2", "c"]);
        assert_eq!(last_time(&lines), Some("2026-12-04T10:00:03.5Z"));
        let mut many: Vec<String> = Vec::new();
        merge(&mut many, &"x\n".repeat(LINES + 10));
        assert_eq!(many.len(), LINES);
    }

    #[test]
    fn all_pods_read_as_one_stream() {
        let text = "[pod/web-1/web] 2026-12-04T10:00:03Z c\n[pod/web-1/web] 2026-12-04T10:00:05Z e\n[pod/api-2/api] 2026-12-04T10:00:01Z a\n[pod/api-2/api] 2026-12-04T10:00:04Z d\n  at stack\n";
        let lines: Vec<String> = sorted(text).lines().map(str::to_owned).collect();
        let cols: Vec<(String, String, String)> = shown(&lines).into_iter().map(|l| (l.time, l.source, l.text)).collect();
        let t = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        assert_eq!(cols, [t("2026-12-04T10:00:01Z", "api-2/api", "a"), t("2026-12-04T10:00:03Z", "web-1/web", "c"), t("2026-12-04T10:00:04Z", "api-2/api", "d"), t("", "", "  at stack"), t("2026-12-04T10:00:05Z", "web-1/web", "e")]);
        assert_eq!(last_time(&lines), Some("2026-12-04T10:00:05Z"));
        let mut kept = lines.clone();
        merge(&mut kept, "[pod/web-1/web] 2026-12-04T10:00:05Z e\n[pod/api-2/api] 2026-12-04T10:00:05Z f\n");
        assert_eq!(kept.len(), lines.len() + 1, "the repeated line is skipped, the other pod's is kept");
        assert_eq!(split_prefix("[not a pod] x"), ("", "[not a pod] x"));
    }

    #[test]
    fn long_lines_are_clipped_and_the_log_stays_under_portixs_limit() {
        let long = format!("2026-12-04T10:00:01Z {}", "é".repeat(CLIP + 10));
        let one = shown(&[long]);
        assert_eq!(one[0].text.chars().count(), CLIP + 1);
        assert!(one[0].text.ends_with('…'));
        let many: Vec<String> = (0..LINES).map(|i| format!("2026-12-04T10:00:01Z {i} {}", "x".repeat(CLIP))).collect();
        let kept = shown(&many);
        assert!(kept.len() < LINES && kept.last().unwrap().text.starts_with(&format!("{} ", LINES - 1)), "the newest lines are kept");
        let size: usize = kept.iter().map(|l| serde_json::to_string(l).unwrap().len() + 1).sum();
        assert!(size <= BUDGET);
        let quoted: Vec<String> = (0..LINES).map(|_| format!("2026-12-04T10:00:01Z {}", "\"".repeat(CLIP))).collect();
        assert!(serde_json::to_string(&shown(&quoted)).unwrap().len() < 4 * 1024 * 1024, "escaped quotes count too");
    }

    #[test]
    fn lines_split_into_time_level_pod_and_message() {
        let lines = [
            "[pod/cardless-6vrg/app] 2026-12-01T10:23:48.813727169+07:00 2026-12-01 10:23:48.813 [ERROR] - db down".to_string(),
            "[pod/nats-0/nats] 2026-08-18T13:25:18.429453945+07:00 [7] 2026/08/18 06:25:18.429395 [INF] ready".to_string(),
            "2026-12-04T10:00:01.123456789Z GET /health 200".to_string(),
            "no time".to_string(),
        ];
        let shown = shown(&lines);
        let cols = |l: &LogLine| (l.time.clone(), l.level.clone(), l.source.clone(), l.text.clone());
        let s = String::from;
        assert_eq!(cols(&shown[0]), (s("2026-12-01T10:23:48.813727169+07:00"), s("ERROR"), s("cardless-6vrg/app"), s("db down")));
        assert_eq!(shown[0].status, Some(Status::Error));
        assert_eq!(cols(&shown[1]), (s("2026-08-18T13:25:18.429453945+07:00"), s("INFO"), s("nats-0/nats"), s("[7] 2026/08/18 06:25:18.429395 [INF] ready")));
        assert_eq!(cols(&shown[2]), (s("2026-12-04T10:00:01.123456789Z"), s(""), s(""), s("GET /health 200")));
        assert_eq!(cols(&shown[3]), (s(""), s(""), s(""), s("no time")));
        assert_eq!(last_time(&lines), Some("2026-12-04T10:00:01.123456789Z"));
        assert_eq!(skip_stamp("2026-12-01T10:23:48,813+0700 WARN: slow"), "WARN: slow");
        assert_eq!(leading_level("WARN: slow").map(|(l, m)| (l.0, m)), Some(("WARN", "slow")));
        assert_eq!(leading_level("Warming up"), None);
        assert_eq!(leading_level("[ INFO] - ok").map(|(l, m)| (l.0, m)), Some(("INFO", "ok")));
        assert!(no_pods("No resources found in default namespace.\n") && !no_pods("x"));
        for (line, want) in [
            (r#"{"level":"warn","msg":"slow"}"#, Some("WARN")),
            (r#"{"level":"info","msg":"no error here"}"#, Some("INFO")),
            ("level=error msg=boom", Some("ERROR")),
            ("E1204 10:00:01.1 1 x.go:1] failed", Some("ERROR")),
            ("W1204 10:00:01.1 1 x.go:1] slow", Some("WARN")),
            ("java.lang.NullPointerException: x", Some("ERROR")),
            ("disk [WARNING] 91% full", Some("WARN")),
            ("GET /health 200", None),
            ("errors=0 warnings=0", None),
        ] {
            assert_eq!(level(line).map(|l| l.0), want, "{line}");
        }
    }
}
