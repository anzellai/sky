//! `Std.Ai.Device` in the native apps: the probe fixture
//! (`tests/fixtures/ai-device`) reads the slot's status, prepares it (a
//! download from its backend, checked by SHA-256), asks one question on the
//! device's own llama.cpp and reports each step through its backend as
//! `SKY-PROBE` lines:
//!
//! - the iOS simulator (SkyLlama.xcframework, the CPU slice);
//! - a running Android emulator (`libskyllama.so`; the CI runner boots an
//!   x86_64 one, a Mac an arm64 one);
//! - the macOS desktop app (the managed llama-server).
//!
//! The model is the synthetic Qwen2 model (`go run ./cmd/sky-tiny-gguf`),
//! through the operator variable `SKY_AI_PROBE_MODEL`, so no 430 MB download
//! is needed. Each test needs its engine installed (`sky ai provision
//! --device ios|android`) and fails naming the command otherwise.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
#[path = "support/child_group.rs"]
mod child_group;
#[path = "../src/live_gate.rs"]
mod live_gate;
#[cfg(unix)]
use child_group::ChildGroup;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sky-ai-native-{tag}-{}", unique_suffix()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn have(cmd: &str, arg: &str) -> bool {
    Command::new(cmd)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The engine of a target, installed by `sky ai provision --device <t>`.
fn engine_installed(target: &str) -> bool {
    let out = Command::new(SKY)
        .args(["ai", "provision", "--device", target, "--check"])
        .output();
    out.map(|o| o.status.success()).unwrap_or(false)
}

/// The synthetic model's reference: `file:<path>#sha256=<hex>`.
fn tiny_model() -> String {
    let dir = scratch("model");
    let out = Command::new("go")
        .args(["run", "./cmd/sky-tiny-gguf"])
        .arg(&dir)
        .current_dir(repo_root().join("runtime-go"))
        .output()
        .expect("go run sky-tiny-gguf");
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    format!(
        "file:{}#sha256={}",
        v["model"].as_str().unwrap(),
        v["modelSha256"].as_str().unwrap()
    )
}

/// Build the probe for a target, with the build's PORT as the address the
/// app loads.
fn build(target: &str, port: u16) -> PathBuf {
    let dir = scratch(&target.replace(':', "-"));
    copy_dir(
        &repo_root().join("rust/crates/sky/tests/fixtures/ai-device"),
        &dir,
    );
    let mut cmd = Command::new(SKY);
    cmd.args(["build", "--target", target, "src/Main.sky"])
        .current_dir(&dir)
        .env("PORT", port.to_string());
    // The iOS build runs Xcode's tools. The other builds keep the caller's
    // toolchain: Xcode's SDK headers under another C compiler break cgo.
    if target.starts_with("mobile:ios") {
        cmd.env(
            "DEVELOPER_DIR",
            "/Applications/Xcode.app/Contents/Developer",
        );
    }
    let out = cmd.output().expect("sky build");
    assert!(out.status.success(), "{target} build:\n{}", text(&out));
    dir
}

/// The probe's backend, its output kept. The backend and anything it starts
/// end with the guard on every path, the readiness assertion included.
#[cfg(unix)]
struct Backend {
    _child: ChildGroup,
    lines: Arc<Mutex<Vec<String>>>,
}

#[cfg(unix)]
impl Backend {
    fn start(split: &Path, port: u16, model: &str) -> Backend {
        let mut child = ChildGroup::spawn(
            Command::new(split.join("backend/sky-out/app"))
                .current_dir(split.join("backend"))
                .env("PORT", port.to_string())
                .env("SKY_HOST", "0.0.0.0")
                .env("SKY_AI_PROBE_MODEL", model)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .expect("start the backend");
        let lines = Arc::new(Mutex::new(Vec::new()));
        for stream in [
            Box::new(child.child().stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.child().stderr.take().unwrap()),
        ] {
            let l = lines.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    l.lock().unwrap().push(line);
                }
            });
        }
        let b = Backend {
            _child: child,
            lines,
        };
        assert!(b.wait_for("listening", 30), "the backend never listened");
        b
    }

    fn wait_for(&self, needle: &str, secs: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if self
                .lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.to_lowercase().contains(&needle.to_lowercase()))
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        false
    }

    /// Whether any of `needles` shows within `secs`.
    fn wait_for_any(&self, needles: &[&str], secs: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        let needles: Vec<String> = needles.iter().map(|n| n.to_lowercase()).collect();
        while std::time::Instant::now() < deadline {
            if self.lines.lock().unwrap().iter().any(|l| {
                let l = l.to_lowercase();
                needles.iter().any(|n| l.contains(n))
            }) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        false
    }

    /// The backend's last `n` output lines, as a failure's evidence.
    fn tail(&self, n: usize) -> String {
        let lines = self.lines.lock().unwrap();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }

    /// The probe's reports: `key -> value`, the first report of each key (a
    /// page the shell loads again reports again, from the state the first
    /// load left). Every report line is printed, as the run's evidence.
    fn reports(&self) -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        for l in self.lines.lock().unwrap().iter() {
            if let Some(rest) = l.split("SKY-PROBE ").nth(1) {
                eprintln!("SKY-PROBE {rest}");
                if let Some((k, v)) = rest.split_once('=') {
                    out.entry(k.to_string())
                        .or_insert_with(|| v.trim().to_string());
                }
            }
        }
        out
    }
}

fn assert_on_device(r: &std::collections::BTreeMap<String, String>, what: &str) {
    // The reports are the run's evidence: printed with `--nocapture`.
    eprintln!("{what}: {r:?}");
    assert_eq!(
        r.get("status").map(String::as_str),
        Some("not-downloaded:native"),
        "{what}: {r:?}"
    );
    assert_eq!(
        r.get("prepared").map(String::as_str),
        Some("ready:native"),
        "{what}: {r:?}"
    );
    let answer = r.get("answer").cloned().unwrap_or_default();
    assert!(
        !answer.is_empty() && !answer.starts_with("err:"),
        "{what}: {r:?}"
    );
    // Provider.openStream: the same answer, in more than one piece.
    let stream = r.get("stream").cloned().unwrap_or_default();
    let pieces: usize = stream
        .strip_suffix(":same")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    assert!(pieces > 1, "{what}: not streamed piece by piece: {r:?}");
}

fn simctl(args: &[&str]) -> Output {
    Command::new("/usr/bin/xcrun")
        .arg("simctl")
        .args(args)
        .env(
            "DEVELOPER_DIR",
            "/Applications/Xcode.app/Contents/Developer",
        )
        .output()
        .expect("xcrun simctl")
}

/// An available iPhone simulator, booted; `true` when this test booted it.
fn boot_iphone() -> Option<(String, bool)> {
    let list = simctl(&["list", "devices", "available", "-j"]);
    let json: serde_json::Value = serde_json::from_slice(&list.stdout).ok()?;
    let devices: Vec<serde_json::Value> = json["devices"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(rt, _)| rt.contains("iOS"))
        .flat_map(|(_, devs)| devs.as_array().cloned().unwrap_or_default())
        .filter(|d| d["name"].as_str().unwrap_or("").starts_with("iPhone"))
        .collect();
    if let Some(d) = devices.iter().find(|d| d["state"] == "Booted") {
        return Some((d["udid"].as_str()?.to_string(), false));
    }
    let udid = devices.first()?["udid"].as_str()?.to_string();
    let booted_here = simctl(&["boot", &udid]).status.success();
    let _ = simctl(&["bootstatus", &udid, "-b"]);
    Some((udid, booted_here))
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "native: needs Go, Xcode, an iOS simulator and `sky ai provision --device ios` (release gate-ai-device-native)"]
fn ios_simulator_runs_the_slot_on_the_device() {
    if !required(Need::Go, have("go", "version"))
        || !required(Need::Xcode, have("/usr/bin/xcodebuild", "-version"))
    {
        return;
    }
    assert!(
        engine_installed("ios"),
        "the iOS engine is not installed: run `sky ai provision --device ios`"
    );
    let port = free_port();
    let dir = build("mobile:ios", port);
    let split = dir.join(".skyapp/mobile-ios/.split");
    let app = std::fs::read_dir(split.join("frontend/sky-out/ios/build"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "app"))
        .expect("no .app");
    let model = tiny_model();
    let backend = Backend::start(&split, port, &model);
    let (udid, booted_here) = boot_iphone().expect("no available iPhone simulator");
    let _ = simctl(&["uninstall", &udid, "com.example.deviceprobe"]);
    let install = simctl(&["install", &udid, app.to_str().unwrap()]);
    let launch = simctl(&["launch", &udid, "com.example.deviceprobe"]);
    let answered = backend.wait_for("SKY-PROBE stream=", 600);
    let _ = simctl(&["terminate", &udid, "com.example.deviceprobe"]);
    let _ = simctl(&["uninstall", &udid, "com.example.deviceprobe"]);
    if booted_here {
        let _ = simctl(&["shutdown", &udid]);
    }
    assert!(
        install.status.success() && launch.status.success(),
        "{}{}",
        text(&install),
        text(&launch)
    );
    assert!(answered, "no answer: {:?}", backend.reports());
    assert_on_device(&backend.reports(), "iOS simulator");
}

fn adb() -> PathBuf {
    let sdk = std::env::var("ANDROID_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Android/sdk")
        });
    sdk.join("platform-tools/adb")
}

/// One adb call, bounded: a transport that stops answering cannot hang the
/// test. `(exited 0, stdout + stderr)`; a call past its bound is killed and
/// reads as a failure. A plain child, not a `ChildGroup`: ending a group
/// could end an adb server this call started. The output is collected with a
/// bound too, so a process that inherited the pipes cannot hold the test.
#[cfg(unix)]
fn adb_run(args: &[&str], secs: u64) -> (bool, String) {
    let mut child = match Command::new(adb())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (false, format!("adb did not start: {e}")),
    };
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    for stream in [
        Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
        Box::new(child.stderr.take().unwrap()),
    ] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = BufReader::new(stream).read_to_string(&mut s);
            let _ = tx.send(s);
        });
    }
    drop(tx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut status = None;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(s)) = child.try_wait() {
            status = Some(s);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let mut out = String::new();
    for _ in 0..2 {
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(s) => out.push_str(&s),
            Err(_) => break,
        }
    }
    match status {
        Some(s) => (s.success(), out),
        None => (
            false,
            format!("{out}[adb {args:?} did not finish within {secs} s]"),
        ),
    }
}

/// Wait, within one bound, until the emulator's system services answer: the
/// same settle as `scripts/android-emulator-settle.sh` (#346), so the test's
/// own adb calls do not race a device that is still starting (#348: two adb
/// calls failed before this test ran). Panics naming the step that did not
/// answer and its last output.
#[cfg(unix)]
fn android_settle(secs: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let steps: [(&str, &[&str], fn(&str) -> bool); 5] = [
        ("the adb transport", &["get-state"], |o: &str| {
            o.trim() == "device"
        }),
        (
            "sys.boot_completed",
            &["shell", "getprop", "sys.boot_completed"],
            |o: &str| o.trim() == "1",
        ),
        (
            "the activity service",
            &["shell", "service", "check", "activity"],
            |o: &str| o.contains(": found"),
        ),
        (
            "the package service",
            &["shell", "service", "check", "package"],
            |o: &str| o.contains(": found"),
        ),
        (
            "the package manager",
            &["shell", "cmd", "package", "list", "packages"],
            |o: &str| o.lines().any(|l| l.trim() == "package:android"),
        ),
    ];
    for (what, args, ready) in steps {
        loop {
            let (ok, out) = adb_run(args, 30);
            if ok && ready(&out) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the emulator did not settle within {secs} s: {what} did not answer \
                 (adb {args:?}; last output: {out:?})"
            );
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
}

/// What the device says about the probe when it gave no complete answer: the
/// app's process, its activity, and the device log of this run (the engine,
/// the web view and any crash), so a red run names its cause (#348).
#[cfg(unix)]
fn android_evidence(package: &str) -> String {
    let (_, pid) = adb_run(&["shell", "pidof", package], 30);
    let (_, activities) = adb_run(&["shell", "dumpsys", "activity", "activities"], 30);
    let activity: Vec<&str> = activities
        .lines()
        .filter(|l| l.contains(package) || l.contains("ResumedActivity"))
        .take(20)
        .collect();
    let (_, log) = adb_run(&["logcat", "-d", "-v", "threadtime"], 60);
    let pid = pid.trim().to_string();
    let wanted = |l: &str| {
        (!pid.is_empty() && l.contains(&format!(" {pid} ")))
            || l.contains(package)
            || l.contains("SkyLlama")
            || l.contains("AndroidRuntime")
            || l.contains("chromium")
            || l.contains(" F DEBUG")
    };
    let lines: Vec<&str> = log.lines().filter(|l| wanted(l)).collect();
    let tail = &lines[lines.len().saturating_sub(300)..];
    format!(
        "app pid: {pid:?}\nactivity:\n{}\ndevice log (the app, the engine, the web view, crashes; last {} of {} lines):\n{}",
        activity.join("\n"),
        tail.len(),
        lines.len(),
        tail.join("\n")
    )
}

#[cfg(unix)]
#[test]
#[ignore = "native: needs Go, the Android SDK, a running emulator and `sky ai provision --device android` (release gate-ai-device-android)"]
fn android_emulator_runs_the_slot_on_the_device() {
    if !required(Need::Go, have("go", "version")) {
        return;
    }
    let (_, devices) = adb_run(&["devices"], 30);
    let running = devices
        .lines()
        .any(|l| l.starts_with("emulator-") && l.ends_with("device"));
    if !required(Need::AndroidEmulator, running) {
        return;
    }
    assert!(
        engine_installed("android"),
        "the Android engine is not installed: run `sky ai provision --device android`"
    );
    let port = free_port();
    let dir = build("mobile:android", port);
    let split = dir.join(".skyapp/mobile-android/.split");
    let apk = std::fs::read_dir(split.join("frontend/sky-out/android/build"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.extension().is_some_and(|x| x == "apk")
                && !p.ends_with("base.apk")
                && !p.ends_with("aligned.apk")
        })
        .expect("no .apk");
    let model = tiny_model();
    let backend = Backend::start(&split, port, &model);
    // The build took minutes: the emulator must answer again before the
    // first adb call of the run.
    android_settle(600);
    const PACKAGE: &str = "com.example.deviceprobe";
    // A fresh install: no model, no adapter and no progress of an earlier run.
    let _ = adb_run(&["uninstall", PACKAGE], 120);
    let apk_path = apk.to_str().unwrap().to_string();
    let install = adb_run(&["install", "-r", &apk_path], 300);
    // This run's device log only.
    let _ = adb_run(&["logcat", "-c"], 30);
    // `-W` waits until the activity has launched and prints its status.
    let launch = adb_run(
        &[
            "shell",
            "am",
            "start",
            "-W",
            "-n",
            &format!("{PACKAGE}/.MainActivity"),
        ],
        120,
    );
    let launched = launch.0 && !launch.1.contains("Error");
    // The probe's last report is `stream=` (a streamed answer or its error),
    // or `status=err:` when the slot's status failed; wait for one of them,
    // so the reports are read when the engine has finished, never part way.
    let finished = install.0
        && launched
        && backend.wait_for_any(&["SKY-PROBE stream=", "SKY-PROBE status=err:"], 900);
    let reports = backend.reports();
    let evidence = if finished && reports.contains_key("stream") {
        String::new()
    } else {
        android_evidence(PACKAGE)
    };
    let _ = adb_run(&["uninstall", PACKAGE], 120);
    assert!(
        install.0 && launched,
        "install: {}\nlaunch: {}\n{evidence}",
        install.1,
        launch.1
    );
    assert!(
        finished && reports.contains_key("stream"),
        "the probe did not finish within 900 s.\nreports: {reports:?}\n\
         backend (last 80 lines):\n{}\n{evidence}",
        backend.tail(80)
    );
    assert_on_device(&reports, "Android emulator");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "native: needs Go, Xcode and a macOS desktop session (release gate-ai-device-native)"]
fn desktop_mac_runs_the_slot_on_the_managed_engine() {
    if !required(Need::Go, have("go", "version"))
        || !required(Need::Xcode, have("/usr/bin/xcodebuild", "-version"))
    {
        return;
    }
    let port = free_port();
    let dir = build("desktop:mac", port);
    let split = dir.join(".skyapp/desktop-mac/.split");
    let bin = std::fs::read_dir(split.join("frontend/sky-out/desktop"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file())
        .expect("no desktop binary");
    let model = tiny_model();
    let backend = Backend::start(&split, port, &model);
    let home = scratch("desktop-home");
    let mut app = ChildGroup::spawn(
        Command::new(&bin)
            .env("SKY_APP_URL", format!("http://127.0.0.1:{port}/"))
            .env("SKY_AI_HOME", &home)
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .expect("start the desktop app");
    let answered = backend.wait_for("SKY-PROBE stream=", 600);
    // SIGTERM: the app stops the engine it started on its way out. A SIGKILL
    // would leave the engine running until the next Sky program reaps it.
    let _ = Command::new("kill")
        .args(["-TERM", &app.id().to_string()])
        .status();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline && app.child().try_wait().ok().flatten().is_none() {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    app.kill();
    assert!(answered, "no answer: {:?}", backend.reports());
    assert_on_device(&backend.reports(), "desktop:mac");
}

/// Build `examples/75-ai-everywhere`, the Std.Ai.Device example, for one
/// target in a scratch copy, and return the copy. The example is the one the
/// docs point at, so each client target it names must build after any merge.
fn build_example_75(target: &str) -> PathBuf {
    let dir = scratch(&format!("ex75-{}", target.replace(':', "-")));
    copy_dir(&repo_root().join("examples/75-ai-everywhere"), &dir);
    for stale in ["sky-out", ".skycache", ".skyapp"] {
        let _ = std::fs::remove_dir_all(dir.join(stale));
    }
    let mut cmd = Command::new(SKY);
    cmd.args(["build", "--target", target, "src/Main.sky"])
        .current_dir(&dir);
    // The iOS build runs Xcode's tools. The other builds keep the caller's
    // toolchain: Xcode's SDK headers under another C compiler break cgo.
    if target.starts_with("mobile:ios") {
        cmd.env(
            "DEVELOPER_DIR",
            "/Applications/Xcode.app/Contents/Developer",
        );
    }
    let out = cmd.output().expect("sky build");
    assert!(
        out.status.success(),
        "examples/75-ai-everywhere --target {target}:\n{}",
        text(&out)
    );
    dir
}

#[test]
#[ignore = "native: needs Go (release gate-ai-device-native)"]
fn example_75_builds_for_web_app() {
    if !required(Need::Go, have("go", "version")) {
        return;
    }
    let dir = build_example_75("web:app");
    let split = dir.join(".skyapp/web-app/.split");
    assert!(split.join("backend/sky-out/app").is_file(), "no backend");
    let dist = split.join("frontend/dist");
    assert!(
        std::fs::read_dir(&dist)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".wasm")),
        "no wasm client in {}",
        dist.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "native: needs Go and Xcode (release gate-ai-device-native)"]
fn example_75_builds_for_desktop_mac() {
    if !required(Need::Go, have("go", "version"))
        || !required(Need::Xcode, have("/usr/bin/xcodebuild", "-version"))
    {
        return;
    }
    let dir = build_example_75("desktop:mac");
    let desktop = dir.join(".skyapp/desktop-mac/.split/frontend/sky-out/desktop");
    assert!(
        std::fs::read_dir(&desktop)
            .map(|rd| rd.flatten().any(|e| e.path().is_file()))
            .unwrap_or(false),
        "no desktop binary in {}",
        desktop.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "native: needs Go and Xcode (release gate-ai-device-native)"]
fn example_75_builds_for_mobile_ios() {
    if !required(Need::Go, have("go", "version"))
        || !required(Need::Xcode, have("/usr/bin/xcodebuild", "-version"))
    {
        return;
    }
    let dir = build_example_75("mobile:ios");
    let build = dir.join(".skyapp/mobile-ios/.split/frontend/sky-out/ios/build");
    assert!(
        std::fs::read_dir(&build)
            .map(|rd| rd
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "app")))
            .unwrap_or(false),
        "no .app in {}",
        build.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "native: needs Go and the Android SDK (release gate-ai-device-android)"]
fn example_75_builds_for_mobile_android() {
    if !required(Need::Go, have("go", "version"))
        || !required(
            Need::AndroidSdk,
            std::env::var_os("ANDROID_HOME").is_some()
                || std::env::var_os("ANDROID_SDK_ROOT").is_some(),
        )
    {
        return;
    }
    let dir = build_example_75("mobile:android");
    let apks: Vec<PathBuf> =
        walk_files(&dir.join(".skyapp/mobile-android/.split/frontend/sky-out"))
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "apk"))
            .collect();
    assert!(!apks.is_empty(), "no .apk under {}", dir.display());
    let _ = std::fs::remove_dir_all(&dir);
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk_files(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}
