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
