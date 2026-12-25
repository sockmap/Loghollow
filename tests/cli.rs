use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loghollow"))
        .arg("--cache-dir")
        .arg(dir.join("cache"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn sample() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let log = "2026-01-01 00:00:00 INFO user 1 joined\n\
               2026-01-01 00:00:05 ERROR load failed id=7\n\tat cart.rs\n\
               2026-01-01 01:00:00 INFO user 22 joined \u{1b}[2J\u{202e}\n";
    fs::write(dir.path().join("a.log"), log).unwrap();
    dir
}

#[test]
fn table_json_and_count() {
    let dir = sample();
    let shown = text(&run(dir.path(), &["search", "level:error", "a.log"]));
    assert!(
        shown.starts_with("2       2026-01-01T00:00:05.000Z error load failed id=7\n"),
        "{shown}"
    );
    assert!(shown.contains("| "));
    let output = run(dir.path(), &["search", "id:7", "a.log", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["fields"]["id"], "7");
    assert_eq!(value["line"], 2);
    assert_eq!(value["raw"], "2026-01-01 00:00:05 ERROR load failed id=7\n\tat cart.rs");
    assert_eq!(text(&run(dir.path(), &["search", "joined", "a.log", "--count"])), "2\n");
    assert_eq!(text(&run(dir.path(), &["search", "joined", "a.log", "--count", "--scan"])), "2\n");
    let last = text(&run(dir.path(), &["search", "", "a.log", "a.log", "--tail", "-n", "4"]));
    assert_eq!(last.lines().filter(|line| !line.contains(" | ")).count(), 4);
}

#[test]
fn control_characters_never_reach_the_output() {
    let dir = sample();
    for extra in [&[][..], &["--json"]] {
        let shown = text(&run(dir.path(), &[&["search", "22", "a.log"], extra].concat()));
        assert!(shown.contains("202e"));
        assert!(!shown.chars().any(|c| (c.is_control() && c != '\n') || c == '\u{202e}'));
    }
}

#[test]
fn exit_codes_and_error_positions() {
    let dir = sample();
    assert_eq!(run(dir.path(), &["search", "absent", "a.log"]).status.code(), Some(1));
    assert_eq!(run(dir.path(), &["search", "x", "missing.log"]).status.code(), Some(2));
    let output = run(dir.path(), &["search", "user level:loud", "a.log"]);
    assert_eq!(output.status.code(), Some(2));
    let shown = String::from_utf8(output.stderr).unwrap();
    assert!(shown.contains("  user level:loud\n             ^^^^"), "{shown}");
}

#[test]
fn stats_histogram_and_patterns() {
    let dir = sample();
    let output = run(dir.path(), &["stats", "a.log", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!((&value["entries"], &value["lines"]), (&3.into(), &4.into()));
    assert_eq!(value["levels"]["error"], 1);
    let output = run(dir.path(), &["histogram", "", "a.log", "--json"]);
    let counts: u64 = text(&output)
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["count"].as_u64().unwrap()
        })
        .sum();
    assert_eq!(counts, 3);
    let shown = text(&run(dir.path(), &["patterns", "time<2026-01-01T00:30", "a.log"]));
    assert!(shown.contains("1  info   user <*> joined"), "{shown}");
}

#[test]
fn follow_prints_new_entries_and_survives_truncation() {
    let dir = sample();
    let path = dir.path().join("a.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_loghollow"))
        .args(["follow", "keep", "--from-start"])
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "2026-01-01 02:00:00 INFO keep one\n2026-01-01 02:00:01 INFO drop").unwrap();
    let first = lines.next().unwrap().unwrap();
    fs::write(&path, "2026-01-02 00:00:00 WARN keep two\n").unwrap();
    let second = lines.next().unwrap().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(first.ends_with("info  keep one"), "{first}");
    assert!(second.ends_with("warn  keep two"), "{second}");
}
