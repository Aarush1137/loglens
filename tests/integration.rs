use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

use loglens::{analyze_file, Config};

fn temp_log(name: &str, content: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("loglens-test-{}-{name}", std::process::id()));
    std::fs::File::create(&p)
        .unwrap()
        .write_all(content.as_bytes())
        .unwrap();
    p
}

fn sample() -> String {
    let mut s = String::new();
    for i in 0..100 {
        s.push_str(&format!(
            "2026-12-31 {:02}:{:02}:00 INFO request ok from 10.0.0.{} status=200\n",
            i % 24,
            i % 60,
            i % 5
        ));
    }
    for i in 0..10 {
        s.push_str(&format!(
            "2026-12-31 10:{:02}:00 ERROR db timeout after {} ms\n",
            i,
            1000 + i
        ));
    }
    s.push_str("2026-12-31 10:30:00 WARN slow query\n");
    s.push_str("2026-12-31 10:31:00 DEBUG cache miss\n");
    s
}

#[test]
fn analyzes_file_end_to_end() {
    let path = temp_log("basic.log", &sample());
    let stats = analyze_file(&path, &Config::default()).unwrap();
    assert_eq!(stats.total_lines, 112);
    assert_eq!((stats.info, stats.error, stats.warn, stats.debug), (100, 10, 1, 1));
    assert_eq!(stats.top_errors(1)[0], ("db timeout after # ms".to_string(), 10));
    assert_eq!(stats.top_status(1)[0], (200, 100));
    assert!(!stats.top_ips(5).is_empty());
    assert!(stats.histogram.contains_key("2026-12-31 10:00"));
    std::fs::remove_file(path).ok();
}

#[test]
fn parallel_path_matches_streaming() {
    // Force the parallel chunk path with a tiny threshold on a bigger file.
    let big = sample().repeat(200);
    let path = temp_log("big.log", &big);
    let streaming = analyze_file(&path, &Config::default()).unwrap();
    let parallel = analyze_file(
        &path,
        &Config {
            parallel_threshold: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(streaming.total_lines, parallel.total_lines);
    assert_eq!(streaming.error, parallel.error);
    assert_eq!(streaming.histogram, parallel.histogram);
    assert_eq!(streaming.top_messages(5), parallel.top_messages(5));
    std::fs::remove_file(path).ok();
}

#[test]
fn cli_text_json_and_filter() {
    let path = temp_log("cli.log", &sample());
    let bin = env!("CARGO_BIN_EXE_loglens");

    let out = Command::new(bin).arg(&path).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Error rate:"), "{text}");
    assert!(text.contains("ERROR"), "{text}");

    let out = Command::new(bin).arg(&path).arg("--json").output().unwrap();
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"total_lines\": 112"), "{json}");
    assert!(json.contains("\"ERROR\": 10"), "{json}");

    let out = Command::new(bin)
        .arg(&path)
        .args(["--filter", "timeout", "--json"])
        .output()
        .unwrap();
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"total_lines\": 10"), "{json}");
    assert!(json.contains("\"scanned_lines\": 112"), "{json}");

    let out = Command::new(bin).arg("--help").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout).unwrap().contains("--tui"));

    let out = Command::new(bin).arg("/nonexistent/nope.log").output().unwrap();
    assert!(!out.status.success());

    std::fs::remove_file(path).ok();
}

#[test]
fn gui_flag_parsing_is_headless_safe() {
    // These paths must fail/help before any window is opened, so they are
    // safe to run without a display.
    let bin = env!("CARGO_BIN_EXE_loglens");

    let out = Command::new(bin).arg("--help").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout).unwrap().contains("--gui"));

    for args in [
        vec!["--gui", "--tui", "app.log"],
        vec!["--gui", "--json", "app.log"],
        vec!["--gui", "-"],
    ] {
        let out = Command::new(bin).args(&args).output().unwrap();
        assert!(!out.status.success(), "{args:?} should be rejected");
        assert!(
            String::from_utf8(out.stderr).unwrap().contains("--gui"),
            "{args:?}"
        );
    }
}
