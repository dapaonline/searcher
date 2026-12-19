//! 命令行端到端测试。

use std::fs;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn tree(spec: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for item in spec {
        let p = dir.path().join(item.trim_end_matches('/'));
        if item.ends_with('/') {
            fs::create_dir_all(&p).unwrap();
        } else {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"").unwrap();
        }
    }
    dir
}

fn searcher(dir: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("searcher").unwrap();
    cmd.current_dir(dir.path());
    cmd
}

/// 按行拆分、统一分隔符并排序（并行遍历的输出顺序不固定）。
fn lines(out: &[u8]) -> Vec<String> {
    let mut v: Vec<String> = String::from_utf8_lossy(out).lines().map(|l| l.replace('\\', "/")).collect();
    v.sort();
    v
}

#[test]
fn prints_relative_paths_for_current_directory() {
    let d = tree(&["report.pdf", "docs/report-2026.docx", "notes.txt"]);
    let out = searcher(&d).arg("report").assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["docs/report-2026.docx", "report.pdf"]);
}

#[test]
fn keeps_the_given_relative_root_as_prefix() {
    let d = tree(&["docs/a.txt", "other/a.txt"]);
    let out = searcher(&d).args(["a.txt", "docs"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["docs/a.txt"]);
}

#[test]
fn exit_code_is_1_when_nothing_found() {
    let d = tree(&["a.txt"]);
    searcher(&d).arg("zzz").assert().code(1).stdout("");
}

#[test]
fn exit_code_is_2_on_bad_regex_or_missing_dir() {
    let d = tree(&["a.txt"]);
    searcher(&d).args(["-r", "("]).assert().code(2).stderr(predicate::str::contains("正则表达式"));
    searcher(&d).args(["a", "missing-dir"]).assert().code(2).stderr(predicate::str::contains("不存在"));
    searcher(&d).args(["--size", "10x"]).assert().code(2).stderr(predicate::str::contains("大小"));
}

#[test]
fn type_ext_and_glob_options() {
    let d = tree(&["logs/", "app.log", "app.log.1", "x.PDF"]);
    let out = searcher(&d).args(["-t", "d", "log"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["logs"]);
    let out = searcher(&d).args(["-g", "*.log"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["app.log"]);
    let out = searcher(&d).args(["-e", "pdf"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["x.PDF"]);
}

#[test]
fn size_accepts_leading_minus() {
    let d = tree(&[]);
    fs::write(d.path().join("small"), vec![0u8; 10]).unwrap();
    fs::write(d.path().join("big"), vec![0u8; 4096]).unwrap();
    let out = searcher(&d).args(["--size", "-1k"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["small"]);
    let out = searcher(&d).args(["--size", "+1k"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["big"]);
}

#[test]
fn json_output() {
    let d = tree(&["dir/"]);
    fs::write(d.path().join("f.txt"), b"hello").unwrap();
    let out = searcher(&d).args(["--json", "f.txt"]).assert().success().get_output().stdout.clone();
    let v: serde_json::Value = serde_json::from_slice(out.trim_ascii()).unwrap();
    assert_eq!(v["path"], "f.txt");
    assert_eq!(v["type"], "file");
    assert_eq!(v["size"], 5);
    assert!(v["modified"].as_str().unwrap().starts_with("20"));
}

#[test]
fn print0_and_absolute_paths() {
    let d = tree(&["a.txt", "b.txt"]);
    let out = searcher(&d).args(["-0", "-A", ".txt"]).assert().success().get_output().stdout.clone();
    let parts: Vec<&[u8]> = out.split(|b| *b == 0).filter(|p| !p.is_empty()).collect();
    assert_eq!(parts.len(), 2);
    for p in parts {
        assert!(std::path::Path::new(&*String::from_utf8_lossy(p)).is_absolute());
    }
}

#[test]
fn stats_go_to_stderr() {
    let d = tree(&["a.txt"]);
    searcher(&d).args(["--stats", "a"]).assert().success().stderr(predicate::str::contains("找到 1 项"));
}

#[test]
fn pinyin_is_opt_in() {
    let d = tree(&["年度报告.docx", "会议纪要.md", "bg.txt"]);
    let out = searcher(&d).arg("bg").assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["bg.txt"]);
    let out = searcher(&d).args(["--pinyin", "bg"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["bg.txt", "年度报告.docx"]);
    let out = searcher(&d).args(["--pinyin", "hyjy"]).assert().success().get_output().stdout.clone();
    assert_eq!(lines(&out), ["会议纪要.md"]);
}
