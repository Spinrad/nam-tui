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

/// What the engine reports goes to stderr, for the modes without the interface.
#[test]
fn the_engine_log_only_shows_when_asked_for() {
    let root = temporary_directory("engine-log");
    let input = root.join("input.wav");
    wav::write_float32_mono(&input, &[0.1; 480], 48_000).expect("write the input");
    for (level, shown) in [(None, false), (Some("error"), false), (Some("info"), true)] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nam-tui"));
        command.arg("--render-wav").arg(&input);
        command.arg(root.join("output.wav"));
        command.arg("--model").arg(fixture_model("linear.nam"));
        if let Some(level) = level {
            command.args(["--engine-log", level]);
        }
        let run = command
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_DATA_HOME", &root)
            .env("HOME", &root)
            .output()
            .expect("run nam-tui");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{level:?}: {stderr}");
        assert_eq!(
            stderr.contains("NAM-RS INFO: "),
            shown,
            "{level:?}: {stderr}"
        );
        assert!(!String::from_utf8_lossy(&run.stdout).contains("NAM-RS"));
    }
    fs::remove_dir_all(root).expect("remove temporary directory");
}

/// A session never starts on the bare amp because its IR does not load.
#[test]
fn an_ir_that_does_not_load_stops_before_the_card_opens() {
    let root = temporary_directory("session-bad-ir");
    for mode in ["--headless", "--find-settings", "--measure-latency"] {
        let run = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
            .args([mode, "--device", "hw:NoSuchCard", "--ir"])
            .arg(root.join("missing.wav"))
            .arg("--model")
            .arg(fixture_model("linear.nam"))
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_DATA_HOME", &root)
            .env("HOME", &root)
            .output()
            .expect("run nam-tui");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(1), "{mode}: {stderr}");
        assert!(
            stderr.contains("IR loading: missing.wav: No such file or directory"),
            "{mode}: {stderr}"
        );
        assert!(!stderr.contains("NoSuchCard"), "{mode}: {stderr}");
    }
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
fn measure_latency_without_a_model_refuses_before_opening_the_card() {
    let root = temporary_directory("measure-latency-no-model");
    let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--measure-latency")
        .arg("--device")
        .arg("hw:CARD=__nam_tui_missing__,DEV=0")
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_DATA_HOME", &root)
        .stdin(Stdio::null())
        .output()
        .expect("run nam-tui");
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "measure-latency: no model to test: give --model or put one in the model folders\n"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("Pass 1"), "{stdout}");
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--measure-latency created a settings file"
    );
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn measure_latency_on_a_missing_device_prints_its_head_and_stops() {
    let root = temporary_directory("measure-latency-missing-device");
    let model = fixture_model("wavenet_small.nam");
    let mut child = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--measure-latency")
        .arg("--device")
        .arg("hw:CARD=__nam_tui_missing__,DEV=0")
        .arg("--model")
        .arg(&model)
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
        stdout.starts_with(
            "measure-latency: hw:CARD=__nam_tui_missing__,DEV=0, period 128, buffer 256, model wavenet_small.nam, IR none\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "Wire output 2 to input 1 and output 1 to input 2. Inputs at line level, Direct Monitor off, headphones and speakers unplugged: output 2 plays loud clicks. It takes about a minute. Ctrl-C stops.\n"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("Pass 1 of 2: chain bypassed\n"), "{stdout}");
    assert!(!stdout.contains("Press Enter"), "{stdout}");
    let stderr = String::from_utf8_lossy(&run.stderr);
    let stopped = "The session stopped before the end of the measurement: ";
    assert!(stderr.starts_with(stopped), "{stderr}");
    assert!(!stderr[stopped.len()..].trim().is_empty(), "{stderr}");
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--measure-latency created a settings file"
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
         model gains: input +0.0 dB, output +6.7 dB (measured)\n\
         latency: 0 frames, not compensated (the model's own delay is not counted)\n\
         output: {}, peak -5.4 dBFS, 0 clipped samples\n",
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
        "warning: the model's input calibration and output normalization are left out (--raw-model-gains)\n"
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
fn render_wav_keeps_the_interface_level_of_the_settings_under_a_preset() {
    let root = temporary_directory("render-wav-preset-interface");
    let presets = root.join("nam-tui/presets");
    fs::create_dir_all(&presets).expect("preset directory");
    fs::write(
        root.join("nam-tui/settings.json"),
        r#"{"interface_dbu":18}"#,
    )
    .expect("settings");
    fs::write(presets.join("old.json"), r#"{"interface_dbu":-20}"#).expect("preset");
    let input = root.join("input.wav");
    wav::write_float32_mono(&input, &[0.1f32; 128], 48_000).expect("write input");
    let model = fixture_model("wavenet_small.nam");
    let model = model.to_string_lossy();
    for (extra, gain) in [(&[][..], "-0.3"), (&["--interface-dbu", "12"][..], "-6.3")] {
        let mut args = vec!["--preset", "old", "--model", &*model];
        args.extend_from_slice(extra);
        let result = render_command(&root, &input, &root.join("output.wav"), &args);
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            stdout.contains(&format!("model gains: input {gain} dB")),
            "{result:?}"
        );
    }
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

/// The settings and a preset both name an IR whose folder has moved: into the
/// default folder, then into one given with `--ir-dir`.  Their cuts apply.
#[test]
fn a_saved_ir_that_moved_is_found_and_cut() {
    let root = temporary_directory("render-wav-moved-ir");
    let input = root.join("input.wav");
    let model = root.join("saved.nam");
    fs::copy(fixture_model("linear.nam"), &model).expect("copy model");
    let tone: Vec<f32> = (0..9_600)
        .map(|index| 0.1 * (std::f32::consts::TAU * 50.0 * index as f32 / 48_000.0).sin())
        .collect();
    wav::write_float32_mono(&input, &tone, 48_000).expect("write input");
    fs::create_dir_all(root.join("nam-tui/presets")).expect("config dirs");
    for folder in ["nam/irs/pack", "elsewhere"] {
        fs::create_dir_all(root.join(folder)).expect("IR folder");
        wav::write_float32_mono(&root.join(folder).join("cab.wav"), &[1.0], 48_000)
            .expect("write ir");
    }
    let saved = |low_cut_hz: u32| {
        format!(
            "{{\"model\":\"{}\",\"ir\":\"/gone/cab.wav\",\"cab_enabled\":true,\"ir_low_cut_hz\":{low_cut_hz}}}",
            model.display(),
        )
    };
    let render = |low_cut_hz, extra: &[&str], cabinet: &str| {
        let bare = saved(0);
        let cut = saved(low_cut_hz);
        let (settings, preset) = if extra.contains(&"--preset") {
            (bare, cut)
        } else {
            (cut, bare)
        };
        fs::write(root.join("nam-tui/settings.json"), settings).expect("write settings");
        fs::write(root.join("nam-tui/presets/clean.json"), preset).expect("write preset");
        let output = root.join("output.wav");
        let run = render_command(&root, &input, &output, extra);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{extra:?}: {stderr}");
        let stdout = String::from_utf8_lossy(&run.stdout);
        let expected = format!("cabinet: {}\n", root.join(cabinet).display());
        assert!(stdout.contains(&expected), "{extra:?}: {stdout}");
        let played = wav::read_wav(&output, 0).expect("read output");
        fs::remove_file(output).expect("remove output");
        played.samples[4_800..]
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()))
    };
    let elsewhere = root.join("elsewhere").display().to_string();
    let folder = ["--ir-dir", elsewhere.as_str()];
    for preset in [&[][..], &["--preset", "clean"][..]] {
        for (extra, cabinet) in [
            (&[][..], "nam/irs/pack/cab.wav"),
            (&folder[..], "elsewhere/cab.wav"),
        ] {
            let extra = [preset, extra].concat();
            // One octave below the cut: -12.3 dB.
            let ratio = render(100, &extra, cabinet) / render(0, &extra, cabinet);
            assert!((ratio - 0.243).abs() < 0.01, "{extra:?}: {ratio}");
        }
    }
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

const GUITAR_DI_FRAMES: usize = 749_760;
const GUITAR_DI_SECONDS: usize = 15;
const GUITAR_DI_FRAMES_PER_SECOND: usize = 48_000;

// The table comes from the current output: it shows the sound has not changed, not that it is right.
const GUITAR_DI_REFERENCE_RMS_DBFS: [(&str, [f64; GUITAR_DI_SECONDS]); 2] = [
    (
        "wavenet_small.nam",
        [
            -62.65, -47.58, -44.56, -41.06, -45.63, -54.21, -35.83, -34.66, -35.30, -34.46, -35.14,
            -32.94, -38.93, -44.59, -52.98,
        ],
    ),
    (
        "lstm_small.nam",
        [
            -60.46, -58.08, -57.92, -55.36, -56.55, -59.05, -51.04, -50.75, -51.56, -50.51, -51.06,
            -50.02, -53.81, -56.72, -58.78,
        ],
    ),
];

fn guitar_di_fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/guitar_di.wav")
}

fn render_guitar_di(
    root: &std::path::Path,
    model_name: &str,
    output_name: &str,
) -> std::path::PathBuf {
    let input = guitar_di_fixture();
    let output = root.join(output_name);
    let model = fixture_model(model_name);
    let model_text = model.to_string_lossy().into_owned();
    let run = render_command(
        root,
        &input,
        &output,
        &["--model", &model_text, "--raw-model-gains"],
    );
    assert!(
        run.status.success(),
        "{model_name}: {:?}, stderr {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("0 clipped samples"),
        "{model_name}: {stdout}"
    );
    output
}

fn remove_guitar_di_root(root: std::path::PathBuf) {
    fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
fn render_wav_linear_model_keeps_a_real_guitar_di_bit_for_bit() {
    let root = temporary_directory("guitar-di-identity");
    let input = guitar_di_fixture();
    let input_data = wav::read_wav(&input, 0).expect("read the guitar DI fixture");
    assert_eq!(input_data.samples.len(), GUITAR_DI_FRAMES);
    let output = render_guitar_di(&root, "linear.nam", "identity.wav");
    let rendered = wav::read_wav(&output, 0).expect("read the rendered guitar DI");
    assert_eq!(rendered.sample_rate, 48_000);
    assert_eq!(rendered.channels, 1);
    assert_eq!(rendered.samples.len(), GUITAR_DI_FRAMES);
    let mut differences = Vec::new();
    for (index, (rendered_sample, input_sample)) in
        rendered.samples.iter().zip(&input_data.samples).enumerate()
    {
        if rendered_sample.to_bits() != input_sample.to_bits() {
            differences.push((index, rendered_sample.to_bits(), input_sample.to_bits()));
            if differences.len() == 10 {
                break;
            }
        }
    }
    assert!(
        differences.is_empty(),
        "the identity render differs from the input (index, rendered bits, input bits): {differences:?}"
    );
    remove_guitar_di_root(root);
}

#[test]
fn render_wav_reference_models_match_the_guitar_di_levels() {
    let root = temporary_directory("guitar-di-reference");
    for (model_name, expected_seconds) in GUITAR_DI_REFERENCE_RMS_DBFS {
        let output = render_guitar_di(&root, model_name, &format!("{model_name}.wav"));
        let rendered = wav::read_wav(&output, 0).expect("read the rendered guitar DI");
        assert_eq!(rendered.sample_rate, 48_000);
        assert_eq!(rendered.channels, 1);
        assert_eq!(rendered.samples.len(), GUITAR_DI_FRAMES, "{model_name}");
        assert!(
            rendered.samples.iter().all(|sample| sample.is_finite()),
            "{model_name}: non-finite sample"
        );
        assert!(
            rendered.samples.iter().all(|sample| sample.abs() < 1.0),
            "{model_name}: clipped sample"
        );
        for (second, expected_dbfs) in expected_seconds.iter().enumerate() {
            let start = second * GUITAR_DI_FRAMES_PER_SECOND;
            let segment = &rendered.samples[start..start + GUITAR_DI_FRAMES_PER_SECOND];
            let sum_of_squares = segment
                .iter()
                .map(|sample| {
                    let value = f64::from(*sample);
                    value * value
                })
                .sum::<f64>();
            let rms = (sum_of_squares / segment.len() as f64).sqrt();
            let dbfs = 20.0 * rms.log10();
            assert!(
                (dbfs - expected_dbfs).abs() <= 0.01,
                "{model_name}: second {second} RMS {dbfs:.4} dBFS, expected {expected_dbfs:.2} dBFS"
            );
        }
    }
    remove_guitar_di_root(root);
}

#[test]
fn render_wav_wavenet_guitar_di_is_deterministic() {
    let root = temporary_directory("guitar-di-determinism");
    let first = render_guitar_di(&root, "wavenet_small.nam", "first.wav");
    let second = render_guitar_di(&root, "wavenet_small.nam", "second.wav");
    let first_bytes = fs::read(&first).expect("read the first render");
    let second_bytes = fs::read(&second).expect("read the second render");
    assert!(!first_bytes.is_empty());
    assert_eq!(
        first_bytes, second_bytes,
        "two renders of the guitar DI through wavenet_small differ"
    );
    remove_guitar_di_root(root);
}

/// Whatever the machine, the benchmark says where it ran and reports it.
#[test]
fn the_benchmark_reports_where_it_ran() {
    let root = temporary_directory("bench");
    let run = |hardening: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
            .args(["--bench", "--hardening", hardening])
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_DATA_HOME", &root)
            .env("HOME", &root)
            .output()
            .expect("run nam-tui");
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
        (report, String::from_utf8_lossy(&output.stderr).into_owned())
    };

    let (report, stderr) = run("off");
    assert!(report["bench_cpu"].is_null(), "{report}");
    assert!(
        stderr.starts_with("Benchmark on the CPU that Linux chooses, CPU sleep DEEP."),
        "{stderr}"
    );
    let (report, stderr) = run("on");
    let cpu = report["bench_cpu"].as_u64().expect("a pinned CPU");
    assert!(
        stderr.starts_with(&format!("Benchmark on CPU {cpu}")),
        "{stderr}"
    );
    let _ = fs::remove_dir_all(root);
}
