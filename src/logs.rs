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

/// A line's timestamp, if it has one.
fn time_of(line: &str) -> Option<&str> {
    let (_, line) = split_prefix(line);
    line.split_once(' ').map(|(t, _)| t).filter(|t| t.len() >= 20 && t.as_bytes()[4] == b'-' && t.ends_with('Z'))
}

/// The lines of kubectl's output in time order: several pods come one pod
/// after another. A line without a time stays after the one before it.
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
            lines.push(line.to_owned());
        }
    }
    let extra = lines.len().saturating_sub(LINES);
    lines.drain(..extra);
}

/// The lines as shown: the time (`2026-12-04 09:30:05`), the pod and
/// container for a namespace's log, the message, and its level.
pub fn shown(lines: &[String]) -> Vec<LogLine> {
    lines
        .iter()
        .map(|l| {
            let (prefix, rest) = split_prefix(l);
            // `[pod/web-1/web]` reads as `web-1/web`.
            let source = prefix.get(5..prefix.len().saturating_sub(1)).unwrap_or_default().to_owned();
            let (time, text) = match time_of(l) {
                Some(t) => (format!("{} {}", &t[..10], &t[11..19]), rest[t.len()..].strip_prefix(' ').unwrap_or(&rest[t.len()..]).to_owned()),
                None => (String::new(), rest.to_owned()),
            };
            let status = level(&text);
            LogLine { time, source, text, status }
        })
        .collect()
}

/// A line's level, to colour it: a structured one (`level=warn`,
/// `"level":"error"`, klog's `E1204`) wins; else an error or warning word.
pub fn level(text: &str) -> Option<Status> {
    let b = text.as_bytes();
    if b.len() > 5 && b[1..5].iter().all(u8::is_ascii_digit) && b[5] == b' ' {
        match b[0] {
            b'E' | b'F' => return Some(Status::Error),
            b'W' => return Some(Status::Warning),
            b'I' => return None,
            _ => {}
        }
    }
    let lower = text.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let of = |w: &str| match w {
        "error" | "err" | "fatal" | "panic" | "critical" | "crit" | "emerg" | "alert" | "exception" | "traceback" => Some(Status::Error),
        _ if w.ends_with("exception") => Some(Status::Error),
        "warn" | "warning" => Some(Status::Warning),
        _ => None,
    };
    if let Some(w) = words.windows(2).find(|w| matches!(w[0], "level" | "lvl" | "severity" | "loglevel")) {
        return of(w[1]);
    }
    words.iter().find_map(|w| of(w))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(cols, [t("2026-12-04 10:00:01", "api-2/api", "a"), t("2026-12-04 10:00:03", "web-1/web", "c"), t("2026-12-04 10:00:04", "api-2/api", "d"), t("", "", "  at stack"), t("2026-12-04 10:00:05", "web-1/web", "e")]);
        assert_eq!(last_time(&lines), Some("2026-12-04T10:00:05Z"));
        let mut kept = lines.clone();
        merge(&mut kept, "[pod/web-1/web] 2026-12-04T10:00:05Z e\n[pod/api-2/api] 2026-12-04T10:00:05Z f\n");
        assert_eq!(kept.len(), lines.len() + 1, "the repeated line is skipped, the other pod's is kept");
        assert_eq!(split_prefix("[not a pod] x"), ("", "[not a pod] x"));
    }

    #[test]
    fn times_are_shown_in_their_column_and_levels_coloured() {
        let lines = ["2026-12-04T10:00:01.123456789Z GET /health 200".to_string(), "no time".to_string()];
        let shown = shown(&lines);
        assert_eq!((shown[0].time.as_str(), shown[0].source.as_str(), shown[0].text.as_str()), ("2026-12-04 10:00:01", "", "GET /health 200"));
        assert_eq!((shown[1].time.as_str(), shown[1].text.as_str()), ("", "no time"));
        for (line, want) in [
            ("ERROR db: connection refused", Some(Status::Error)),
            (r#"{"level":"warn","msg":"slow"}"#, Some(Status::Warning)),
            (r#"{"level":"info","msg":"no error here"}"#, None),
            ("level=error msg=boom", Some(Status::Error)),
            ("E1204 10:00:01.1 1 x.go:1] failed", Some(Status::Error)),
            ("W1204 10:00:01.1 1 x.go:1] slow", Some(Status::Warning)),
            ("java.lang.NullPointerException: x", Some(Status::Error)),
            ("[WARNING] disk 91% full", Some(Status::Warning)),
            ("GET /health 200", None),
            ("errors=0 warnings=0", None),
        ] {
            assert_eq!(level(line), want, "{line}");
        }
    }
}
