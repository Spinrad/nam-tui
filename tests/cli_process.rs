//! The binary, run as a separate process: `--help`, `--version`,
//! `--trace-report` and `--trace-export` work without reading or creating the
//! settings file.

use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nam_tui::wav;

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

fn fixture_model(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name)
}

fn render_command(
    root: &std::path::Path,
    input: &std::path::Path,
    output: &std::path::Path,
    extra: &[&str],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nam-tui"));
    command.arg("--render-wav").arg(input).arg(output);
    for argument in extra {
        command.arg(argument);
    }
    command
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_DATA_HOME", root)
        .env("HOME", root)
        .output()
        .expect("run nam-tui")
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
fn options_that_take_no_value_refuse_an_inline_value() {
    let root = temporary_directory("no-value");
    for (argument, option) in [
        ("--raw-model-gains=no", "--raw-model-gains"),
        ("--no-rt=yes", "--no-rt"),
        ("--check=1", "--check"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
            .arg(argument)
            .env("XDG_CONFIG_HOME", &root)
            .env("HOME", &root)
            .output()
            .expect("run nam-tui");
        assert_eq!(output.status.code(), Some(1), "{argument}");
        assert!(output.stdout.is_empty(), "{argument}: unexpected stdout");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("Invalid option: {option} takes no value\n"),
            "{argument}"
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
fn headless_on_a_missing_device_reports_the_engine_error_without_saving_settings() {
    let root = temporary_directory("headless-missing-device");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--headless")
        .arg("--duration")
        .arg("5")
        .arg("--device")
        .arg("hw:CARD=__nam_tui_missing__,DEV=0")
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_DATA_HOME", &root)
        .output()
        .expect("run nam-tui");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("headless: "),
        "no headless summary: {stderr}"
    );
    assert!(
        stderr.contains("Audio engine error:"),
        "no engine error: {stderr}"
    );
    assert!(
        !stderr.contains("Ctrl-C to stop"),
        "the session announced a start it never reached: {stderr}"
    );
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--headless created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn find_settings_on_a_missing_device_prints_its_head_and_saves_nothing() {
    let root = temporary_directory("find-settings-missing-device");
    let mut child = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--find-settings")
        .arg("--device")
        .arg("hw:CARD=__nam_tui_missing__,DEV=0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_DATA_HOME", &root)
        .spawn()
        .expect("run nam-tui");
    let started = Instant::now();
    loop {
        if child.try_wait().expect("wait for nam-tui").is_some() {
            break;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("nam-tui did not exit");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let run = child.wait_with_output().expect("collect nam-tui output");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout
            .starts_with("find-settings: hw:CARD=__nam_tui_missing__,DEV=0, model none, IR none\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "This takes 5 to 15 minutes, twice as long with an IR. The card plays silence. Keep the machine idle: other programs cause xruns. Ctrl-C stops without saving.\n"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("Save period"), "{stdout}");
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--find-settings created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn find_settings_reports_a_session_that_did_not_start() {
    let root = temporary_directory("find-settings-no-session");
    let mut child = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--find-settings")
        .arg("--device")
        .arg("hw:CARD=__nam_tui_missing__,DEV=0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_DATA_HOME", &root)
        .spawn()
        .expect("run nam-tui");
    let started = Instant::now();
    loop {
        if child.try_wait().expect("wait for nam-tui").is_some() {
            break;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("nam-tui did not exit");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let run = child.wait_with_output().expect("collect nam-tui output");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("find-settings: the session did not start: "),
        "{stderr}"
    );
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--find-settings created a settings file"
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

#[test]
fn render_wav_runs_without_settings_or_audio_device() {
    let root = temporary_directory("render-wav");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    let samples: Vec<f32> = std::iter::repeat_n(0.25, 2048).collect();
    wav::write_float32_mono(&input, &samples, 48_000).expect("write input");

    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .env("ALSA_CONFIG_PATH", root.join("missing-alsa.conf"))
        .output()
        .expect("run nam-tui");
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    let expected = format!(
        "render: 2048 frames (0.04 s), period 128, input channel 0\n\
         model: {}\n\
         cabinet: off\n\
         model gains: input +0.0 dB, output +0.0 dB\n\
         latency: 0 frames, not compensated (the model's own delay is not counted)\n\
         output: {}, peak -12.0 dBFS, 0 clipped samples\n",
        model.display(),
        output.display()
    );
    assert_eq!(stdout, expected);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(output.is_file(), "the output WAV was not written");
    let rendered = wav::read_wav(&output, 0).expect("read the output WAV");
    assert_eq!(rendered.sample_rate, 48_000);
    assert_eq!(rendered.channels, 1);
    assert_eq!(rendered.samples.len(), samples.len());
    assert!(rendered.samples.iter().all(|sample| sample.is_finite()));
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--render-wav created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_refuses_a_44100_hz_input_with_code_one() {
    let root = temporary_directory("render-wav-rate");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 44_100).expect("write input");

    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    assert!(run.stdout.is_empty(), "unexpected stdout");
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        format!(
            "{}: is 44100 Hz; nam-tui runs at 48000 Hz and does not resample\n",
            input.display()
        )
    );
    assert!(!output.exists(), "a partial output WAV was left behind");
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--render-wav created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_warns_when_raw_model_gains_are_left_out() {
    let root = temporary_directory("render-wav-raw");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/metadata_control.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .arg("--raw-model-gains")
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(run.status.success(), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "warning: the model's input calibration and output normalisation are left out (--raw-model-gains)\n"
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("\nmodel gains: left out (--raw-model-gains)\n"),
        "{stdout}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_warns_when_the_saved_adaptive_compute_was_on() {
    let root = temporary_directory("render-wav-adaptive");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config directory");
    let settings_path = config_dir.join("settings.json");
    let settings_bytes = b"{\"adaptive\":true}";
    fs::write(&settings_path, settings_bytes).expect("write settings");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(run.status.success(), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "warning: adaptive compute is off for --render-wav: it depends on timing\n"
    );
    assert_eq!(
        fs::read(&settings_path).expect("read settings"),
        settings_bytes,
        "--render-wav changed settings.json"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_warns_when_the_saved_bypass_is_on() {
    let root = temporary_directory("render-wav-bypass");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config directory");
    let settings_path = config_dir.join("settings.json");
    let settings_bytes = b"{\"bypass\":true}";
    fs::write(&settings_path, settings_bytes).expect("write settings");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(run.status.success(), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "warning: bypass is on in the settings or the preset: the model and the cabinet are not heard\n"
    );
    assert_eq!(
        fs::read(&settings_path).expect("read settings"),
        settings_bytes,
        "--render-wav changed settings.json"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_gain_switches_off_match_raw_model_gains_bit_for_bit() {
    let root = temporary_directory("render-wav-gain-switches");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config directory");
    fs::write(
        config_dir.join("settings.json"),
        b"{\"calibrate_input\":false,\"normalise_output\":false}",
    )
    .expect("write settings");
    let input = root.join("input.wav");
    let switched_output = root.join("switched.wav");
    let raw_output = root.join("raw.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/metadata_control.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");

    let switched = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&switched_output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui with switches off");
    assert!(
        switched.status.success(),
        "{:?}, stderr {}",
        switched.status,
        String::from_utf8_lossy(&switched.stderr)
    );
    let switched_stdout = String::from_utf8_lossy(&switched.stdout);
    assert!(
        switched_stdout.contains("\nmodel gains: input off, output off\n"),
        "{switched_stdout}"
    );

    let raw_root = temporary_directory("render-wav-gain-switches-raw");
    let raw = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&raw_output)
        .arg("--model")
        .arg(&model)
        .arg("--raw-model-gains")
        .env("XDG_CONFIG_HOME", &raw_root)
        .env("HOME", &raw_root)
        .output()
        .expect("run nam-tui raw");
    assert!(
        raw.status.success(),
        "{:?}, stderr {}",
        raw.status,
        String::from_utf8_lossy(&raw.stderr)
    );
    assert_eq!(
        fs::read(&switched_output).expect("switched output"),
        fs::read(&raw_output).expect("raw output"),
        "both switches off must match --raw-model-gains bit for bit"
    );
    fs::remove_dir_all(&root).expect("remove temporary directory");
    fs::remove_dir_all(&raw_root).expect("remove temporary directory");
}

#[test]
fn render_wav_one_gain_switch_off_prints_the_other_gain() {
    for (settings_bytes, expected_line) in [
        (
            &b"{\"calibrate_input\":false}"[..],
            "model gains: input off, output +0.5 dB\n",
        ),
        (
            &b"{\"normalise_output\":false}"[..],
            "model gains: input +0.0 dB, output off\n",
        ),
    ] {
        let root = temporary_directory("render-wav-one-gain");
        let config_dir = root.join("nam-tui");
        fs::create_dir_all(&config_dir).expect("config directory");
        fs::write(config_dir.join("settings.json"), settings_bytes).expect("write settings");
        let input = root.join("input.wav");
        let output = root.join("output.wav");
        let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models/metadata_control.nam");
        wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
        let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
            .arg("--render-wav")
            .arg(&input)
            .arg(&output)
            .arg("--model")
            .arg(&model)
            .env("XDG_CONFIG_HOME", &root)
            .env("HOME", &root)
            .output()
            .expect("run nam-tui");
        assert!(
            run.status.success(),
            "{:?}, stderr {}",
            run.status,
            String::from_utf8_lossy(&run.stderr)
        );
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            stdout.contains(&format!("\n{expected_line}")),
            "{settings_bytes:?}: {stdout}"
        );
        fs::remove_dir_all(&root).expect("remove temporary directory");
    }
}

#[test]
fn render_wav_interface_level_changes_the_input_gain_and_raw_ignores_it() {
    let root = temporary_directory("render-wav-interface");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config directory");
    let input = root.join("input.wav");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let model = fixture_model("wavenet_small.nam");
    let model_text = model.to_string_lossy().into_owned();
    let at_12 = root.join("at12.wav");
    let at_18 = root.join("at18.wav");
    let raw_12 = root.join("raw12.wav");
    let raw_18 = root.join("raw18.wav");

    let run = |output: &std::path::Path, extra: &[&str]| {
        let mut args = vec!["--model", model_text.as_str()];
        args.extend_from_slice(extra);
        let result = render_command(&root, &input, output, &args);
        assert!(
            result.status.success(),
            "{:?}, stderr {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8_lossy(&result.stdout).into_owned()
    };

    let stdout_12 = run(&at_12, &[]);
    assert!(
        stdout_12.contains("model gains: input -6.3 dB"),
        "{stdout_12}"
    );
    let stdout_18 = run(&at_18, &["--interface-dbu", "18"]);
    assert!(
        stdout_18.contains("model gains: input -0.3 dB"),
        "{stdout_18}"
    );
    assert_ne!(
        fs::read(&at_12).expect("12 dBu render"),
        fs::read(&at_18).expect("18 dBu render"),
        "--interface-dbu 18 must change the model input gain"
    );

    let raw_stdout_12 = run(&raw_12, &["--raw-model-gains"]);
    let raw_stdout_18 = run(&raw_18, &["--interface-dbu", "18", "--raw-model-gains"]);
    assert!(
        raw_stdout_12.contains("model gains: left out (--raw-model-gains)"),
        "{raw_stdout_12}"
    );
    assert!(
        raw_stdout_18.contains("model gains: left out (--raw-model-gains)"),
        "{raw_stdout_18}"
    );
    assert_eq!(
        fs::read(&raw_12).expect("raw 12 dBu render"),
        fs::read(&raw_18).expect("raw 18 dBu render"),
        "--raw-model-gains must leave the interface level with no effect"
    );
    fs::remove_dir_all(&root).expect("remove temporary directory");
}

#[test]
fn render_wav_warns_about_clipped_output_samples() {
    let root = temporary_directory("render-wav-clip");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config directory");
    let settings_path = config_dir.join("settings.json");
    let settings_bytes = b"{\"input_db\":20.0}";
    fs::write(&settings_path, settings_bytes).expect("write settings");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.5f32; 128], 48_000).expect("write input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(run.status.success(), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "warning: 128 output samples were clipped to ±1.0, as the live output would be\n"
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains(", peak 0.0 dBFS, 128 clipped samples\n"),
        "{stdout}"
    );
    assert_eq!(
        fs::read(&settings_path).expect("read settings"),
        settings_bytes,
        "--render-wav changed settings.json"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_refuses_to_overwrite_its_input() {
    let root = temporary_directory("render-wav-same");
    let input = root.join("input.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let before = fs::read(&input).expect("read input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&input)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "--render-wav: the output must not be the input file\n"
    );
    assert_eq!(fs::read(&input).expect("read input"), before);
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--render-wav created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_reports_a_silent_peak_as_minus_infinity() {
    let root = temporary_directory("render-wav-silence");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.0f32; 128], 48_000).expect("write input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(run.status.success(), "{:?}", run.status);
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains(&format!(
            "output: {}, peak -inf dBFS, 0 clipped samples\n",
            output.display()
        )),
        "{stdout}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_uses_a_named_preset_and_reports_its_ir() {
    let root = temporary_directory("render-wav-preset");
    let preset_dir = root.join("nam-tui/presets");
    fs::create_dir_all(&preset_dir).expect("preset directory");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let ir = root.join("ir.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    wav::write_float32_mono(&ir, &[1.0f32], 48_000).expect("write ir");
    fs::write(
        preset_dir.join("clean.json"),
        format!(
            "{{\"model\":\"{}\",\"period\":64,\"cab_enabled\":true,\"ir\":\"{}\"}}",
            model.display(),
            ir.display()
        ),
    )
    .expect("write preset");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--preset")
        .arg("clean")
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("render: 128 frames (0.00 s), period 64, input channel 0\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("model: {}\n", model.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("cabinet: {}\n", ir.display())),
        "{stdout}"
    );
    assert!(output.is_file(), "the output WAV was not written");
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_names_a_missing_preset() {
    let root = temporary_directory("render-wav-preset-missing");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models/linear.nam");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--model")
        .arg(&model)
        .arg("--preset")
        .arg("missing")
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "Preset not found: missing\n"
    );
    assert!(!output.exists(), "a partial output WAV was left behind");
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_refuses_another_mode_by_name() {
    let root = temporary_directory("render-wav-mode");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&output)
        .arg("--check")
        .env("XDG_CONFIG_HOME", &root)
        .env("HOME", &root)
        .output()
        .expect("run nam-tui");
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "--check has no effect with --render-wav\n"
    );
    assert!(!input.exists() && !output.exists());
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_a_preset_without_model_uses_the_saved_model() {
    let root = temporary_directory("render-wav-preset-saved-model");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = root.join("saved.nam");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(config_dir.join("presets")).expect("config dirs");
    fs::write(
        config_dir.join("settings.json"),
        format!("{{\"model\":\"{}\"}}", model.display()),
    )
    .expect("write settings");
    fs::write(
        config_dir.join("presets/clean.json"),
        b"{\"input_db\":-3.0}",
    )
    .expect("write preset");
    let run = render_command(&root, &input, &output, &["--preset", "clean"]);
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains(&format!("model: {}\n", model.display())),
        "{stdout}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_a_preset_with_a_missing_model_uses_the_saved_model() {
    let root = temporary_directory("render-wav-preset-missing-model");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = root.join("saved.nam");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(config_dir.join("presets")).expect("config dirs");
    fs::write(
        config_dir.join("settings.json"),
        format!("{{\"model\":\"{}\"}}", model.display()),
    )
    .expect("write settings");
    fs::write(
        config_dir.join("presets/clean.json"),
        format!("{{\"model\":\"{}\"}}", root.join("missing.nam").display()),
    )
    .expect("write preset");
    let run = render_command(&root, &input, &output, &["--preset", "clean"]);
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains(&format!("model: {}\n", model.display())),
        "{stdout}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_preset_without_ir_reports_the_cabinet_off() {
    let root = temporary_directory("render-wav-preset-no-ir");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = root.join("saved.nam");
    let ir = root.join("first.wav");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    wav::write_float32_mono(&ir, &[1.0], 48_000).expect("write ir");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(config_dir.join("presets")).expect("config dirs");
    fs::write(
        config_dir.join("settings.json"),
        format!(
            "{{\"model\":\"{}\",\"ir\":\"{}\",\"cab_enabled\":true}}",
            model.display(),
            ir.display()
        ),
    )
    .expect("write settings");
    fs::write(
        config_dir.join("presets/clean.json"),
        format!("{{\"model\":\"{}\",\"cab_enabled\":true}}", model.display()),
    )
    .expect("write preset");
    let run = render_command(&root, &input, &output, &["--preset", "clean"]);
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("cabinet: off\n"), "{stdout}");
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_without_preset_uses_the_saved_ir() {
    let root = temporary_directory("render-wav-saved-ir");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = root.join("saved.nam");
    let ir = root.join("first.wav");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    wav::write_float32_mono(&ir, &[1.0], 48_000).expect("write ir");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config dir");
    fs::write(
        config_dir.join("settings.json"),
        format!(
            "{{\"model\":\"{}\",\"ir\":\"{}\",\"cab_enabled\":true}}",
            model.display(),
            ir.display()
        ),
    )
    .expect("write settings");
    let run = render_command(&root, &input, &output, &[]);
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains(&format!("cabinet: {}\n", ir.display())),
        "{stdout}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_ir_flag_wins_over_preset_and_saved_irs() {
    let root = temporary_directory("render-wav-command-ir");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = root.join("saved.nam");
    let first = root.join("first.wav");
    let second = root.join("second.wav");
    let third = root.join("third.wav");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    for ir in [&first, &second, &third] {
        wav::write_float32_mono(ir, &[1.0], 48_000).expect("write ir");
    }
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(config_dir.join("presets")).expect("config dirs");
    fs::write(
        config_dir.join("settings.json"),
        format!(
            "{{\"model\":\"{}\",\"ir\":\"{}\",\"cab_enabled\":true}}",
            model.display(),
            first.display()
        ),
    )
    .expect("write settings");
    fs::write(
        config_dir.join("presets/clean.json"),
        format!(
            "{{\"model\":\"{}\",\"ir\":\"{}\",\"cab_enabled\":true}}",
            model.display(),
            second.display()
        ),
    )
    .expect("write preset");
    let third_text = third.to_string_lossy().into_owned();
    let run = render_command(
        &root,
        &input,
        &output,
        &["--preset", "clean", "--ir", &third_text],
    );
    assert!(
        run.status.success(),
        "status {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains(&format!("cabinet: {}\n", third.display())),
        "{stdout}"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_stops_when_the_preset_ir_is_missing() {
    let root = temporary_directory("render-wav-preset-missing-ir");
    let input = root.join("input.wav");
    let output = root.join("output.wav");
    let model = root.join("saved.nam");
    let missing = root.join("missing.wav");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(config_dir.join("presets")).expect("config dirs");
    fs::write(
        config_dir.join("presets/clean.json"),
        format!(
            "{{\"model\":\"{}\",\"ir\":\"{}\",\"cab_enabled\":true}}",
            model.display(),
            missing.display()
        ),
    )
    .expect("write preset");
    let run = render_command(&root, &input, &output, &["--preset", "clean"]);
    assert_eq!(run.status.code(), Some(1), "{:?}", run.status);
    assert!(run.stdout.is_empty(), "unexpected stdout");
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "IR loading: missing.wav: No such file or directory (os error 2)\n"
    );
    assert!(!output.exists(), "a partial output WAV was left behind");
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_is_deterministic_between_two_processes_with_cabinet_and_oversampling() {
    let root = temporary_directory("render-wav-determinism");
    let input = root.join("input.wav");
    let first_output = root.join("first.wav");
    let second_output = root.join("second.wav");
    let model = root.join("saved.nam");
    let ir = root.join("ir.wav");
    fs::copy(fixture_model("wavenet_small.nam"), &model).expect("copy model");
    let samples: Vec<f32> = (0..1024usize)
        .map(|step| {
            let value = (step.wrapping_mul(2_654_435_761) % 2001) as f32 / 1000.0 - 1.0;
            0.3 * value
        })
        .collect();
    wav::write_float32_mono(&input, &samples, 48_000).expect("write input");
    wav::write_float32_mono(&ir, &[0.5, 0.25, -0.125, 0.0625], 48_000).expect("write ir");
    let config_dir = root.join("nam-tui");
    fs::create_dir_all(&config_dir).expect("config dir");
    fs::write(
        config_dir.join("settings.json"),
        format!(
            "{{\"model\":\"{}\",\"ir\":\"{}\",\"cab_enabled\":true,\"oversample\":1}}",
            model.display(),
            ir.display()
        ),
    )
    .expect("write settings");

    for output in [&first_output, &second_output] {
        let run = render_command(&root, &input, output, &[]);
        assert!(
            run.status.success(),
            "status {:?}, stderr {}",
            run.status,
            String::from_utf8_lossy(&run.stderr)
        );
    }
    let first = fs::read(&first_output).expect("first output");
    let second = fs::read(&second_output).expect("second output");
    assert!(!first.is_empty());
    assert_eq!(first, second, "two processes wrote different bytes");
    fs::remove_dir_all(root).expect("remove temporary directory");
}
