//! LogLens — streaming / parallel log analysis for large files.
//!
//! The whole file is never loaded into memory. Small inputs (and stdin)
//! are streamed line-by-line through a [`BufRead`]; large regular files
//! are split into newline-aligned byte ranges that are analysed in
//! parallel with `rayon` and then merged.
//!
//! ```
//! use loglens::{analyze_reader, Config};
//! let log = b"2026-12-31 10:00:00 INFO started\n2026-12-31 10:01:00 ERROR boom 10.0.0.1\n";
//! let stats = analyze_reader(&log[..], &Config::default()).unwrap();
//! assert_eq!(stats.total_lines, 2);
//! assert_eq!(stats.error_count(), 1);
//! ```

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use rayon::prelude::*;

/// Log severity recognised by LogLens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Other,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Other => "OTHER",
        }
    }
    /// All levels in display order.
    pub const ALL: [Level; 5] = [
        Level::Error,
        Level::Warn,
        Level::Info,
        Level::Debug,
        Level::Other,
    ];
}

/// Analysis options.
#[derive(Debug, Clone)]
pub struct Config {
    /// Case-insensitive substring; only matching lines are counted.
    pub filter: Option<String>,
    /// How many entries to keep in each "top" list in reports.
    pub top_n: usize,
    /// Files at least this many bytes use the parallel chunk path.
    pub parallel_threshold: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            filter: None,
            top_n: 10,
            parallel_threshold: 1 << 20, // 1 MiB
        }
    }
}

/// Aggregated result of analysing a log.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Lines scanned before filtering.
    pub scanned_lines: u64,
    /// Lines counted (after filtering; equals `scanned_lines` with no filter).
    pub total_lines: u64,
    /// Bytes scanned (sum of line lengths incl. newline, as read).
    pub total_bytes: u64,
    pub error: u64,
    pub warn: u64,
    pub info: u64,
    pub debug: u64,
    pub other: u64,
    /// Normalised message -> count (all levels).
    pub messages: HashMap<String, u64>,
    /// Normalised ERROR/WARN message -> count.
    pub error_messages: HashMap<String, u64>,
    pub ips: HashMap<String, u64>,
    /// HTTP-like status code (100..=599) -> count.
    pub status_codes: HashMap<u16, u64>,
    /// Time bucket label (e.g. `2026-12-31 10:00`) -> count, sorted.
    pub histogram: BTreeMap<String, u64>,
}

impl Stats {
    pub fn level_count(&self, level: Level) -> u64 {
        match level {
            Level::Error => self.error,
            Level::Warn => self.warn,
            Level::Info => self.info,
            Level::Debug => self.debug,
            Level::Other => self.other,
        }
    }
    pub fn error_count(&self) -> u64 {
        self.error
    }
    /// Fraction of counted lines that are ERROR, in `0.0..=1.0`.
    pub fn error_rate(&self) -> f64 {
        if self.total_lines == 0 {
            0.0
        } else {
            self.error as f64 / self.total_lines as f64
        }
    }

    /// Record one raw line (without needing to strip the newline first).
    pub fn record(&mut self, line: &str, filter_lower: Option<&str>) {
        self.scanned_lines += 1;
        self.total_bytes += line.len() as u64;
        let line = line.trim_end_matches(['\n', '\r']);
        if let Some(f) = filter_lower {
            if !line.to_ascii_lowercase().contains(f) {
                return;
            }
        }
        self.total_lines += 1;
        let level = detect_level(line);
        match level {
            Level::Error => self.error += 1,
            Level::Warn => self.warn += 1,
            Level::Info => self.info += 1,
            Level::Debug => self.debug += 1,
            Level::Other => self.other += 1,
        }
        let msg = normalize_message(line);
        if !msg.is_empty() {
            *self.messages.entry(msg.clone()).or_default() += 1;
            if matches!(level, Level::Error | Level::Warn) {
                *self.error_messages.entry(msg).or_default() += 1;
            }
        }
        for ip in extract_ips(line) {
            *self.ips.entry(ip).or_default() += 1;
        }
        if let Some(code) = extract_status(line) {
            *self.status_codes.entry(code).or_default() += 1;
        }
        if let Some(bucket) = time_bucket(line) {
            *self.histogram.entry(bucket).or_default() += 1;
        }
    }

    /// Merge another chunk's stats into `self` (parallel reduction step).
    pub fn merge(&mut self, other: Stats) {
        self.scanned_lines += other.scanned_lines;
        self.total_lines += other.total_lines;
        self.total_bytes += other.total_bytes;
        self.error += other.error;
        self.warn += other.warn;
        self.info += other.info;
        self.debug += other.debug;
        self.other += other.other;
        merge_map(&mut self.messages, other.messages);
        merge_map(&mut self.error_messages, other.error_messages);
        merge_map(&mut self.ips, other.ips);
        merge_map(&mut self.status_codes, other.status_codes);
        for (k, v) in other.histogram {
            *self.histogram.entry(k).or_default() += v;
        }
    }

    pub fn top_messages(&self, n: usize) -> Vec<(String, u64)> {
        top(&self.messages, n)
    }
    pub fn top_errors(&self, n: usize) -> Vec<(String, u64)> {
        top(&self.error_messages, n)
    }
    pub fn top_ips(&self, n: usize) -> Vec<(String, u64)> {
        top(&self.ips, n)
    }
    pub fn top_status(&self, n: usize) -> Vec<(u16, u64)> {
        let mut v: Vec<_> = self.status_codes.iter().map(|(k, c)| (*k, *c)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(n);
        v
    }

    /// Serialise to JSON by hand — keeps the dependency list light.
    pub fn to_json(&self, top_n: usize) -> String {
        let mut s = String::new();
        s.push_str("{\n");
        s.push_str(&format!("  \"scanned_lines\": {},\n", self.scanned_lines));
        s.push_str(&format!("  \"total_lines\": {},\n", self.total_lines));
        s.push_str(&format!("  \"total_bytes\": {},\n", self.total_bytes));
        s.push_str(&format!("  \"error_rate\": {:.6},\n", self.error_rate()));
        s.push_str("  \"levels\": {");
        for (i, l) in Level::ALL.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("\"{}\": {}", l.name(), self.level_count(*l)));
        }
        s.push_str("},\n");
        s.push_str(&format!(
            "  \"top_messages\": {},\n",
            json_pairs(&self.top_messages(top_n))
        ));
        s.push_str(&format!(
            "  \"top_errors\": {},\n",
            json_pairs(&self.top_errors(top_n))
        ));
        s.push_str(&format!("  \"top_ips\": {},\n", json_pairs(&self.top_ips(top_n))));
        s.push_str("  \"status_codes\": [");
        for (i, (code, c)) in self.top_status(top_n).iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("{{\"code\": {code}, \"count\": {c}}}"));
        }
        s.push_str("],\n");
        s.push_str("  \"histogram\": [");
        for (i, (bucket, c)) in self.histogram.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!(
                "{{\"bucket\": {}, \"count\": {c}}}",
                json_str(bucket)
            ));
        }
        s.push_str("]\n}\n");
        s
    }

    /// Human-readable text report for the CLI.
    pub fn to_text(&self, top_n: usize, filter: Option<&str>) -> String {
        let mut out = String::new();
        out.push_str("LogLens report\n==============\n");
        if let Some(f) = filter {
            out.push_str(&format!("Filter: {f:?} (case-insensitive)\n"));
        }
        out.push_str(&format!(
            "Lines: {} counted / {} scanned   Bytes scanned: {}\n",
            self.total_lines, self.scanned_lines, self.total_bytes
        ));
        out.push_str(&format!(
            "Error rate: {:.2}% ({} errors)\n\nLevels\n------\n",
            self.error_rate() * 100.0,
            self.error
        ));
        let max = Level::ALL
            .iter()
            .map(|l| self.level_count(*l))
            .max()
            .unwrap_or(0)
            .max(1);
        for l in Level::ALL {
            let c = self.level_count(l);
            let pct = if self.total_lines == 0 {
                0.0
            } else {
                c as f64 * 100.0 / self.total_lines as f64
            };
            out.push_str(&format!(
                "{:<5} {:>10} {:>6.2}% {}\n",
                l.name(),
                c,
                pct,
                bar(c, max, 30)
            ));
        }
        push_top(&mut out, "Top messages", &self.top_messages(top_n));
        push_top(&mut out, "Top errors/warnings", &self.top_errors(top_n));
        push_top(&mut out, "Top IPs", &self.top_ips(top_n));
        let status = self.top_status(top_n);
        if !status.is_empty() {
            out.push_str("\nTop status codes\n----------------\n");
            for (code, c) in status {
                out.push_str(&format!("{c:>10}  {code}\n"));
            }
        }
        if !self.histogram.is_empty() {
            out.push_str("\nTime histogram (per hour)\n-------------------------\n");
            let hmax = *self.histogram.values().max().unwrap_or(&1);
            for (bucket, c) in &self.histogram {
                out.push_str(&format!("{bucket}  {c:>8} {}\n", bar(*c, hmax, 30)));
            }
        }
        out
    }
}

fn merge_map<K: std::hash::Hash + Eq>(dst: &mut HashMap<K, u64>, src: HashMap<K, u64>) {
    for (k, v) in src {
        *dst.entry(k).or_default() += v;
    }
}

fn top(map: &HashMap<String, u64>, n: usize) -> Vec<(String, u64)> {
    let mut v: Vec<_> = map.iter().map(|(k, c)| (k.clone(), *c)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

fn push_top(out: &mut String, title: &str, items: &[(String, u64)]) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("\n{title}\n{}\n", "-".repeat(title.len())));
    for (msg, c) in items {
        out.push_str(&format!("{c:>10}  {msg}\n"));
    }
}

/// Unicode block bar of `width` cells, proportional to `value / max`.
pub fn bar(value: u64, max: u64, width: usize) -> String {
    if max == 0 || width == 0 {
        return String::new();
    }
    let filled = ((value as f64 / max as f64) * width as f64).round() as usize;
    "█".repeat(filled.min(width))
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_pairs(items: &[(String, u64)]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|(k, c)| format!("{{\"value\": {}, \"count\": {c}}}", json_str(k)))
        .collect();
    format!("[{}]", parts.join(", "))
}

// ---------------------------------------------------------------- parsing

/// Detect severity: first whole-word level token in the line wins.
/// `WARNING` counts as WARN, `ERR`/`FATAL`/`CRITICAL` as ERROR, `TRACE` as DEBUG.
pub fn detect_level(line: &str) -> Level {
    for tok in line.split(|c: char| !c.is_ascii_alphabetic()) {
        match tok.to_ascii_uppercase().as_str() {
            "ERROR" | "ERR" | "FATAL" | "CRITICAL" | "SEVERE" => return Level::Error,
            "WARN" | "WARNING" => return Level::Warn,
            "INFO" | "NOTICE" => return Level::Info,
            "DEBUG" | "TRACE" => return Level::Debug,
            _ => {}
        }
    }
    Level::Other
}

/// Normalise a line into a groupable message: drop a leading timestamp and
/// level token, replace IPs with `<ip>` and digit runs with `#`.
pub fn normalize_message(line: &str) -> String {
    let mut s = line.trim();
    // Strip common leading timestamps: "2026-12-31 10:00:00[.123][Z] ",
    // "2026-12-31T10:00:00 ", "[31/Dec/2026:10:00:00 +0530] ", "Dec 31 10:00:00 ".
    if let Some(rest) = strip_timestamp_prefix(s) {
        s = rest.trim_start();
    }
    // Strip a leading [LEVEL] / LEVEL: / LEVEL token.
    let stripped = s.trim_start_matches(['[', '(']);
    for word in ["ERROR", "WARN", "WARNING", "INFO", "DEBUG", "TRACE", "FATAL"] {
        if let Some(rest) = stripped
            .get(..word.len())
            .filter(|p| p.eq_ignore_ascii_case(word))
            .map(|_| &stripped[word.len()..])
        {
            s = rest.trim_start_matches([']', ')', ':', '-', ' ']);
            break;
        }
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // IPv4 -> <ip>
        if bytes[i].is_ascii_digit() {
            if !out.ends_with('.') {
                if let Some(len) = ipv4_len(&s[i..]) {
                    out.push_str("<ip>");
                    i += len;
                    continue;
                }
            }
            // digit run -> #
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push('#');
            continue;
        }
        // copy one UTF-8 char
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&s[i..(i + ch_len).min(s.len())]);
        i += ch_len;
    }
    let collapsed: Vec<&str> = out.split_whitespace().collect();
    let mut msg = collapsed.join(" ");
    if msg.chars().count() > 160 {
        msg = msg.chars().take(157).collect::<String>() + "...";
    }
    msg
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
    3
    } else {
        4
    }
}

fn strip_timestamp_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    // YYYY-MM-DD[ T]HH:MM:SS...
    if b.len() > 19
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && (b[10] == b' ' || b[10] == b'T')
        && b[13] == b':'
    {
        let mut i = 19;
        while i < b.len()
            && (b[i].is_ascii_digit() || matches!(b[i], b'.' | b',' | b'Z' | b'+' | b'-' | b':'))
        {
            i += 1;
        }
        return Some(&s[i..]);
    }
    // [31/Dec/2026:10:00:00 +0530]
    if s.starts_with('[') {
        if let Some(end) = s.find(']') {
            if s[1..end].contains('/') && s[1..end].contains(':') {
                return Some(&s[end + 1..]);
            }
        }
    }
    // Dec 31 10:00:00 / Dec  3 10:00:00
    if b.len() > 15 && b[3] == b' ' && b[9] == b':' {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        if MONTHS.contains(&&s[..3]) {
            return Some(&s[15..]);
        }
    }
    None
}

/// Length of a valid dotted-quad at the start of `s`, if any.
fn ipv4_len(s: &str) -> Option<usize> {
    let mut parts = 0;
    let mut i = 0;
    let b = s.as_bytes();
    while parts < 4 {
        let start = i;
        let mut val: u32 = 0;
        while i < b.len() && b[i].is_ascii_digit() && i - start < 3 {
            val = val * 10 + (b[i] - b'0') as u32;
            i += 1;
        }
        if i == start || val > 255 {
            return None;
        }
        parts += 1;
        if parts < 4 {
            if i >= b.len() || b[i] != b'.' {
                return None;
            }
            i += 1;
        }
    }
    // Not part of a longer number / version string.
    if i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        return None;
    }
    Some(i)
}

/// All IPv4 addresses appearing in the line.
pub fn extract_ips(line: &str) -> Vec<String> {
    let b = line.as_bytes();
    let mut ips = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.')) {
            if let Some(len) = ipv4_len(&line[i..]) {
                ips.push(line[i..i + len].to_string());
                i += len;
                continue;
            }
        }
        i += 1;
    }
    ips
}

/// Extract an HTTP-like status code, if present. Recognises
/// `status=200`, `status: 200`, `" 200 ` (access-log style) and ` 200 ` after a quote.
pub fn extract_status(line: &str) -> Option<u16> {
    let lower = line.to_ascii_lowercase();
    for key in ["status=", "status:", "status "] {
        if let Some(pos) = lower.find(key) {
            let rest = lower[pos + key.len()..].trim_start();
            if let Some(code) = parse_code(rest) {
                return Some(code);
            }
        }
    }
    // Access log: ... "GET /x HTTP/1.1" 200 1234
    if let Some(q) = line.rfind('"') {
        let rest = line[q + 1..].trim_start();
        if let Some(code) = parse_code(rest) {
            return Some(code);
        }
    }
    None
}

fn parse_code(s: &str) -> Option<u16> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() != 3 {
        return None;
    }
    let code: u16 = digits.parse().ok()?;
    (100..=599).contains(&code).then_some(code)
}

/// Hour bucket label for a line, if a timestamp is parseable.
/// `2026-12-31 10:23:45` -> `2026-12-31 10:00`;
/// `[31/Dec/2026:10:23:45 +0530]` -> `2026-12-31 10:00`;
/// `Dec 31 10:23:45` -> `Dec 31 10:00`.
pub fn time_bucket(line: &str) -> Option<String> {
    let s = line.trim_start();
    let b = s.as_bytes();
    // YYYY-MM-DD[ T]HH:
    if b.len() > 13
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && (b[10] == b' ' || b[10] == b'T')
        && b[11].is_ascii_digit()
        && b[12].is_ascii_digit()
        && b[13] == b':'
    {
        return Some(format!("{} {}:00", &s[..10], &s[11..13]));
    }
    // DD/Mon/YYYY:HH:  (optionally inside brackets, anywhere near the start)
    if let Some(pos) = find_clf_date(s) {
        let d = &s[pos..];
        let month = month_num(&d[3..6])?;
        return Some(format!(
            "{}-{:02}-{} {}:00",
            &d[7..11],
            month,
            &d[..2],
            &d[12..14]
        ));
    }
    // Mon DD HH:
    if b.len() > 9 && month_num(s.get(..3)?).is_some() && b[3] == b' ' && b[9] == b':' {
        return Some(format!("{} {}:00", s[..6].trim(), &s[7..9]));
    }
    None
}

fn find_clf_date(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    // search only the first 64 bytes — timestamps live at the start
    let limit = b.len().min(64);
    (0..limit.saturating_sub(14)).find(|&i| {
        b[i].is_ascii_digit()
            && b[i + 1].is_ascii_digit()
            && b[i + 2] == b'/'
            && b[i + 6] == b'/'
            && b[i + 11] == b':'
            && b[i + 14] == b':'
    })
}

fn month_num(m: &str) -> Option<u32> {
    Some(match m {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

// ---------------------------------------------------------------- drivers

/// Stream-analyse any buffered reader, line by line. Never holds the
/// whole input in memory (one reused line buffer).
pub fn analyze_reader<R: BufRead>(mut reader: R, config: &Config) -> io::Result<Stats> {
    let filter = config.filter.as_ref().map(|f| f.to_ascii_lowercase());
    let mut stats = Stats::default();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        stats.record(&line, filter.as_deref());
    }
    Ok(stats)
}

/// Analyse a file. Large files are split into newline-aligned chunks
/// processed in parallel; small files are streamed.
pub fn analyze_file<P: AsRef<Path>>(path: P, config: &Config) -> io::Result<Stats> {
    let path = path.as_ref();
    let len = std::fs::metadata(path)?.len();
    if len < config.parallel_threshold {
        let file = File::open(path)?;
        return analyze_reader(BufReader::with_capacity(64 * 1024, file), config);
    }
    let chunks = chunk_ranges(path, len, rayon::current_num_threads().max(1) * 4)?;
    let filter = config.filter.as_ref().map(|f| f.to_ascii_lowercase());
    let parts: io::Result<Vec<Stats>> = chunks
        .par_iter()
        .map(|&(start, end)| analyze_range(path, start, end, filter.as_deref()))
        .collect();
    let mut stats = Stats::default();
    for part in parts? {
        stats.merge(part);
    }
    Ok(stats)
}

fn analyze_range(
    path: &Path,
    start: u64,
    end: u64,
    filter: Option<&str>,
) -> io::Result<Stats> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let limited = file.take(end - start);
    let mut reader = BufReader::with_capacity(64 * 1024, limited);
    let mut stats = Stats::default();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        stats.record(&line, filter);
    }
    Ok(stats)
}

/// Split `[0, len)` into at most `n` ranges, each ending just after a `\n`
/// (except the last), so no line is ever split across chunks.
pub fn chunk_ranges(path: &Path, len: u64, n: usize) -> io::Result<Vec<(u64, u64)>> {
    if len == 0 || n <= 1 {
        return Ok(vec![(0, len)]);
    }
    let mut file = File::open(path)?;
    let approx = len / n as u64;
    let mut bounds = vec![0u64];
    let mut buf = [0u8; 8192];
    for i in 1..n as u64 {
        let mut pos = approx * i;
        if pos >= len {
            break;
        }
        file.seek(SeekFrom::Start(pos))?;
        // scan forward to just past the next newline
        'scan: loop {
            let read = file.read(&mut buf)?;
            if read == 0 {
                pos = len;
                break;
            }
            if let Some(off) = buf[..read].iter().position(|&c| c == b'\n') {
                pos += off as u64 + 1;
                break 'scan;
            }
            pos += read as u64;
            if pos >= len {
                pos = len;
                break;
            }
        }
        if pos > *bounds.last().unwrap() && pos < len {
            bounds.push(pos);
        }
    }
    bounds.push(len);
    Ok(bounds.windows(2).map(|w| (w[0], w[1])).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(detect_level("2026-01-01 ERROR boom"), Level::Error);
        assert_eq!(detect_level("[WARNING] careful"), Level::Warn);
        assert_eq!(detect_level("INFO ok"), Level::Info);
        assert_eq!(detect_level("DEBUG x"), Level::Debug);
        assert_eq!(detect_level("plain line"), Level::Other);
        // first token wins; "error" inside a word does not count
        assert_eq!(detect_level("INFO recovered from error"), Level::Info);
        assert_eq!(detect_level("terror in the night"), Level::Other);
    }

    #[test]
    fn normalize_groups_variants() {
        let a = normalize_message("2026-12-31 10:00:00 ERROR user 42 from 10.0.0.1 failed");
        let b = normalize_message("2026-12-31 11:00:00 ERROR user 99 from 192.168.1.5 failed");
        assert_eq!(a, b);
        assert_eq!(a, "user # from <ip> failed");
    }

    #[test]
    fn ips_and_status() {
        assert_eq!(
            extract_ips("hit from 10.0.0.1 and 999.1.1.1 and 1.2.3.4.5"),
            vec!["10.0.0.1".to_string()]
        );
        assert_eq!(
            extract_status(r#"10.0.0.1 - - [31/Dec/2026:10:00:00 +0530] "GET / HTTP/1.1" 404 12"#),
            Some(404)
        );
        assert_eq!(extract_status("INFO done status=503"), Some(503));
        assert_eq!(extract_status("INFO nothing here"), None);
    }

    #[test]
    fn buckets() {
        assert_eq!(
            time_bucket("2026-12-31T10:23:45Z INFO x").as_deref(),
            Some("2026-12-31 10:00")
        );
        assert_eq!(
            time_bucket(r#"1.2.3.4 - - [31/Dec/2026:10:23:45 +0530] "GET /" 200 1"#).as_deref(),
            Some("2026-12-31 10:00")
        );
        assert_eq!(time_bucket("Dec 31 10:23:45 host app: hi").as_deref(), Some("Dec 31 10:00"));
        assert_eq!(time_bucket("no time here"), None);
    }

    #[test]
    fn reader_counts_and_filter() {
        let log = "2026-12-31 10:00:00 INFO start\n\
                   2026-12-31 10:05:00 ERROR boom\n\
                   2026-12-31 11:05:00 ERROR boom\n\
                   2026-12-31 11:06:00 WARN slow\n";
        let s = analyze_reader(log.as_bytes(), &Config::default()).unwrap();
        assert_eq!(s.total_lines, 4);
        assert_eq!((s.error, s.warn, s.info), (2, 1, 1));
        assert!((s.error_rate() - 0.5).abs() < 1e-9);
        assert_eq!(s.top_errors(1), vec![("boom".to_string(), 2)]);
        assert_eq!(s.histogram.get("2026-12-31 11:00"), Some(&2));

        let cfg = Config {
            filter: Some("BOOM".into()),
            ..Default::default()
        };
        let s = analyze_reader(log.as_bytes(), &cfg).unwrap();
        assert_eq!((s.scanned_lines, s.total_lines, s.error), (4, 2, 2));
    }

    #[test]
    fn json_is_well_formed_enough() {
        let mut s = Stats::default();
        s.record("2026-12-31 10:00:00 ERROR \"quoted\" \\ path\n", None);
        let j = s.to_json(5);
        assert!(j.contains("\"ERROR\": 1"), "{j}");
        assert!(j.contains("\\\"quoted\\\""), "{j}");
        assert!(j.trim_end().ends_with('}'));
    }

    #[test]
    fn merge_adds() {
        let mut a = Stats::default();
        a.record("INFO one\n", None);
        let mut b = Stats::default();
        b.record("ERROR two\n", None);
        a.merge(b);
        assert_eq!((a.total_lines, a.info, a.error), (2, 1, 1));
    }
}
