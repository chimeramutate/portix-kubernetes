//! A pod's log over time: which lines to ask kubectl for, and new lines from
//! a live log added without repeating any. kubectl runs with --timestamps,
//! so each line starts with its RFC 3339 time, in UTC.

use portix_extension::ui::{LogLine, Status};

/// Lines asked for at a time, per pod; extension.toml allows this `--tail`.
pub const LINES: usize = 2000;
pub const LINES_ARG: &str = "2000";
/// Most lines a tab keeps: each pod of a namespace keeps its own reach, and
/// older lines come in [`LINES`] at a time up to this.
pub const KEEP: usize = 10_000;

/// The quick ranges, as the time range shows them.
pub const WINDOWS: [&str; 6] = ["Newest 2000 lines", "Last 15 minutes", "Last 1 hour", "Last 4 hours", "Last 24 hours", "Last 7 days"];
/// The window while an absolute start and end are in use.
pub const ABSOLUTE: &str = "absolute";

/// Bytes of log read forward from a range's start, per pod: under the 8 MB
/// Portix keeps of a command's output, which keeps the end, not the start.
pub const LIMIT_ARG: &str = "4000000";

/// kubectl's arguments after `--timestamps` for a window; `from` is an
/// absolute range's start, already checked. A range reads forward from its
/// start; [`pick`] drops what is past its end.
pub fn window_args(window: &str, from: Option<&str>, until: Option<i64>) -> Vec<String> {
    if let (ABSOLUTE, Some(t)) = (window, from) {
        // A range ending now is read back from now; one ending earlier, forward from its start.
        let (cap, n) = if until.is_some() { ("--limit-bytes", LIMIT_ARG) } else { ("--tail", LINES_ARG) };
        return vec!["--since-time".into(), t.into(), cap.into(), n.into()];
    }
    match window_secs(window) {
        Some(s) if s % 3600 == 0 => vec!["--since".into(), format!("{}h", s / 3600), "--tail".into(), LINES_ARG.into()],
        Some(s) => vec!["--since".into(), format!("{}m", s / 60), "--tail".into(), LINES_ARG.into()],
        None => vec!["--tail".into(), LINES_ARG.into()],
    }
}

/// How far back a quick range reaches, in seconds; none for the newest lines.
pub fn window_secs(window: &str) -> Option<i64> {
    match window {
        "Last 15 minutes" => Some(15 * 60),
        "Last 1 hour" => Some(3600),
        "Last 4 hours" => Some(4 * 3600),
        "Last 24 hours" => Some(24 * 3600),
        "Last 7 days" => Some(168 * 3600),
        _ => None,
    }
}

/// How long ago, said short: "40 min", "1 h 42 min", "2 days 3 h".
pub fn ago(secs: i64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    match (d, h, m) {
        (0, 0, 0) => "under a minute".into(),
        (0, 0, m) => format!("{m} min"),
        (0, h, 0) => format!("{h} h"),
        (0, h, m) => format!("{h} h {m} min"),
        (1, 0, _) => "1 day".into(),
        (1, h, _) => format!("1 day {h} h"),
        (d, 0, _) => format!("{d} days"),
        (d, h, _) => format!("{d} days {h} h"),
    }
}

/// What the log says above its lines when they do not reach as far back as
/// the range asked: lines come [`LINES`] at a time, so on a busy pod "Last
/// 7 days" may show only the last hour until older lines are loaded.
pub fn reach_note(lines: &[String], window: &str, more: bool, now: i64) -> Option<String> {
    let oldest = lines.iter().find_map(|l| time_of(l)).and_then(utc_secs)?;
    let back = ago((now - oldest).max(0));
    if lines.len() >= KEEP {
        return Some(format!("Showing the newest {KEEP} lines, back {back}. Pick an absolute range for earlier ones."));
    }
    let span = window_secs(window);
    // Fewer than a full load: the pod wrote no more. Or it reaches the start already.
    if !more || lines.len() < LINES || span.is_some_and(|w| now - oldest >= w - 60) {
        return None;
    }
    let of = span.map(|_| format!(" of the {}", window.to_lowercase())).unwrap_or_default();
    Some(format!("These {} lines go back {back}{of}. Scroll to the top for older ones.", lines.len()))
}

/// A range's end, in seconds since 1970, when it is in the past: kubectl
/// cannot stop at a time, so such a range is read from its start. An end
/// within [`NOW_SLACK`] seconds of `now`, or later, is none: the range is
/// read back from now, its newest lines, like a quick range.
pub fn range_end(to: Option<&str>, now: i64) -> Option<i64> {
    to.and_then(utc_secs).filter(|&end| end < now - NOW_SLACK)
}
pub const NOW_SLACK: i64 = 300;

/// A time Portix sent in RFC 3339 with the user's offset, checked before
/// it goes to kubectl.
pub fn checked_time(input: &str) -> Option<String> {
    let t = input.trim();
    (is_stamp(t) && utc_secs(t).is_some() && t.bytes().all(|b| b.is_ascii_digit() || b"-:T.+Z".contains(&b))).then(|| t.to_owned())
}

/// An RFC 3339 time as seconds since 1970, its fraction dropped: lines from
/// clusters with other offsets compare with a range's end.
pub fn utc_secs(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    let n = |r: std::ops::Range<usize>| b.get(r.clone()).filter(|d| d.iter().all(u8::is_ascii_digit)).and_then(|_| t[r].parse::<i64>().ok());
    if [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')].iter().any(|(i, c)| b.get(*i) != Some(c)) {
        return None;
    }
    let (y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let offset = match b.get(i) {
        Some(b'Z') if i + 1 == b.len() => 0,
        Some(c @ (b'+' | b'-')) if i + 6 == b.len() && b[i + 3] == b':' => (n(i + 1..i + 3)? * 3600 + n(i + 4..i + 6)? * 60) * if *c == b'+' { 1 } else { -1 },
        _ => return None,
    };
    // Days since 1970 from the civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + s - offset)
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
pub fn time_of(line: &str) -> Option<&str> {
    let (_, line) = split_prefix(line);
    line.split_once(' ').map(|(t, _)| t).filter(|t| is_stamp(t))
}

/// The moment a kubectl time stands for: seconds since 1970 and the
/// nanoseconds, so times in different offsets, or with more or fewer
/// fractional digits, compare as the moments they are.
fn instant(t: &str) -> Option<(i64, u32)> {
    let secs = utc_secs(t)?;
    let digits: String = t.get(20..).filter(|_| t.as_bytes().get(19) == Some(&b'.')).unwrap_or_default().chars().take_while(char::is_ascii_digit).take(9).collect();
    Some((secs, format!("{digits:0<9}").parse().unwrap_or(0)))
}

/// Several logs as one, in time order, only the newest [`LINES`]: more are
/// never shown, so with many pods of long lines nothing more is copied.
/// With a range's end (seconds since 1970), the lines up to it, the oldest
/// [`LINES`]: a range is read forward from its start.
/// A line without a time stays after the one before it.
pub fn pick(texts: &[&str], until: Option<i64>) -> String {
    let lines = sorted(texts);
    let Some(until) = until else {
        let skip = lines.len().saturating_sub(KEEP);
        return lines[skip..].iter().map(|(_, l)| format!("{l}\n")).collect();
    };
    lines.iter().filter(|(at, _)| at.is_none_or(|(s, _)| s <= until)).take(KEEP).map(|(_, l)| format!("{l}\n")).collect()
}

/// The lines of several logs with their moments, in time order; a line
/// without a time has the one before it.
fn sorted<'a>(texts: &[&'a str]) -> Vec<(Option<(i64, u32)>, &'a str)> {
    let mut lines = Vec::new();
    for text in texts {
        let mut last = None;
        for l in text.lines() {
            if let Some(t) = time_of(l) {
                last = instant(t);
            }
            lines.push((last, l));
        }
    }
    lines.sort_by_key(|(at, _)| *at);
    lines
}

/// The newest [`LINES`] written before `before`, the oldest line shown.
pub fn older(texts: &[&str], before: &str) -> String {
    let Some(before) = instant(before) else { return String::new() };
    let lines: Vec<_> = sorted(texts).into_iter().filter(|(at, _)| at.is_some_and(|a| a < before)).collect();
    let skip = lines.len().saturating_sub(LINES);
    lines[skip..].iter().map(|(_, l)| format!("{l}\n")).collect()
}

/// Where to read older lines from: as far before the oldest line as the
/// lines shown span, scaled to [`LINES`] of them, a minute at least, and
/// not before the range's `start`. The time for `--since-time`, and in seconds.
pub fn older_since(oldest: &str, newest: &str, count: usize, start: Option<i64>) -> (String, i64) {
    let (o, n) = (utc_secs(oldest).unwrap_or(0), utc_secs(newest).unwrap_or(0));
    let span = ((n - o).max(0) * LINES as i64 / count.max(1) as i64).max(60);
    let at = start.map_or(o - span, |s| (o - span).max(s));
    (rfc3339(at), at)
}

/// Seconds since 1970 as RFC 3339 in UTC, as kubectl reads it.
pub fn rfc3339(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // The civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

/// The newest line's time: where a live log asks from next.
pub fn last_time(lines: &[String]) -> Option<&str> {
    lines.iter().rev().find_map(|l| time_of(l))
}

/// Adds what kubectl returned for `--since-time <last>`: that second comes
/// again, so a line not newer than the last one is skipped when it is
/// already there. Only the newest [`LINES`] are kept; returns how many old
/// ones went.
pub fn merge(lines: &mut Vec<String>, new: &str) -> usize {
    let last = last_time(lines).and_then(instant);
    for line in new.lines() {
        let repeat = match (last, time_of(line).and_then(instant)) {
            (Some(last), Some(at)) => at < last || (at == last && lines.iter().rev().take_while(|l| time_of(l).and_then(instant) == Some(at)).any(|l| l == line)),
            _ => false,
        };
        if !repeat {
            lines.push(keep(line));
        }
    }
    let extra = lines.len().saturating_sub(KEEP);
    lines.drain(..extra);
    // Many huge lines: the oldest long ones are cut back first.
    let mut total: usize = lines.iter().map(String::len).sum();
    for l in lines.iter_mut() {
        if total <= TOTAL_BYTES {
            break;
        }
        if l.len() > SHORT_BYTES {
            total -= l.len();
            *l = cut(l, SHORT_BYTES);
            total += l.len();
        }
    }
    extra
}

/// Most bytes of a line kept, for "Show more": a line longer ends in `…`.
const LINE_BYTES: usize = 256 * 1024;
/// Most bytes of all lines kept; past it, the oldest long lines are cut to
/// [`SHORT_BYTES`], still more than [`CLIP`] characters.
const TOTAL_BYTES: usize = 8 * 1024 * 1024;
const SHORT_BYTES: usize = 16 * 1024;

fn keep(line: &str) -> String {
    cut(line, LINE_BYTES)
}

fn cut(line: &str, most: usize) -> String {
    if line.len() <= most {
        return line.to_owned();
    }
    let mut end = most;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// A line's columns: kubectl's time (Portix shows it in local time), the
/// level, the pod and container for a namespace's log, and the message
/// without the app's own time and level, which have their columns.
pub fn parts(l: &str) -> LogLine {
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
    LogLine { time, level, source, text: text.to_owned(), status, ..LogLine::default() }
}

/// The event id of "Show all" on a line, numbered from the tab's first: a
/// live log drops old lines, so a number already sent still finds its line.
pub fn open_id(n: usize) -> String {
    format!("line:{n}")
}

/// The lines as shown, the first numbered `first`: a message too long to
/// show is clipped, and Portix offers "Show more" on it. `whole` is the
/// line sent whole in its place, by number.
pub fn shown(lines: &[String], first: usize, whole: Option<usize>) -> Vec<LogLine> {
    let mut shown: Vec<LogLine> = Vec::new();
    // Each message: its first line, numbered, and the lines that go on from it.
    let mut groups: Vec<(usize, LogLine, Vec<String>)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let line = parts(l);
        match groups.last_mut() {
            Some((_, head, more)) if head.source == line.source && goes_on(&line.text) => more.push(line.text),
            _ => groups.push((first + i, line, Vec::new())),
        }
    }
    for (n, mut line, more) in groups {
        let first_line = clip(&line.text);
        if first_line.is_some() || !more.is_empty() {
            let whole_text = std::iter::once(line.text.as_str()).chain(more.iter().map(String::as_str)).collect::<Vec<_>>().join("\n");
            line.total = whole_text.chars().count();
            line.total_lines = if more.is_empty() { 0 } else { more.len() + 1 };
            line.open = open_id(n);
            if whole == Some(n) {
                line.expanded = true;
                line.text = cut(&whole_text, SENT_BYTES);
            } else {
                line.text = first_line.unwrap_or(line.text);
            }
        }
        shown.push(line);
    }
    // Portix draws a view of at most 4 MB: past the budget, the oldest lines go.
    // Counted as sent, escapes and all: a JSON log's quotes double in size.
    let size = |l: &LogLine| serde_json::to_string(l).map_or(0, |j| j.len() + 1);
    // The line shown whole stays: the user asked for it.
    let mut total: usize = shown.iter().map(size).sum();
    shown.retain(|l| {
        if total <= BUDGET || l.expanded {
            return true;
        }
        total -= size(l);
        false
    });
    shown
}

/// Whether a message's line goes on from the one before, as a stack trace
/// or laid-out JSON does: indented, or starting as such lines do.
fn goes_on(text: &str) -> bool {
    text.starts_with([' ', '\t', '}', ']', ')'])
        || ["at ", "Caused by", "...", "File \""].iter().any(|p| text.starts_with(p))
}

/// Most bytes of a message sent when it is opened.
const SENT_BYTES: usize = 1024 * 1024;

/// Most characters of a message shown; a longer one ends in `…`.
pub const CLIP: usize = 2000;

/// Bytes of log lines sent to Portix at most, under its 4 MB for a view.
const BUDGET: usize = 3 * 1024 * 1024;

fn clip(text: &str) -> Option<String> {
    text.char_indices().nth(CLIP).map(|(end, _)| text[..end].to_owned())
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
    fn a_short_log_says_how_far_back_it_goes() {
        assert_eq!((ago(30), ago(40 * 60), ago(3600), ago(6120), ago(86400 + 7200), ago(3 * 86400)), ("under a minute".into(), "40 min".into(), "1 h".into(), "1 h 42 min".into(), "1 day 2 h".into(), "3 days".into()));
        let now = 1_796_830_000;
        let lines = |n: usize, back: i64| (0..n).map(|i| format!("{} line {i}", rfc3339(now - back + i as i64))).collect::<Vec<_>>();
        assert_eq!(reach_note(&lines(LINES, 6120), "Last 7 days", true, now).as_deref(), Some("These 2000 lines go back 1 h 42 min of the last 7 days. Scroll to the top for older ones."));
        assert_eq!(reach_note(&lines(LINES, 6120), "Newest 2000 lines", true, now).as_deref(), Some("These 2000 lines go back 1 h 42 min. Scroll to the top for older ones."));
        assert_eq!(reach_note(&lines(LINES, 15 * 60), "Last 15 minutes", true, now), None, "the whole range is shown");
        assert_eq!(reach_note(&lines(120, 6120), "Last 7 days", true, now), None, "the pod wrote no more");
        assert_eq!(reach_note(&lines(LINES, 6120), "Last 7 days", false, now), None, "nothing older to load");
        assert!(reach_note(&lines(KEEP, 90_000), "Last 7 days", true, now).unwrap().starts_with("Showing the newest 10000 lines, back 1 day 1 h."));
    }

    #[test]
    fn a_huge_line_is_kept_clipped() {
        let mut lines = Vec::new();
        merge(&mut lines, &format!("2026-12-04T10:00:01.000000001Z {}\n", "é".repeat(LINE_BYTES)));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].len() <= LINE_BYTES + 3 && lines[0].starts_with("2026-12-04T10:00:01") && lines[0].ends_with('…'));
        // Many huge lines: the oldest are cut back, the total stays bounded.
        let mut many = Vec::new();
        let huge = format!("2026-12-04T10:00:01Z {}\n", "x".repeat(LINE_BYTES - 100));
        merge(&mut many, &huge.repeat(40));
        assert!(many.iter().map(String::len).sum::<usize>() <= TOTAL_BYTES);
        assert!(many[0].len() <= SHORT_BYTES + 3 && many[39].len() > SHORT_BYTES, "the newest stay whole");
    }

    #[test]
    fn many_logs_keep_the_newest_lines_in_time_order() {
        let a = "2026-12-04T10:00:01Z a1\n2026-12-04T10:00:03Z a3\n";
        let b = "2026-12-04T10:00:02Z b2\n  more of b2\n";
        assert_eq!(pick(&[a, b], None), "2026-12-04T10:00:01Z a1\n2026-12-04T10:00:02Z b2\n  more of b2\n2026-12-04T10:00:03Z a3\n");
        let many: String = (0..KEEP + 50).map(|i| format!("2026-12-04T{:02}:{:02}:{:02}Z n{i}\n", 8 + i / 3600, i / 60 % 60, i % 60)).collect();
        let kept = pick(&[&many], None);
        assert_eq!(kept.lines().count(), KEEP);
        assert!(kept.ends_with(&format!("n{}\n", KEEP + 49)), "the newest stay");
    }

    #[test]
    fn every_pod_keeps_its_own_reach_up_to_keep() {
        // Five pods of 2000 lines each: all of them stay, not the newest 2000 of all.
        let pods: Vec<String> = (0..5).map(|p| (0..LINES).map(|i| format!("2026-12-04T{:02}:{:02}:{:02}Z p{p} {i}\n", 8 + i / 3600, i / 60 % 60, i % 60)).collect()).collect();
        let texts: Vec<&str> = pods.iter().map(String::as_str).collect();
        assert_eq!(pick(&texts, None).lines().count(), 5 * LINES);
        let mut lines = Vec::new();
        merge(&mut lines, &pick(&texts, None));
        assert_eq!(lines.len(), KEEP.min(5 * LINES));
    }

    #[test]
    fn older_lines_are_the_newest_before_the_oldest_shown() {
        let a = "2026-12-04T10:00:01Z a1\n2026-12-04T10:00:05Z a5\n2026-12-04T10:00:09Z shown\n";
        let b = "2026-12-04T17:00:03+07:00 b3\n  more of b3\n";
        assert_eq!(older(&[a, b], "2026-12-04T10:00:09Z"), "2026-12-04T10:00:01Z a1\n2026-12-04T17:00:03+07:00 b3\n  more of b3\n2026-12-04T10:00:05Z a5\n");
        let many: String = (0..LINES + 50).map(|i| format!("2026-12-04T10:{:02}:{:02}Z n{i}\n", i / 60 % 60, i % 60)).collect();
        let got = older(&[&many], "2026-12-05T00:00:00Z");
        assert_eq!(got.lines().count(), LINES);
        assert!(got.ends_with(&format!("n{}\n", LINES + 49)), "the ones just before stay");
    }

    #[test]
    fn older_lines_are_asked_from_a_span_like_the_one_shown() {
        // 2000 lines over 15 minutes: the 15 minutes before the oldest.
        let (since, at) = older_since("2026-12-04T10:00:00Z", "2026-12-04T10:15:00Z", LINES, None);
        assert_eq!((since.as_str(), at), ("2026-12-04T09:45:00Z", utc_secs("2026-12-04T09:45:00Z").unwrap()));
        // Fewer lines in the same time: further back. Never before the range's start.
        assert_eq!(older_since("2026-12-04T10:00:00Z", "2026-12-04T10:15:00Z", LINES / 2, None).0, "2026-12-04T09:30:00Z");
        assert_eq!(older_since("2026-12-04T10:00:00Z", "2026-12-04T10:15:00Z", LINES, utc_secs("2026-12-04T09:50:00Z")).0, "2026-12-04T09:50:00Z");
        // All in one second: a minute back at least.
        assert_eq!(older_since("2026-12-04T10:00:00Z", "2026-12-04T10:00:00Z", LINES, None).0, "2026-12-04T09:59:00Z");
        assert_eq!(rfc3339(utc_secs("2024-02-29T23:59:59Z").unwrap()), "2024-02-29T23:59:59Z");
        assert_eq!(window_secs("Last 4 hours"), Some(4 * 3600));
        assert_eq!(window_secs("Newest 2000 lines"), None);
    }

    #[test]
    fn lines_sort_by_the_moment_whatever_the_offset() {
        // Nodes in UTC and in +07:00: 12:30Z is 19:30 at +07:00, between these two.
        let utc = "2026-12-06T12:30:00Z u\n";
        let wib = "2026-12-06T19:10:00+07:00 w1\n2026-12-06T19:50:00+07:00 w2\n";
        assert_eq!(pick(&[utc, wib], None), "2026-12-06T19:10:00+07:00 w1\n2026-12-06T12:30:00Z u\n2026-12-06T19:50:00+07:00 w2\n");
        // A whole second comes before its fractions.
        assert_eq!(pick(&["2026-12-06T12:00:00.5Z b\n", "2026-12-06T12:00:00Z a\n"], None), "2026-12-06T12:00:00Z a\n2026-12-06T12:00:00.5Z b\n");
    }

    #[test]
    fn live_lines_in_another_offset_are_not_taken_for_old_ones() {
        let mut lines: Vec<String> = vec!["2026-12-06T19:50:00+07:00 w".into()];
        merge(&mut lines, "2026-12-06T12:30:00Z old\n2026-12-06T12:55:00Z new\n");
        assert_eq!(lines.iter().map(|l| l.rsplit(' ').next().unwrap()).collect::<Vec<_>>(), ["w", "new"]);
    }

    #[test]
    fn each_choice_asks_kubectl_for_its_lines() {
        assert_eq!(window_args("Newest 2000 lines", None, None), ["--tail", "2000"]);
        assert_eq!(window_args("Last 1 hour", None, None), ["--since", "1h", "--tail", "2000"]);
        assert_eq!(window_args("Last 7 days", None, None), ["--since", "168h", "--tail", "2000"]);
        assert_eq!(window_args(ABSOLUTE, None, None), ["--tail", "2000"], "no range picked yet");
        assert_eq!(window_args(ABSOLUTE, Some("2026-12-04T09:30:00+07:00"), Some(1)), ["--since-time", "2026-12-04T09:30:00+07:00", "--limit-bytes", LIMIT_ARG]);
        assert_eq!(window_args(ABSOLUTE, Some("2026-12-04T09:30:00+07:00"), None), ["--since-time", "2026-12-04T09:30:00+07:00", "--tail", "2000"], "a range to now: its newest lines");
        let now = utc_secs("2026-12-05T10:00:00Z").unwrap();
        assert_eq!(range_end(Some("2026-12-05T17:00:00+07:00"), now), None, "ends now");
        assert_eq!(range_end(Some("2026-12-05T16:58:00+07:00"), now), None, "a moment ago is now");
        assert_eq!(range_end(Some("2026-12-05T09:00:00Z"), now), utc_secs("2026-12-05T09:00:00Z"));
    }

    #[test]
    fn only_rfc3339_times_go_to_kubectl() {
        assert_eq!(checked_time(" 2026-12-04T09:30:00+07:00 ").as_deref(), Some("2026-12-04T09:30:00+07:00"));
        assert_eq!(checked_time("2026-12-04T09:30:00Z").as_deref(), Some("2026-12-04T09:30:00Z"));
        for bad in ["", "yesterday", "2026-12-04 09:30", "2026-13-01T10:00:00Z", "2026-12-04T09:30:00+07:00;id"] {
            assert_eq!(checked_time(bad), None, "{bad:?}");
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
        merge(&mut many, &"x\n".repeat(KEEP + 10));
        assert_eq!(many.len(), KEEP);
    }

    #[test]
    fn all_pods_read_as_one_stream() {
        let text = "[pod/web-1/web] 2026-12-04T10:00:03Z c\n[pod/web-1/web] 2026-12-04T10:00:05Z e\n[pod/api-2/api] 2026-12-04T10:00:01Z a\n[pod/api-2/api] 2026-12-04T10:00:04Z d\n  at stack\n";
        let lines: Vec<String> = pick(&[text], None).lines().map(str::to_owned).collect();
        let cols: Vec<(String, String, String)> = shown(&lines, 0, None).into_iter().map(|l| (l.time, l.source, l.text)).collect();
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
        let one = shown(&[long], 7, None);
        assert_eq!(one[0].text.chars().count(), CLIP);
        assert_eq!((one[0].total, one[0].open.as_str(), one[0].expanded), (CLIP + 10, "line:7", false), "numbered from the first line");
        assert!(shown(&["2026-12-04T10:00:01Z short".into()], 0, None)[0].open.is_empty());
        let many: Vec<String> = (0..LINES).map(|i| format!("2026-12-04T10:00:01Z {i} {}", "x".repeat(CLIP))).collect();
        let kept = shown(&many, 0, None);
        assert!(kept.len() < LINES && kept.last().unwrap().text.starts_with(&format!("{} ", LINES - 1)), "the newest lines are kept");
        let size: usize = kept.iter().map(|l| serde_json::to_string(l).unwrap().len() + 1).sum();
        assert!(size <= BUDGET);
        // Shown whole in its place, among the others, and kept within the budget.
        let mut huge = many.clone();
        huge[0] = format!("2026-12-04T10:00:01Z {{\"a\":\"{}\"}}", "y".repeat(LINE_BYTES - 100));
        let opened = shown(&huge, 5, Some(5));
        assert!(opened[0].expanded && opened[0].open == "line:5" && opened[0].text.len() > LINE_BYTES / 2);
        assert!(opened.len() > 1 && !opened[1].expanded, "the other lines are still there");
        assert!(serde_json::to_string(&opened).unwrap().len() <= BUDGET + 4096);
        let quoted: Vec<String> = (0..LINES).map(|_| format!("2026-12-04T10:00:01Z {}", "\"".repeat(CLIP))).collect();
        assert!(serde_json::to_string(&shown(&quoted, 0, None)).unwrap().len() < 4 * 1024 * 1024, "escaped quotes count too");
    }

    #[test]
    fn lines_split_into_time_level_pod_and_message() {
        let lines = [
            "[pod/cardless-6vrg/app] 2026-12-01T10:23:48.813727169+07:00 2026-12-01 10:23:48.813 [ERROR] - db down".to_string(),
            "[pod/nats-0/nats] 2026-08-18T13:25:18.429453945+07:00 [7] 2026/08/18 06:25:18.429395 [INF] ready".to_string(),
            "2026-12-04T10:00:01.123456789Z GET /health 200".to_string(),
            "no time".to_string(),
        ];
        let shown = shown(&lines, 0, None);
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

    #[test]
    fn times_with_any_offset_compare_as_one_clock() {
        assert_eq!(utc_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_secs("2026-12-04T10:00:00Z"), utc_secs("2026-12-04T17:00:00.123456789+07:00"));
        assert_eq!(utc_secs("2000-03-01T00:00:00Z"), Some(951_868_800), "past a leap day");
        for bad in ["2026-12-04T10:00:00", "2026-12-04 10:00:00Z", "2026-12-04T10:00:00+0700", "x"] {
            assert_eq!(utc_secs(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_range_keeps_its_oldest_lines_up_to_its_end() {
        let a = "2026-12-04T10:00:01Z a1\n2026-12-04T17:00:03+07:00 a3\n  more of a3\n2026-12-04T10:00:09Z late\n";
        let b = "2026-12-04T10:00:02Z b2\n";
        let until = utc_secs("2026-12-04T17:00:05+07:00");
        assert_eq!(pick(&[a, b], until), "2026-12-04T10:00:01Z a1\n2026-12-04T10:00:02Z b2\n2026-12-04T17:00:03+07:00 a3\n  more of a3\n");
        let many: String = (0..KEEP + 50).map(|i| format!("2026-12-04T{:02}:{:02}:{:02}Z n{i}\n", 8 + i / 3600, i / 60 % 60, i % 60)).collect();
        let kept = pick(&[&many], utc_secs("2026-12-05T00:00:00Z"));
        assert_eq!(kept.lines().count(), KEEP);
        assert!(kept.starts_with("2026-12-04T08:00:00Z n0\n"), "a range starts at its start");
    }


    #[test]
    fn a_stack_trace_is_one_folded_message() {
        let mut lines = vec!["[pod/web-1/web] 2026-12-04T10:00:01Z ERROR boom: java.lang.NullPointerException".to_string()];
        lines.extend((0..1999).map(|i| format!("[pod/web-1/web] 2026-12-04T10:00:01Z     at com.foo.Bar.f{i}(Bar.java:{i})")));
        lines.push("[pod/api-2/api] 2026-12-04T10:00:01Z   indented, but another pod's".into());
        lines.push("[pod/web-1/web] 2026-12-04T10:00:02Z next message".into());
        let folded = shown(&lines, 10, None);
        assert_eq!(folded.len(), 3, "one row for the trace, then the others");
        assert_eq!((folded[0].total_lines, folded[0].open.as_str(), folded[0].text.as_str()), (2000, "line:10", "boom: java.lang.NullPointerException"));
        assert_eq!(folded[2].text, "next message");
        let opened = shown(&lines, 10, Some(10));
        assert!(opened[0].expanded && opened[0].text.lines().count() == 2000 && opened[0].text.ends_with("(Bar.java:1998)"));
    }
}
