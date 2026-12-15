//! The binary, run as a separate process: `--help`, `--version`,
//! `--trace-report` and `--trace-export` work without reading or creating the
//! settings file.

use std::fs;
use std::process::Command;

fn temporary_directory(label: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nam-tui-cli-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&path).expect("create temporary directory");
    path
}

#[test]
fn help_and_version_do_not_read_settings() {
    let root = temporary_directory("settings");
    fs::create_dir_all(root.join("nam-tui")).expect("create config directory");
    fs::write(root.join("nam-tui/settings.json"), b"{ not valid json").expect("write settings");

    for argument in ["--help", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
            .arg(argument)
            .env("XDG_CONFIG_HOME", &root)
            .output()
            .expect("run nam-tui");
        assert!(
            output.status.success(),
            "{argument} exited with {:?}",
            output.status
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("nam-tui"),
            "{argument} printed nothing useful"
        );
        if argument == "--help" {
            assert!(stdout.contains("USAGE: nam-tui"), "{argument}: {stdout}");
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("Settings ignored"),
            "{argument} read the settings file: {stderr}"
        );
        assert!(stderr.is_empty(), "{argument} wrote to stderr: {stderr}");
    }

    for argument in ["--help=1", "-h=x", "--version=1", "-V=x"] {
        let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
            .arg(argument)
            .env("XDG_CONFIG_HOME", &root)
            .output()
            .expect("run nam-tui");
        assert!(
            !output.status.success(),
            "{argument} was accepted: {:?}",
            output.status
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("unknown option"),
            "{argument} did not fail as an unknown option: {stderr}"
        );
        assert!(
            !stderr.contains("Settings ignored"),
            "{argument} read the settings file: {stderr}"
        );
    }

    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn trace_report_prints_the_summary_on_stdout() {
    let root = temporary_directory("trace-report");
    let trace = root.join("trace.tsv");
    fs::write(
        &trace,
        concat!(
            "# nam-tui trace\n",
            "# schema=1\n",
            "# clock=CLOCK_MONOTONIC\n",
            "# rate=48000\n",
            "# period=128\n",
            "# pid=4242\n",
            "# tid=12345\n",
            "# stop=end\n",
            "block\tstage\tt_ns\tdt_ns\tframes\n",
            "1\twait\t1000000\t0\t128\n",
            "1\tread\t1010000\t10000\t-\n",
            "1\tend\t1020000\t10000\t-\n",
        ),
    )
    .expect("write trace");
    let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--trace-report")
        .arg(&trace)
        .env("XDG_CONFIG_HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(output.status.success(), "{:?}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with("nam-tui trace: 1 blocks,"),
        "unexpected summary: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.is_empty(),
        "--trace-report wrote to stderr: {stderr}"
    );
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--trace-report created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn trace_export_on_a_missing_file_fails_without_creating_settings() {
    let root = temporary_directory("trace-export");
    let missing = root.join("missing.tsv");
    let settings = root.join("nam-tui/settings.json");
    let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--trace-export")
        .arg(&missing)
        .env("XDG_CONFIG_HOME", &root)
        .output()
        .expect("run nam-tui");
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    assert!(
        !settings.exists(),
        "--trace-export created {}",
        settings.display()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing.tsv"),
        "the error does not name the file: {stderr}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}
