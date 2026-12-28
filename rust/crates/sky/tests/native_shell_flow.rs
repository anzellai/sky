//! The native shells: purpose strings, secure storage, biometrics and release
//! packaging, driven through the real `sky` binary.
//!
//! Two kinds of test live here.
//!
//! * **Toolchain-free** (T1, every platform): the missing-purpose-string check
//!   runs before the toolchain probe and before any Go build, so the refusal is
//!   asserted on a bare runner.
//! * **Native smoke** (`#[ignore]`): the iOS tests (macOS only) build a
//!   probe app for the simulator, boot a simulator, LAUNCH the app and read
//!   its own results (the Keychain round trip, the scanner, the biometric
//!   prompt) back through its backend, and package a signed Android release.
//!   The Android emulator test (any Unix) does the same on a running emulator.
//!   They need Go, Xcode, the Android SDK and an emulator, and fail — never
//!   skip — without them (`live_gate`). The release workflow runs the iOS and
//!   release tests on its macOS job (`gate-native`) and the emulator test on a
//!   Linux job with KVM (`gate-native-android`); the other Linux `--ignored`
//!   legs skip `android_emulator` by name.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
#[allow(unused_imports)]
use live_gate::{required, Need};

#[cfg(unix)]
#[path = "support/child_group.rs"]
mod child_group;
#[cfg(unix)]
use child_group::ChildGroup;

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-native-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"vault\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    dir
}

/// A Sky.Spa app that stores a token in the secure store and unlocks with
/// biometrics. `bundle_steps` are the `|> Bundle.with…` lines.
fn vault_app(dir: &Path, bundle_steps: &str) {
    let src = format!(
        r#"module Main exposing (main, bundle)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Sky.Core.Secret as Secret exposing (Secret)
import Std.Bundle as Bundle exposing (Bundle)
import Std.Cmd as Cmd
import Std.Native as Native
import Std.Spa as Spa
import Std.Sub as Sub
import Std.Ui as Ui
import Std.Html exposing (Html)


bundle : Bundle
bundle =
    Bundle.default
        |> Bundle.withId "com.example.vault"
{bundle_steps}


type alias Model =
    {{ status : String }}


type Msg
    = Save
    | Saved (Result Error ())
    | Load
    | Loaded (Result Error (Maybe Secret))
    | Unlock
    | Unlocked (Result Error Bool)


init : () -> ( Model, Cmd Msg )
init _ =
    ( {{ status = "ready" }}, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Save ->
            ( model, Cmd.perform (Native.secureSet "token" (Secret.fromString "abc")) Saved )

        Saved (Ok _) ->
            ( {{ model | status = "saved" }}, Cmd.none )

        Saved (Err _) ->
            ( {{ model | status = "save failed" }}, Cmd.none )

        Load ->
            ( model, Cmd.perform (Native.secureGet "token") Loaded )

        Loaded (Ok (Just s)) ->
            ( {{ model | status = "loaded " ++ String.fromInt (String.length (Secret.reveal s)) }}, Cmd.none )

        Loaded (Ok Nothing) ->
            ( {{ model | status = "none" }}, Cmd.none )

        Loaded (Err _) ->
            ( {{ model | status = "load failed" }}, Cmd.none )

        Unlock ->
            ( model, Cmd.perform (Native.authenticate "Unlock the vault") Unlocked )

        Unlocked (Ok True) ->
            ( {{ model | status = "unlocked" }}, Cmd.none )

        Unlocked (Ok False) ->
            ( {{ model | status = "no match" }}, Cmd.none )

        Unlocked (Err _) ->
            ( {{ model | status = "unavailable" }}, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout [] (Ui.text model.status)


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


main : Task Error ()
main =
    Spa.app
        (Spa.config
            {{ init = init, update = update, view = view, subscriptions = subscriptions }}
        )
"#
    );
    std::fs::write(dir.join("src/Main.sky"), src).unwrap();
}

fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let mut cmd = Command::new(SKY);
    cmd.args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .env_remove("SKY_APP_URL")
        .env_remove("SKY_PACKAGE_RELEASE");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn sky");
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// `Native.authenticate` needs Face ID's purpose string on iOS and
/// USE_BIOMETRIC on Android. An app that calls it without declaring
/// `Bundle.FaceId` fails `sky build` / `sky check` for both shells, naming the
/// builder that fixes it — before any toolchain or Go build is needed.
#[test]
fn a_capability_without_its_purpose_string_fails_the_native_build() {
    let dir = scratch("nousage");
    vault_app(&dir, "");
    for (verb, target) in [
        ("build", "mobile:ios"),
        ("check", "mobile:ios"),
        ("build", "mobile:android"),
    ] {
        let (ok, out) = run(&dir, &[verb, "--target", target, "src/Main.sky"], &[]);
        assert!(!ok, "sky {verb} --target {target} must refuse:\n{out}");
        assert!(
            out.contains("Native.authenticate") && out.contains("Bundle.withUsage Bundle.FaceId"),
            "sky {verb} --target {target}: the error must name the call and the fix:\n{out}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A malformed typed entitlement is a build error for the native shells.
#[test]
fn a_malformed_entitlement_fails_the_native_build() {
    let dir = scratch("badent");
    vault_app(
        &dir,
        "        |> Bundle.withUsage Bundle.FaceId \"Unlocks your vault.\"\n        |> Bundle.withEntitlement (Bundle.AppGroup \"com.example.vault\")",
    );
    let (ok, out) = run(
        &dir,
        &["build", "--target", "mobile:ios", "src/Main.sky"],
        &[],
    );
    assert!(!ok, "a malformed app group must fail:\n{out}");
    assert!(out.contains("group."), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An `App.app` entry that calls `Native.scanCode` without the camera purpose
/// string fails the native build with an error that points at the USER's
/// files: the line that calls it and the `bundle` binding to fix. Before
/// v0.27.0 the check ran only in the frontend leg, on the client entry the
/// build derives, and the error ended with "the failure above is in the
/// SYNTHESISED client entry", pointing away from the binding.
#[test]
fn an_app_entry_missing_a_purpose_string_names_its_own_bundle_binding() {
    let dir = scratch("appusage");
    probe_app(&dir, "");
    for target in [
        "mobile:ios",
        "mobile:android",
        "tablet:ipad",
        "tablet:android",
    ] {
        let (ok, out) = run(&dir, &["build", "--target", target, "src/Main.sky"], &[]);
        assert!(!ok, "sky build --target {target} must refuse:\n{out}");
        assert!(
            out.contains("`Native.scanCode` at src/Main.sky:")
                && out.contains("Bundle.withUsage Bundle.Camera")
                && out.contains("`bundle` binding at src/Main.sky:17"),
            "the error must name the call, the fix and the bundle binding:\n{out}"
        );
        assert!(!out.contains("SYNTHESISED"), "{out}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `Native.notify` needs `Bundle.withPermission Bundle.Notifications` on
/// Android: Android 13 and later refuses an undeclared POST_NOTIFICATIONS
/// without a prompt, so every notification was lost. The build refuses the
/// call without it, naming the fix, before any toolchain is needed.
#[test]
fn native_notify_without_the_notifications_permission_fails_the_android_build() {
    let dir = scratch("notifyperm");
    probe_app_with(&dir, "", Flow::Notify);
    for target in ["mobile:android", "tablet:android"] {
        let (ok, out) = run(&dir, &["build", "--target", target, "src/Main.sky"], &[]);
        assert!(!ok, "sky build --target {target} must refuse:\n{out}");
        assert!(
            out.contains("`Native.notify` at src/Main.sky:")
                && out.contains("android.permission.POST_NOTIFICATIONS")
                && out.contains("Bundle.withPermission Bundle.Notifications"),
            "the error must name the call and the fix:\n{out}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ─────────────────────────────────────────────────────────────────────────────
// TestFlight upload (toolchain-free: a fake `xcrun` through SKY_XCRUN)
// ─────────────────────────────────────────────────────────────────────────────

/// The TestFlight upload tests use a shell-script fake, so they run on Unix.
#[cfg(unix)]
mod testflight {
    use super::*;

    /// A fake `xcrun` (TEST-ONLY `SKY_XCRUN`). It records every call, the
    /// `API_PRIVATE_KEYS_DIR` altool would read the key from and the files in it,
    /// and answers `--validate-app` / `--upload-app` with the altool JSON
    /// named by `FAKE_VALIDATE` / `FAKE_UPLOAD`. No network, no credentials.
    const FAKE_XCRUN: &str = r#"#!/bin/sh
    log="$FAKE_XCRUN_LOG"
    echo "ARGS $*" >> "$log"
    if [ "$1" = "--find" ]; then
      if [ "$FAKE_ALTOOL" = "missing" ]; then
        echo 'xcrun: error: unable to find utility "altool", not a developer tool or in PATH' >&2
        exit 72
      fi
      echo /Applications/Xcode.app/Contents/Developer/usr/bin/altool
      exit 0
    fi
    echo "KEYDIR $API_PRIVATE_KEYS_DIR" >> "$log"
    for f in "$API_PRIVATE_KEYS_DIR"/*; do echo "KEYFILE ${f##*/}" >> "$log"; done
    case "$2" in
      --validate-app) mode="$FAKE_VALIDATE" ;;
      --upload-app) mode="$FAKE_UPLOAD" ;;
      *) mode=unknown ;;
    esac
    case "$mode" in
      ok)
        echo '{"tool-version":"27.0.5","success-message":"No errors uploading '"'"'Vault.ipa'"'"'","details":{"delivery-uuid":"8d1c2f3a-5b6e-4c7d-9e0f-112233445566"}}'
        exit 0 ;;
      duplicate)
        echo '{"tool-version":"27.0.5","product-errors":[{"code":-19232,"message":"The provided entity includes an attribute with a value that has already been used","userInfo":{"NSLocalizedFailureReason":"The bundle version must be higher than the previously uploaded version: '"'"'7'"'"'."}}]}'
        exit 1 ;;
      auth)
        echo '*** Error: Unable to authenticate. (-19209)' >&2
        exit 1 ;;
      *)
        echo "fake xcrun: unexpected $2" >&2
        exit 3 ;;
    esac
    "#;

    const ASC_KEY_ID: &str = "ABC123DEF4";
    const ASC_ISSUER: &str = "57246542-96fe-1a63-e053-0824d011072a";
    const FAKE_KEY_MATERIAL: &str = "FAKEKEYMATERIALnotarealkey";

    /// A provisioning profile as a signed CMS envelope carries it: binary bytes
    /// around a plain property list. `extra` adds keys (devices, get-task-allow).
    fn fake_profile(extra: &str) -> Vec<u8> {
        let mut b = vec![0x30, 0x82, 0x1f, 0x00, 0x06, 0x09];
        b.extend_from_slice(
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \
                 \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict><key>Name</key><string>Vault App Store</string>\
                 <key>TeamIdentifier</key><array><string>TEAMID1234</string></array>{extra}\
                 </dict></plist>"
            )
            .as_bytes(),
        );
        b.extend_from_slice(&[0xa0, 0x82, 0x0d]);
        b
    }

    const APP_STORE: &str = "<key>Entitlements</key><dict>\
         <key>application-identifier</key><string>TEAMID1234.com.example.vault</string>\
         <key>get-task-allow</key><false/></dict>";

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// Write a stored (uncompressed) zip: the shape of an `.ipa`.
    fn write_zip(path: &Path, files: &[(&str, Vec<u8>)]) {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let head = |sig: u32, out: &mut Vec<u8>, central: bool| {
                out.extend_from_slice(&sig.to_le_bytes());
                if central {
                    out.extend_from_slice(&20u16.to_le_bytes()); // made by
                }
                out.extend_from_slice(&20u16.to_le_bytes()); // needed
                out.extend_from_slice(&0u16.to_le_bytes()); // flags
                out.extend_from_slice(&0u16.to_le_bytes()); // stored
                out.extend_from_slice(&0u32.to_le_bytes()); // time + date
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(name.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes()); // extra
                if central {
                    out.extend_from_slice(&0u16.to_le_bytes()); // comment
                    out.extend_from_slice(&0u16.to_le_bytes()); // disk
                    out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
                    out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
                    out.extend_from_slice(&offset.to_le_bytes());
                }
                out.extend_from_slice(name.as_bytes());
            };
            head(0x0403_4b50, &mut out, false);
            out.extend_from_slice(data);
            head(0x0201_4b50, &mut central, true);
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(path, out).unwrap();
    }

    /// A packaged `.ipa`: signed (a code signature and an embedded profile) or not.
    fn fake_ipa(path: &Path, profile: Option<Vec<u8>>) {
        fake_ipa_as(path, profile, "com.example.vault", "7");
    }

    /// A fake `.ipa` whose `Info.plist` names `id` and `build`.
    fn fake_ipa_as(path: &Path, profile: Option<Vec<u8>>, id: &str, build: &str) {
        let info = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>{id}</string>\
             <key>CFBundleVersion</key><string>{build}</string></dict></plist>"
        );
        let mut files = vec![
            ("Payload/Vault.app/Info.plist", info.into_bytes()),
            ("Payload/Vault.app/Vault", b"\xcf\xfa\xed\xfe".to_vec()),
        ];
        if let Some(p) = profile {
            files.push((
                "Payload/Vault.app/_CodeSignature/CodeResources",
                b"<plist/>".to_vec(),
            ));
            files.push(("Payload/Vault.app/embedded.mobileprovision", p));
        }
        write_zip(path, &files);
    }

    /// One `sky package --release --upload testflight --ipa …` run against the
    /// fake xcrun. Returns (exit code, output, the fake's log).
    fn upload_run(dir: &Path, ipa: &Path, env: &[(&str, &str)]) -> (i32, String, String) {
        use std::os::unix::fs::PermissionsExt;
        let fake = dir.join("fake-xcrun");
        if !fake.exists() {
            std::fs::write(&fake, FAKE_XCRUN).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let log = dir.join("xcrun.log");
        let _ = std::fs::remove_file(&log);
        let key = dir.join("keys").join("downloaded-key.p8");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(
            &key,
            format!(
                "-----BEGIN PRIVATE KEY-----\n{FAKE_KEY_MATERIAL}\n-----END PRIVATE KEY-----\n"
            ),
        )
        .unwrap();
        let mut cmd = Command::new(SKY);
        cmd.args([
            "package",
            "--release",
            "--target",
            "mobile:ios",
            "--upload",
            "testflight",
            "--ipa",
        ])
        .arg(ipa)
        .arg("src/Main.sky")
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .env_remove("SKY_PACKAGE_RELEASE")
        .env_remove("SKY_IOS_SIGN_IDENTITY")
        .env_remove("SKY_IOS_PROVISIONING_PROFILE")
        .env_remove("API_PRIVATE_KEYS_DIR")
        .env("SKY_XCRUN", &fake)
        .env("FAKE_XCRUN_LOG", &log)
        .env("SKY_ASC_KEY_ID", ASC_KEY_ID)
        .env("SKY_ASC_ISSUER_ID", ASC_ISSUER)
        .env("SKY_ASC_KEY_PATH", &key);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn sky package");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        (out.status.code().unwrap_or(-1), text, log)
    }

    /// `sky package --release --target mobile:ios --upload testflight` with a
    /// fake `xcrun`: the success path validates, THEN uploads, with altool's
    /// documented arguments; the API key reaches altool only as
    /// `AuthKey_<KEY_ID>.p8` in `API_PRIVATE_KEYS_DIR` (never an argument, never
    /// printed) and the temporary copy is removed afterwards; Apple's errors are
    /// reported as written with the Sky fix, and a failed validation uploads
    /// nothing; an unsigned or development-signed `.ipa`, and a Mac without
    /// altool, are refused before any altool call.
    #[test]
    fn testflight_upload_validates_then_uploads_through_altool() {
        let dir = scratch("testflight");
        vault_app(
            &dir,
            "        |> Bundle.withUsage Bundle.FaceId \"Unlocks your vault.\"\n        |> Bundle.withBuild 7",
        );
        let release = dir.join("sky-out").join("release");
        std::fs::create_dir_all(&release).unwrap();
        let ipa = release.join("Vault.ipa");
        fake_ipa(&ipa, Some(fake_profile(APP_STORE)));

        // Success.
        let (code, out, log) = upload_run(
            &dir,
            &ipa,
            &[("FAKE_VALIDATE", "ok"), ("FAKE_UPLOAD", "ok")],
        );
        assert_eq!(code, 0, "the upload must succeed:\n{out}\n--- log\n{log}");
        let calls: Vec<&str> = log.lines().filter(|l| l.starts_with("ARGS ")).collect();
        let ipa_s = ipa.display().to_string();
        let auth =
            format!("-t ios --apiKey {ASC_KEY_ID} --apiIssuer {ASC_ISSUER} --output-format json");
        assert_eq!(
            calls,
            [
                "ARGS --find altool".to_string(),
                format!("ARGS altool --validate-app -f {ipa_s} {auth}"),
                format!("ARGS altool --upload-app -f {ipa_s} {auth}"),
            ],
            "validate first, then upload, with altool's documented arguments:\n{log}"
        );
        assert!(
            log.lines()
                .filter(|l| l.starts_with("KEYFILE "))
                .all(|l| l == format!("KEYFILE AuthKey_{ASC_KEY_ID}.p8")),
            "altool finds the key as AuthKey_<KEY_ID>.p8 in API_PRIVATE_KEYS_DIR:\n{log}"
        );
        assert!(
            log.contains(&format!("KEYFILE AuthKey_{ASC_KEY_ID}.p8")),
            "{log}"
        );
        assert!(
            !log.contains(".p8 ") && !calls.iter().any(|c| c.contains(".p8")),
            "the key file is never an argument:\n{log}"
        );
        assert!(!out.contains(FAKE_KEY_MATERIAL) && !log.contains(FAKE_KEY_MATERIAL));
        let key_dir = log
            .lines()
            .find_map(|l| l.strip_prefix("KEYDIR "))
            .expect("the key dir is logged");
        assert!(
            !Path::new(key_dir).exists(),
            "the temporary key copy must be removed after the upload: {key_dir}"
        );
        assert!(
            out.contains("Uploaded")
                && out.contains("bundle id com.example.vault, build 7")
                && out.contains("Delivery UUID: 8d1c2f3a-5b6e-4c7d-9e0f-112233445566")
                && out.contains("TestFlight"),
            "{out}"
        );

        // Apple refuses the validation (a build number already used): its text is
        // reported, the fix is Bundle.withBuild, and nothing is uploaded.
        let (code, out, log) = upload_run(&dir, &ipa, &[("FAKE_VALIDATE", "duplicate")]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("Apple: The provided entity includes an attribute with a value that has already been used")
                && out.contains("must be higher than the previously uploaded version")
                && out.contains("raise `Bundle.withBuild`")
                && out.contains("Nothing was uploaded"),
            "{out}"
        );
        assert!(!log.contains("--upload-app"), "{log}");

        // Apple refuses the upload with plain text output: reported, with the fix.
        let (code, out, _) = upload_run(
            &dir,
            &ipa,
            &[("FAKE_VALIDATE", "ok"), ("FAKE_UPLOAD", "auth")],
        );
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("refused the upload")
                && out.contains("Unable to authenticate. (-19209)")
                && out.contains("SKY_ASC_KEY_ID"),
            "{out}"
        );

        // No altool (no Xcode): refused, naming the fix.
        let (code, out, log) = upload_run(&dir, &ipa, &[("FAKE_ALTOOL", "missing")]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("Xcode") && out.contains("Transporter"),
            "{out}"
        );
        assert!(!log.contains("altool --"), "{log}");

        // The unsigned archive, an .ipa with no signature, a development profile
        // and an enterprise profile: refused before any altool call.
        let unsigned = release.join("Vault-unsigned.ipa");
        fake_ipa(&unsigned, None);
        let nosig = dir.join("Nosig.ipa");
        fake_ipa(&nosig, None);
        let dev = dir.join("Dev.ipa");
        fake_ipa(
            &dev,
            Some(fake_profile(
                "<key>ProvisionedDevices</key><array><string>00008110-001</string></array>",
            )),
        );
        let ent = dir.join("Ent.ipa");
        fake_ipa(
            &ent,
            Some(fake_profile("<key>ProvisionsAllDevices</key><true/>")),
        );
        for (file, want) in [
            (&unsigned, "UNSIGNED"),
            (&nosig, "is not signed"),
            (&dev, "lists devices"),
            (&ent, "enterprise"),
        ] {
            let (code, out, log) = upload_run(
                &dir,
                file,
                &[("FAKE_VALIDATE", "ok"), ("FAKE_UPLOAD", "ok")],
            );
            assert_eq!(code, 1, "{}: {out}", file.display());
            assert!(out.contains(want), "{}: {out}", file.display());
            assert!(log.is_empty(), "refused before any xcrun call: {log}");
        }
        assert!(ipa.is_file(), "--ipa must not wipe the release directory");

        // F-10: an archive of another app, or of another build, is refused
        // before any upload; the success line never names values the archive
        // does not hold.
        for (name, id, build) in [
            ("Other.ipa", "com.other.app", "7"),
            ("Old.ipa", "com.example.vault", "99"),
        ] {
            let other = dir.join(name);
            fake_ipa_as(&other, Some(fake_profile(APP_STORE)), id, build);
            let (code, out, log) = upload_run(
                &dir,
                &other,
                &[("FAKE_VALIDATE", "ok"), ("FAKE_UPLOAD", "ok")],
            );
            assert_eq!(code, 1, "{name}: {out}");
            assert!(
                out.contains(&format!("is the app {id}, build {build}"))
                    && out
                        .contains("docs/migration/v0.27.md#testflight-ipa-must-match-the-project"),
                "{name}: {out}"
            );
            assert!(
                !log.contains("altool --"),
                "{name}: nothing validated or uploaded: {log}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Native smoke (macOS; run by the release workflow's gate-native job)
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(unix)]
fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn have_xcode() -> bool {
    Command::new("xcrun")
        .args(["--sdk", "iphonesimulator", "--show-sdk-path"])
        .env(
            "DEVELOPER_DIR",
            "/Applications/Xcode.app/Contents/Developer",
        )
        .env_remove("SDKROOT")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
fn android_home() -> Option<PathBuf> {
    let home = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk"))
        })?;
    let has_tools = std::fs::read_dir(home.join("build-tools"))
        .map(|mut r| r.next().is_some())
        .unwrap_or(false);
    let has_jdk = Command::new("keytool").arg("-help").output().is_ok();
    (has_tools && has_jdk).then_some(home)
}

#[cfg(target_os = "macos")]
fn simctl(args: &[&str]) -> std::process::Output {
    Command::new("xcrun")
        .arg("simctl")
        .args(args)
        .env(
            "DEVELOPER_DIR",
            "/Applications/Xcode.app/Contents/Developer",
        )
        .env_remove("SDKROOT")
        .output()
        .expect("xcrun simctl")
}

/// A `Std.App` probe for the native shells, built the way an app is: it runs
/// `Native.secureSet` then `Native.secureGet` at start, then `Native.scanCode`,
/// and reports each result through a SERVER branch that prints a
/// `SKY-PROBE <result>` line on the backend. It also reports each route it
/// navigates to (`route=home`, `route=probe:<name>` for `/probe/<name>`), so
/// a test can see which page an App Link opened. The test reads the lines from
/// the backend's output, so it asserts what the app on the device saw.
/// `bundle_steps` are the `|> Bundle.with…` lines after the name and id.
fn probe_app(dir: &Path, bundle_steps: &str) {
    probe_app_with(dir, bundle_steps, Flow::Native);
}

/// What the probe does after it starts.
#[derive(Clone, Copy, PartialEq)]
enum Flow {
    /// The secure-store round trip, then `Native.scanCode`, then
    /// `Native.authenticate` (the full native-capability probe).
    Native,
    /// The secure-store round trip, then `Native.notify` (`notify=ok` or
    /// `notify=err:<error>`).
    Notify,
    /// No native capability: `start=ok` when the client starts, and each
    /// route. A reload of the page reports a second `start=ok`.
    Links,
}

fn probe_app_with(dir: &Path, bundle_steps: &str, flow: Flow) {
    let init_cmd = match flow {
        Flow::Links => "Cmd.perform (Task.succeed \"start=ok\") Report",
        _ => "Cmd.perform roundTrip Got",
    };
    let got_next = match flow {
        Flow::Native => "\n                , Cmd.perform (Native.scanCode { formats = [ Native.Qr ], prompt = \"Scan the probe code\" }) Scanned",
        Flow::Notify => "\n                , Cmd.perform (Native.notify \"Sky Probe\" \"probe-notification\") Notified",
        Flow::Links => "",
    };
    let scanned_next = match flow {
        Flow::Native => {
            "\n                , Cmd.perform (Native.authenticate \"Confirm the probe\") Authed"
        }
        _ => "",
    };
    let src = format!(
        r#"module Main exposing (main, bundle)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.Secret as Secret exposing (Secret)
import Sky.Core.Task as Task
import Std.App as App
import Std.Bundle as Bundle exposing (Bundle)
import Std.Cmd as Cmd
import Std.Log as Log
import Std.Native as Native
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


bundle : Bundle
bundle =
    Bundle.default
        |> Bundle.withName "Sky Probe"
        |> Bundle.withId "com.example.probe"
{bundle_steps}


type alias Model =
    {{ status : String, page : String }}


type Msg
    = Navigated String
    | Got (Result Error (Maybe Secret))
    | Scanned (Result Error (Maybe Native.ScannedCode))
    | Authed (Result Error Bool)
    | Report (Result Error String)
    | Reported (Result Error ())
    | Notified (Result Error ())


roundTrip : Task Error (Maybe Secret)
roundTrip =
    Native.secureSet "probe-key" (Secret.fromString "probe-value")
        |> Task.andThen (\_ -> Native.secureGet "probe-key")


secureText : Result Error (Maybe Secret) -> String
secureText r =
    case r of
        Ok (Just s) ->
            "secure=ok:" ++ Secret.reveal s

        Ok Nothing ->
            "secure=none"

        Err e ->
            "secure=err:" ++ Error.toString e


scanText : Result Error (Maybe Native.ScannedCode) -> String
scanText r =
    case r of
        Ok (Just c) ->
            "scan=code:" ++ c.text

        Ok Nothing ->
            "scan=cancelled"

        Err e ->
            "scan=err:" ++ Error.toString e


notifyText : Result Error () -> String
notifyText r =
    case r of
        Ok _ ->
            "notify=ok"

        Err e ->
            "notify=err:" ++ Error.toString e


authText : Result Error Bool -> String
authText r =
    case r of
        Ok True ->
            "auth=ok"

        Ok False ->
            "auth=nomatch"

        Err e ->
            "auth=err:" ++ Error.toString e


init : () -> ( Model, Cmd.Cmd Msg )
init _ =
    ( {{ status = "running", page = "home" }}, {init_cmd} )


update : Msg -> Model -> ( Model, Cmd.Cmd Msg )
update msg model =
    case msg of
        Navigated p ->
            ( {{ model | page = p }}, Cmd.perform (Task.succeed ("route=" ++ p)) Report )

        Got r ->
            ( {{ model | status = secureText r }}
            , Cmd.batch
                [ Cmd.perform (Task.succeed (secureText r)) Report{got_next}
                ]
            )

        Scanned r ->
            ( {{ model | status = scanText r }}
            , Cmd.batch
                [ Cmd.perform (Task.succeed (scanText r)) Report{scanned_next}
                ]
            )

        Authed r ->
            ( {{ model | status = authText r }}, Cmd.perform (Task.succeed (authText r)) Report )

        Report result ->
            case result of
                Ok line ->
                    ( model, Cmd.perform (Log.println ("SKY-PROBE " ++ line)) Reported )

                Err _ ->
                    ( model, Cmd.none )

        Reported _ ->
            ( model, Cmd.none )

        Notified r ->
            ( {{ model | status = notifyText r }}, Cmd.perform (Task.succeed (notifyText r)) Report )


view : Model -> Element Msg
view model =
    Ui.el [ Ui.padding 40 ] (Ui.text model.status)


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


appDef =
    App.app {{ init = init, update = update, view = view, subscriptions = subscriptions }}
        |> App.withRoutes
            [ App.route "/" "home"
            , App.routeParam "/probe/:name" (\n -> "probe:" ++ n)
            ]
        |> App.withNotFound "home"
        |> App.withOnNavigate Navigated


main =
    App.run appDef
"#
    );
    std::fs::write(dir.join("src/Main.sky"), src).unwrap();
}

/// The probe's purpose strings: the camera (`Native.scanCode`) and Face ID /
/// USE_BIOMETRIC (`Native.authenticate`).
const USAGES: &str = "        |> Bundle.withUsage Bundle.Camera \"Scans the pairing code.\"\n        |> Bundle.withUsage Bundle.FaceId \"Confirms it is you.\"";

/// The restricted Apple entitlements the "declared" variant asks for. They must
/// never stop a launch on either platform. Android has no entitlements; the
/// associated domain becomes an App Links filter there, and a link to it opens
/// the app on the link's page.
const DECLARED: &str = "        |> Bundle.withEntitlement (Bundle.KeychainAccessGroup \"ABCDE12345.com.example.probe\")\n        |> Bundle.withEntitlement (Bundle.AssociatedDomain \"applinks:example.com\")";

/// A port nothing listens on, for the probe's backend.
#[cfg(unix)]
fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The probe's backend, running; its output lines are collected. Dropping it
/// stops it, and anything it started (`ChildGroup`), on a panic too.
#[cfg(unix)]
struct Backend {
    #[allow(dead_code)] // held for its Drop
    child: ChildGroup,
    lines: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

#[cfg(unix)]
impl Backend {
    fn start(split: &Path, port: u16) -> Backend {
        use std::io::BufRead;
        let dir = split.join("backend");
        let mut child = ChildGroup::spawn(
            Command::new(dir.join("sky-out/app"))
                .current_dir(&dir)
                .env("PORT", port.to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped()),
        )
        .expect("start the probe backend");
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        for stream in [
            Box::new(child.child().stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.child().stderr.take().unwrap()),
        ] {
            let lines = lines.clone();
            std::thread::spawn(move || {
                for l in std::io::BufReader::new(stream)
                    .lines()
                    .map_while(Result::ok)
                {
                    lines.lock().unwrap().push(l);
                }
            });
        }
        // Wait until it answers.
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Backend { child, lines }
    }

    /// The first `SKY-PROBE <kind>=…` line, waiting up to `secs`.
    fn probe_line(&self, kind: &str, secs: u64) -> Option<String> {
        let want = format!("SKY-PROBE {kind}=");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            if let Some(l) = self.lines.lock().unwrap().iter().find_map(|l| {
                l.find(&want)
                    .map(|i| l[i + "SKY-PROBE ".len()..].to_string())
            }) {
                return Some(l);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        None
    }

    /// Whether the backend printed `SKY-PROBE <text>` exactly, waiting up to
    /// `secs`.
    fn saw(&self, text: &str, secs: u64) -> bool {
        let want = format!("SKY-PROBE {text}");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            if self
                .lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.trim_end().ends_with(&want))
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        false
    }

    fn output(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
}

/// An available iPhone simulator's UDID, booted; `true` when this test booted
/// it (and so shuts it down).
#[cfg(target_os = "macos")]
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
    // An iPhone that is already booted is used as it is.
    if let Some(d) = devices.iter().find(|d| d["state"] == "Booted") {
        return Some((d["udid"].as_str()?.to_string(), false));
    }
    let udid = devices.first()?["udid"].as_str()?.to_string();
    let booted_here = simctl(&["boot", &udid]).status.success();
    let _ = simctl(&["bootstatus", &udid, "-b"]);
    Some((udid, booted_here))
}

/// The iOS simulator gate: the app LAUNCHES and the Keychain round-trips a
/// value, with no declared entitlement and with restricted ones declared (a
/// keychain access group and an associated domain), and `Native.scanCode`
/// answers `Err Unavailable` (VisionKit's scanner needs a device camera). The
/// results are read back from the app itself, through its backend.
///
/// Before v0.27.0 the simulator build was signed ad hoc WITH the entitlements:
/// a restricted one stopped the launch ("No such process": AMFI refuses an ad
/// hoc signature that carries one), and without one every Keychain call failed
/// with -34018. This test only launched the app, with an app group (which is
/// not restricted), so it caught neither. The build now does what Xcode does
/// for the simulator: the entitlements go into the executable's
/// `__TEXT,__entitlements` / `__ents_der` sections with the application
/// identifier and a keychain access group added, and the signature carries
/// none.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "native smoke: needs Go + Xcode + an iOS simulator runtime (release gate-native)"]
fn ios_simulator_app_launches_and_round_trips_the_keychain() {
    if !required(Need::Go, have_go()) || !required(Need::Xcode, have_xcode()) {
        return;
    }
    let sim = boot_iphone();
    assert!(
        required(Need::Xcode, sim.is_some()),
        "no available iPhone simulator"
    );
    let (udid, booted_here) = sim.unwrap();
    let declared = format!("{USAGES}\n{DECLARED}");
    // The declared variant is built as `tablet:ipad`: an iPad build is the
    // same universal iOS shell.
    let variants = [
        ("plain", USAGES, "mobile:ios", "mobile-ios"),
        ("declared", declared.as_str(), "tablet:ipad", "tablet-ipad"),
    ];
    let mut failures = Vec::new();
    for (tag, steps, target, out_dir) in variants {
        let dir = scratch(&format!("ios-{tag}"));
        probe_app(&dir, steps);
        let port = free_port();
        let port_s = port.to_string();
        let (ok, out) = run(
            &dir,
            &["build", "--target", target, "src/Main.sky"],
            &[("PORT", &port_s)],
        );
        assert!(ok, "{tag}: the iOS simulator build failed:\n{out}");
        let split = dir.join(".skyapp").join(out_dir).join(".split");
        let ios = split.join("frontend/sky-out/ios");
        // The product name is built from the whole display name.
        let app = ios.join("build/Sky_Probe.app");
        let exe = app.join("Sky_Probe");
        assert!(exe.is_file(), "{tag}: no app binary Sky_Probe:\n{out}");
        let lint = Command::new("plutil")
            .arg("-lint")
            .arg(app.join("Info.plist"))
            .arg(ios.join("Sky_Probe-Simulated.entitlements"))
            .output()
            .unwrap();
        assert!(
            lint.status.success(),
            "plutil -lint: {}",
            String::from_utf8_lossy(&lint.stdout)
        );
        let info = std::fs::read_to_string(app.join("Info.plist")).unwrap();
        assert!(
            info.contains("<string>Sky Probe</string>")
                && info.contains("NSCameraUsageDescription"),
            "{info}"
        );
        // The signature carries no entitlements; the executable's section does.
        let sig = Command::new("codesign")
            .args(["-d", "--entitlements", "-"])
            .arg(&app)
            .output()
            .unwrap();
        let sig_text = format!(
            "{}{}",
            String::from_utf8_lossy(&sig.stdout),
            String::from_utf8_lossy(&sig.stderr)
        );
        assert!(
            !sig_text.contains("keychain-access-groups")
                && !sig_text.contains("associated-domains"),
            "{tag}: an ad hoc signature must not carry a restricted entitlement:\n{sig_text}"
        );
        let bin = std::fs::read(&exe).unwrap();
        let has = |needle: &str| bin.windows(needle.len()).any(|w| w == needle.as_bytes());
        let app_id = if tag == "declared" {
            "ABCDE12345.com.example.probe"
        } else {
            "SKYSIMTEAM.com.example.probe"
        };
        assert!(
            has("application-identifier") && has(app_id),
            "{tag}: the __TEXT,__entitlements section must name {app_id}"
        );
        if tag == "declared" {
            assert!(
                has("applinks:example.com"),
                "the declared domain is embedded"
            );
        }
        // A universal link to a declared `applinks:` host opens its page in
        // the web view (App.swift); the plain variant takes none.
        let app_swift = std::fs::read_to_string(ios.join("Sky_Probe/App.swift")).unwrap();
        let hosts = if tag == "declared" {
            "static let linkHosts: [String] = [\"example.com\"]"
        } else {
            "static let linkHosts: [String] = []"
        };
        assert!(
            app_swift.contains(hosts) && app_swift.contains(".onOpenURL"),
            "{tag}: {app_swift}"
        );

        let backend = Backend::start(&split, port);
        let _ = simctl(&["uninstall", &udid, "com.example.probe"]);
        let inst = simctl(&["install", &udid, app.to_str().unwrap()]);
        assert!(
            inst.status.success(),
            "simctl install: {}",
            String::from_utf8_lossy(&inst.stderr)
        );
        let launch = simctl(&["launch", &udid, "com.example.probe"]);
        let launched = launch.status.success();
        let secure = backend.probe_line("secure", 120);
        let scan = backend.probe_line("scan", 30);
        let auth = backend.probe_line("auth", 30);
        let _ = simctl(&["terminate", &udid, "com.example.probe"]);
        let _ = simctl(&["uninstall", &udid, "com.example.probe"]);
        if !launched {
            failures.push(format!(
                "{tag}: simctl launch failed: {}",
                String::from_utf8_lossy(&launch.stderr)
            ));
        } else if secure.as_deref() != Some("secure=ok:probe-value") {
            failures.push(format!(
                "{tag}: the Keychain round trip read {secure:?}, want secure=ok:probe-value\n{}",
                backend.output()
            ));
        } else if !scan
            .as_deref()
            .is_some_and(|s| s.starts_with("scan=err:Unavailable"))
        {
            failures.push(format!(
                "{tag}: Native.scanCode on the simulator read {scan:?}, want Err Unavailable"
            ));
        } else if !auth
            .as_deref()
            .is_some_and(|s| s.starts_with("auth=err:Unavailable"))
        {
            // The simulator has no enrolled biometric: LocalAuthentication
            // cannot evaluate the policy, which is Err Unavailable.
            failures.push(format!(
                "{tag}: Native.authenticate on the simulator read {auth:?}, want Err Unavailable"
            ));
        }
        drop(backend);
        let _ = std::fs::remove_dir_all(&dir);
    }
    if booted_here {
        let _ = simctl(&["shutdown", &udid]);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// A client-only `Std.App` with `App.withBundledClient`: it counts its starts
/// in the saved model and round-trips the secure store, and reports each
/// result through its own `Native.bridge` handler (native/ios/ProbeReport.swift),
/// which appends a line to `Documents/sky-probe.txt` in the app's container.
/// There is no backend at all.
#[cfg(target_os = "macos")]
fn bundled_probe_app(dir: &Path) {
    let src = r#"module Main exposing (main, bundle)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.Secret as Secret exposing (Secret)
import Sky.Core.String as String
import Sky.Core.Task as Task
import Std.App as App
import Std.Bundle as Bundle exposing (Bundle)
import Std.Cmd as Cmd
import Std.Native as Native
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


bundle : Bundle
bundle =
    Bundle.default
        |> Bundle.withName "Sky Bundled"
        |> Bundle.withId "com.example.bundled"


type alias Model =
    { starts : Int, status : String }


type Msg
    = Started
    | Got (Result Error (Maybe Secret))
    | Reported (Result Error String)


roundTrip : Task Error (Maybe Secret)
roundTrip =
    Native.secureSet "probe-key" (Secret.fromString "probe-value")
        |> Task.andThen (\_ -> Native.secureGet "probe-key")


secureText : Result Error (Maybe Secret) -> String
secureText r =
    case r of
        Ok (Just s) ->
            "secure=ok:" ++ Secret.reveal s

        Ok Nothing ->
            "secure=none"

        Err e ->
            "secure=err:" ++ Error.toString e


report : String -> Cmd.Cmd Msg
report line =
    Cmd.perform (Native.bridge "probeReport" line) Reported


init : () -> ( Model, Cmd.Cmd Msg )
init _ =
    ( { starts = 0, status = "running" }, Cmd.perform (Task.succeed ()) (\_ -> Started) )


update : Msg -> Model -> ( Model, Cmd.Cmd Msg )
update msg model =
    case msg of
        Started ->
            ( { model | starts = model.starts + 1 }
            , Cmd.batch
                [ report ("starts=" ++ String.fromInt (model.starts + 1))
                , Cmd.perform roundTrip Got
                ]
            )

        Got r ->
            ( { model | status = secureText r }, report (secureText r) )

        Reported _ ->
            ( model, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.el [ Ui.padding 40 ] (Ui.text (model.status ++ " starts=" ++ String.fromInt model.starts))


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


appDef =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withRoutes [ App.route "/" () ]
        |> App.withNotFound ()
        |> App.withBundledClient


main =
    App.run appDef
"#;
    std::fs::write(dir.join("src/Main.sky"), src).unwrap();
    let native = dir.join("native/ios");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::write(
        native.join("ProbeReport.swift"),
        r#"import Foundation

// The bundled probe's report channel: each line goes to Documents/sky-probe.txt.
func registerProbeReport(_ reg: SkyNativeRegistry) {
    reg.on("probeReport") { payload, reply in
        let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        let file = docs.appendingPathComponent("sky-probe.txt")
        let line = Data((payload + "\n").utf8)
        if let h = try? FileHandle(forWritingTo: file) {
            h.seekToEndOfFile(); h.write(line); try? h.close()
        } else {
            try? line.write(to: file)
        }
        reply("\"ok\"", nil)
    }
}
"#,
    )
    .unwrap();
}

/// The lines the bundled probe wrote, once `want` is among them or after
/// `secs`.
#[cfg(target_os = "macos")]
fn bundled_probe_lines(udid: &str, want: &str, secs: u64) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        let c = simctl(&["get_app_container", udid, "com.example.bundled", "data"]);
        let text = std::fs::read_to_string(
            PathBuf::from(String::from_utf8_lossy(&c.stdout).trim())
                .join("Documents/sky-probe.txt"),
        )
        .unwrap_or_default();
        if text.lines().any(|l| l == want) || std::time::Instant::now() > deadline {
            return text;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// `App.withBundledClient` on the iOS simulator: the app carries its client,
/// starts with NO backend running, serves the wasm from sky-app://app, calls
/// the built-in secure store and its own `Native.bridge` handler, and keeps
/// its saved model between launches (the second launch counts 2).
#[cfg(target_os = "macos")]
#[test]
#[ignore = "native smoke: needs Go + Xcode + an iOS simulator runtime (release gate-native)"]
fn ios_simulator_bundled_client_runs_with_no_backend() {
    if !required(Need::Go, have_go()) || !required(Need::Xcode, have_xcode()) {
        return;
    }
    let sim = boot_iphone();
    assert!(
        required(Need::Xcode, sim.is_some()),
        "no available iPhone simulator"
    );
    let (udid, booted_here) = sim.unwrap();
    let dir = scratch("ios-bundled");
    bundled_probe_app(&dir);
    let (ok, out) = run(
        &dir,
        &["build", "--target", "mobile:ios", "src/Main.sky"],
        &[],
    );
    assert!(ok, "the bundled iOS build failed:\n{out}");
    assert!(
        out.contains("App.withBundledClient") && out.contains("sky-app://app/"),
        "the summary must say the client is bundled:\n{out}"
    );
    let ios = dir.join(".skyapp/mobile-ios/.split/frontend/sky-out/ios");
    let app = ios.join("build/Sky_Bundled.app");
    let client = app.join("sky-client");
    assert!(
        client.join("index.html").is_file(),
        "no bundled index.html:\n{out}"
    );
    let wasm = std::fs::read_dir(&client)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".wasm"));
    assert!(wasm, "no bundled wasm in {}", client.display());
    let info = std::fs::read_to_string(app.join("Info.plist")).unwrap();
    assert!(
        !info.contains("NSAppTransportSecurity"),
        "a bundled app needs no transport exception:\n{info}"
    );

    let _ = simctl(&["uninstall", &udid, "com.example.bundled"]);
    let inst = simctl(&["install", &udid, app.to_str().unwrap()]);
    assert!(
        inst.status.success(),
        "simctl install: {}",
        String::from_utf8_lossy(&inst.stderr)
    );
    let mut failures = Vec::new();
    let launch = simctl(&["launch", &udid, "com.example.bundled"]);
    if !launch.status.success() {
        failures.push(format!(
            "simctl launch failed: {}",
            String::from_utf8_lossy(&launch.stderr)
        ));
    } else {
        let first = bundled_probe_lines(&udid, "secure=ok:probe-value", 120);
        if !first.lines().any(|l| l == "starts=1") {
            failures.push(format!(
                "the first launch did not report starts=1:\n{first}"
            ));
        }
        if !first.lines().any(|l| l == "secure=ok:probe-value") {
            failures.push(format!("the secure store did not round-trip:\n{first}"));
        }
        let _ = simctl(&["terminate", &udid, "com.example.bundled"]);
        std::thread::sleep(std::time::Duration::from_secs(2));
        let again = simctl(&["launch", &udid, "com.example.bundled"]);
        if !again.status.success() {
            failures.push("the second launch failed".to_string());
        } else {
            let second = bundled_probe_lines(&udid, "starts=2", 60);
            if !second.lines().any(|l| l == "starts=2") {
                failures.push(format!(
                    "the saved model did not survive a relaunch (want starts=2):\n{second}"
                ));
            }
        }
    }
    let _ = simctl(&["terminate", &udid, "com.example.bundled"]);
    let _ = simctl(&["uninstall", &udid, "com.example.bundled"]);
    if booted_here {
        let _ = simctl(&["shutdown", &udid]);
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The first `.app` bundle under `root`.
#[cfg(target_os = "macos")]
fn find_app_bundle(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            if p.extension().is_some_and(|x| x == "app") {
                return Some(p);
            }
            stack.push(p);
        }
    }
    None
}

/// The macOS desktop app, launched from its `.app` bundle with `open`; it is
/// stopped (by its own executable path) when dropped.
#[cfg(target_os = "macos")]
struct MacApp {
    app: PathBuf,
    exe: PathBuf,
}

#[cfg(target_os = "macos")]
impl MacApp {
    /// `open -a <app> --env …` with the links to hand it, if any.
    fn open(&self, env: &[(&str, &str)], links: &[&str], log: &Path) -> std::process::Output {
        let mut cmd = Command::new("open");
        cmd.arg("-a").arg(&self.app);
        for (k, v) in env {
            cmd.arg("--env").arg(format!("{k}={v}"));
        }
        cmd.arg("--stdout").arg(log).arg("--stderr").arg(log);
        cmd.args(links).output().expect("open")
    }

    fn stop(&self) {
        let _ = Command::new("pkill")
            .arg("-f")
            .arg(self.exe.to_str().unwrap())
            .output();
        for _ in 0..40 {
            let alive = Command::new("pgrep")
                .arg("-f")
                .arg(self.exe.to_str().unwrap())
                .output()
                .is_ok_and(|o| o.status.success());
            if !alive {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let _ = Command::new("pkill")
            .args(["-9", "-f", self.exe.to_str().unwrap()])
            .output();
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacApp {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A `desktop:mac` app that declares `Bundle.AssociatedDomain
/// "applinks:example.com"` opens a link to that host on the link's page, as
/// the iOS and Android shells do. Before v0.27.0 the desktop window took no
/// link at all: the app opened on its first page and the release build
/// printed a note saying so.
///
/// Both ways a link reaches a macOS app are driven on the packaged `.app`:
///
/// * `application:openURLs:` — `open -a <app> <url>`. A link the app is
///   launched with is its first page (the app never shows `/` first); a link
///   sent to the running app navigates in place (pushState + popstate: the
///   client does not restart); a link to a host the app did not declare is
///   ignored.
/// * `application:continueUserActivity:restorationHandler:` — a universal
///   link. macOS delivers one only to an app signed with the
///   associated-domains entitlement after Apple has checked the site, which
///   an ad hoc test build cannot have, so the shell is built with
///   `-tags skytest_links` and a test hook sends the app delegate the same
///   NSUserActivityTypeBrowsingWeb activity macOS sends
///   (runtime-go/rt/native_desktop_links_testhook_darwin.go): one while the
///   app starts, one while it runs.
///
/// Each result is the route the app reports through its backend.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "native smoke: needs Go + Xcode and a macOS desktop session (release gate-native)"]
fn macos_desktop_app_opens_a_universal_link_on_its_page() {
    if !required(Need::Go, have_go()) || !required(Need::Xcode, have_xcode()) {
        return;
    }
    let dir = scratch("macos-links");
    probe_app_with(&dir, DECLARED, Flow::Links);
    let (ok, out) = run(
        &dir,
        &["package", "--release", "--target", "desktop:mac"],
        &[
            ("SKY_APP_URL", "https://probe.example.test/"),
            ("GOFLAGS", "-tags=skytest_links"),
        ],
    );
    assert!(
        ok,
        "sky package --release --target desktop:mac failed:\n{out}"
    );
    assert!(
        !out.contains("opens the app on its first page"),
        "the build must not say links are not routed:\n{out}"
    );
    let app = find_app_bundle(&dir.join(".skyapp")).expect("no .app bundle");
    let info = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
    assert!(
        info.contains("<key>SkyLinkHosts</key>") && info.contains("<string>example.com</string>"),
        "Info.plist must name the applinks hosts:\n{info}"
    );
    let exe_name = std::fs::read_dir(app.join("Contents/MacOS"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let mac = MacApp {
        app: app.clone(),
        exe: exe_name,
    };
    let split = dir.join(".skyapp/desktop-mac/.split");
    let log = dir.join("app.log");
    let mut failures = Vec::new();

    // 1. `application:openURLs:` at launch, while running, and for a host the
    //    app did not declare.
    {
        let port = free_port();
        let backend = Backend::start(&split, port);
        let base = format!("http://127.0.0.1:{port}/");
        let o = mac.open(
            &[("SKY_APP_URL", &base)],
            &["https://example.com/probe/deep?x=1"],
            &log,
        );
        let deep = backend.saw("route=probe:deep", 120);
        let again = deep && {
            std::thread::sleep(std::time::Duration::from_secs(2));
            mac.open(&[], &["https://example.com/probe/again"], &log);
            backend.saw("route=probe:again", 60)
        };
        let nope = again && {
            mac.open(&[], &["https://other.example.org/probe/nope"], &log);
            backend.saw("route=probe:nope", 8)
        };
        mac.stop();
        let output = backend.output();
        let starts = output.matches("SKY-PROBE start=ok").count();
        let applog = std::fs::read_to_string(&log).unwrap_or_default();
        if !o.status.success() {
            failures.push(format!(
                "open failed: {}",
                String::from_utf8_lossy(&o.stderr)
            ));
        } else if !deep {
            failures.push(format!(
                "a link the app is launched with must open /probe/deep:\n{output}\n{applog}"
            ));
        } else if output.contains("SKY-PROBE route=home") {
            failures.push(format!(
                "a link the app is launched with is its first page, not `/`:\n{output}"
            ));
        } else if !again {
            failures.push(format!(
                "a link sent to the running app must open /probe/again:\n{output}\n{applog}"
            ));
        } else if starts != 1 {
            failures.push(format!(
                "a link sent to the running app navigates in place, the client must start \
                 once, started {starts} times:\n{output}"
            ));
        } else if nope {
            failures.push(format!(
                "a link to a host the app did not declare must be ignored:\n{output}"
            ));
        }
    }

    // 2. `application:continueUserActivity:restorationHandler:`: a universal
    //    link while the app starts, and one while it runs.
    {
        let port = free_port();
        let backend = Backend::start(&split, port);
        let base = format!("http://127.0.0.1:{port}/");
        let o = mac.open(
            &[
                ("SKY_APP_URL", &base),
                (
                    "SKYTEST_LINK_ACTIVITIES",
                    "https://example.com/probe/act1,https://example.com/probe/act2",
                ),
            ],
            &[],
            &log,
        );
        let act1 = backend.saw("route=probe:act1", 120);
        let starts_at_act1 = backend.output().matches("SKY-PROBE start=ok").count();
        let act2 = act1 && backend.saw("route=probe:act2", 60);
        mac.stop();
        let output = backend.output();
        let starts = output.matches("SKY-PROBE start=ok").count();
        let applog = std::fs::read_to_string(&log).unwrap_or_default();
        if !o.status.success() {
            failures.push(format!(
                "open failed: {}",
                String::from_utf8_lossy(&o.stderr)
            ));
        } else if !act1 {
            failures.push(format!(
                "a universal link while the app starts must open /probe/act1:\n{output}\n{applog}"
            ));
        } else if !act2 {
            failures.push(format!(
                "a universal link to the running app must open /probe/act2:\n{output}\n{applog}"
            ));
        } else if starts != starts_at_act1 {
            failures.push(format!(
                "a universal link to the running app navigates in place, not a reload:\n{output}"
            ));
        }
    }
    drop(mac);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// `sky package --release --target mobile:android` signs with the upload key
/// from the environment (never the debug key) and the result verifies; the
/// Java shell with the Keystore secure store and BiometricPrompt compiles.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "native smoke: needs Go + the Android SDK + a JDK (release gate-native)"]
fn android_release_is_signed_with_the_upload_key() {
    let home = android_home();
    if !required(Need::Go, have_go()) || !required(Need::AndroidSdk, home.is_some()) {
        return;
    }
    let home = home.unwrap();
    let dir = scratch("android");
    vault_app(
        &dir,
        "        |> Bundle.withName \"Vault\"\n        |> Bundle.withUsage Bundle.FaceId \"Unlocks your vault.\"\n        |> Bundle.withBuild 7\n        |> Bundle.withEntitlement (Bundle.AssociatedDomain \"applinks:app.example.test\")",
    );
    let ks = dir.join("upload.jks");
    let kt = Command::new("keytool")
        .args(["-genkeypair", "-keystore"])
        .arg(&ks)
        .args([
            "-storepass",
            "flowtest123",
            "-keypass",
            "flowtest123",
            "-alias",
            "upload",
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-validity",
            "365",
            "-dname",
            "CN=Flow Test,O=Sky,C=GB",
        ])
        .output()
        .unwrap();
    assert!(
        kt.status.success(),
        "keytool: {}",
        String::from_utf8_lossy(&kt.stderr)
    );
    let ks_s = ks.to_string_lossy().into_owned();
    let home_s = home.to_string_lossy().into_owned();
    let (ok, out) = run(
        &dir,
        &["package", "--release", "--target", "mobile:android"],
        &[
            ("SKY_APP_URL", "https://app.example.test/"),
            ("SKY_ANDROID_KEYSTORE", &ks_s),
            ("SKY_ANDROID_KEYSTORE_PASSWORD", "flowtest123"),
            ("SKY_ANDROID_KEY_ALIAS", "upload"),
            ("ANDROID_HOME", &home_s),
        ],
    );
    assert!(ok, "sky package --release failed:\n{out}");
    let apk = dir.join("sky-out/release/vault.apk");
    assert!(apk.is_file(), "no release apk:\n{out}");
    assert!(!out.contains("debug.keystore"), "{out}");
    let bt = std::fs::read_dir(home.join("build-tools"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .max()
        .unwrap();
    let verify = Command::new(bt.join("apksigner"))
        .args(["verify", "--print-certs"])
        .arg(&apk)
        .output()
        .unwrap();
    let certs = String::from_utf8_lossy(&verify.stdout);
    assert!(verify.status.success(), "apksigner verify failed: {certs}");
    assert!(
        certs.contains("CN=Flow Test"),
        "signed with the upload key, not the debug key:\n{certs}"
    );
    let manifest = std::fs::read_to_string(
        dir.join(".split/frontend/sky-out/android/app/src/main/AndroidManifest.xml"),
    )
    .unwrap();
    assert!(manifest.contains("android.permission.USE_BIOMETRIC"));
    assert!(manifest.contains("android:versionCode=\"7\""));
    // App Links: the release writes the site-association file with the
    // UPLOAD key's certificate digest, and says where to serve it.
    assert!(
        manifest.contains("android:host=\"app.example.test\""),
        "{manifest}"
    );
    let digest = certs
        .lines()
        .find_map(|l| l.split_once("certificate SHA-256 digest:"))
        .map(|(_, d)| d.trim().to_ascii_uppercase())
        .expect("apksigner prints the SHA-256 digest");
    let links: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("sky-out/release/assetlinks.json"))
            .expect("sky-out/release/assetlinks.json"),
    )
    .unwrap();
    let fp = links[0]["target"]["sha256_cert_fingerprints"][0]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(fp.replace(':', ""), digest, "{links}");
    assert_eq!(links[0]["target"]["package_name"], "com.example.vault");
    assert!(
        out.contains("https://app.example.test/.well-known/assetlinks.json")
            && out.contains("upload key"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The emulator tests install the same package on one emulator: one at a
/// time.
#[cfg(unix)]
static EMULATOR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The first AVD `emulator -list-avds` names.
#[cfg(unix)]
fn first_avd(home: &Path) -> Option<String> {
    let out = Command::new(home.join("emulator/emulator"))
        .arg("-list-avds")
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("INFO"))
        .map(str::to_string)
}

/// The Android emulator the test runs on: one that is already running (the
/// CI runner's, or one a developer started), used as it is, or one this test
/// starts from the first AVD. Dropping it stops only an emulator this test
/// started, by its serial, and then its whole process group (`ChildGroup`:
/// the emulator's own children, on a panic too).
#[cfg(unix)]
struct Emulator {
    started: Option<ChildGroup>,
    adb: PathBuf,
    serial: String,
}

#[cfg(unix)]
impl Emulator {
    /// Run `adb -s <serial> <args>`. When adb answers that the emulator is
    /// offline or gone (its transport dropped, for example while the host is
    /// saturated), wait for the emulator to come back and run the command
    /// once more; any other failure is returned as it is. There is no retry
    /// without a detected offline transport.
    fn adb(&self, args: &[&str]) -> std::process::Output {
        let out = self.adb_once(args);
        let err = String::from_utf8_lossy(&out.stderr);
        // adb's own transport errors, never a command's output.
        let transport = err.lines().any(|l| {
            let l = l.trim();
            l == "adb: device offline"
                || l == "error: device offline"
                || (l.starts_with("adb: device '") && l.ends_with("' not found"))
                || (l.starts_with("error: device '") && l.ends_with("' not found"))
                || l.ends_with("no devices/emulators found")
        });
        if !transport {
            return out;
        }
        let started = std::time::Instant::now();
        let back = self.wait_online(180);
        eprintln!(
            "adb {:?}: {} was offline ({}); {} after {} s",
            args,
            self.serial,
            err.trim(),
            if back { "back" } else { "still offline" },
            started.elapsed().as_secs()
        );
        if back {
            self.adb_once(args)
        } else {
            out
        }
    }

    fn adb_once(&self, args: &[&str]) -> std::process::Output {
        Command::new(&self.adb)
            .arg("-s")
            .arg(&self.serial)
            .args(args)
            .output()
            .expect("adb")
    }

    /// Wait up to `secs` for the emulator's adb transport to be `device`.
    fn wait_online(&self, secs: u64) -> bool {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            let state = self.adb_once(&["get-state"]);
            if String::from_utf8_lossy(&state.stdout).trim() == "device" {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        false
    }

    /// The serial of the emulator adb knows, in any state (`device`,
    /// `offline` while it boots or reconnects, `unauthorized`). An emulator
    /// that is offline for a moment is still the one to use: starting a
    /// second one beside it (from the same AVD, on a small CI runner) is what
    /// made the gate fail, so this never reports "none" while one is listed.
    fn running(adb: &Path) -> Option<String> {
        let out = Command::new(adb).arg("devices").output().ok()?;
        String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
            let mut parts = l.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(serial), Some(_state)) if serial.starts_with("emulator-") => {
                    Some(serial.to_string())
                }
                _ => None,
            }
        })
    }

    /// Attach to a running emulator, or start one from `avd`; `None` when there
    /// is neither.
    fn attach_or_start(home: &Path, avd: Option<&str>) -> Option<Emulator> {
        let adb = home.join("platform-tools/adb");
        if let Some(serial) = Self::running(&adb) {
            return Some(Emulator {
                started: None,
                adb,
                serial,
            });
        }
        let port = 5584;
        let child = ChildGroup::spawn(
            Command::new(home.join("emulator/emulator"))
                .args(["-avd", avd?, "-port", &port.to_string()])
                .args([
                    "-no-window",
                    "-no-audio",
                    "-no-boot-anim",
                    "-no-snapshot-save",
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .ok()?;
        Some(Emulator {
            started: Some(child),
            adb,
            serial: format!("emulator-{port}"),
        })
    }

    /// Wait until Android is ready for an app.
    ///
    /// `sys.boot_completed` alone is not ready: on a cold boot the package
    /// manager and the launcher are still starting, and SystemUI can show an
    /// "isn't responding" dialog that covers the app, so a UI step (the
    /// permission prompt, Back to close the scanner) went to the dialog and
    /// the gate failed by luck of the boot. So this also waits for the package
    /// manager and a resumed launcher, turns the animations off, and dismisses
    /// a system dialog.
    fn wait_booted(&self) -> bool {
        if !self.wait_online(600) {
            eprintln!("the emulator's adb transport did not come online");
            return false;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(600);
        let wait_for = |what: &dyn Fn() -> bool| -> bool {
            while std::time::Instant::now() < until {
                if what() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            false
        };
        if !wait_for(&|| self.shell_text(&["getprop", "sys.boot_completed"]).trim() == "1") {
            eprintln!("the emulator did not set sys.boot_completed");
            return false;
        }
        if !wait_for(&|| {
            self.shell_text(&["pm", "path", "android"])
                .contains("package:")
        }) {
            eprintln!("the emulator's package manager did not answer");
            return false;
        }
        // The launcher: the package of the HOME activity is the resumed one.
        let mut home = String::new();
        let resolved = wait_for(&|| {
            self.shell_text(&[
                "cmd",
                "package",
                "resolve-activity",
                "--brief",
                "-a",
                "android.intent.action.MAIN",
                "-c",
                "android.intent.category.HOME",
            ])
            .lines()
            .any(|l| l.contains('/'))
        });
        if resolved {
            home = self
                .shell_text(&[
                    "cmd",
                    "package",
                    "resolve-activity",
                    "--brief",
                    "-a",
                    "android.intent.action.MAIN",
                    "-c",
                    "android.intent.category.HOME",
                ])
                .lines()
                .rev()
                .find(|l| l.contains('/'))
                .and_then(|l| l.trim().split('/').next().map(str::to_string))
                .unwrap_or_default();
        }
        if home.is_empty()
            || !wait_for(&|| {
                self.shell_text(&["dumpsys", "activity", "activities"])
                    .lines()
                    .any(|l| l.contains("ResumedActivity") && l.contains(&home))
            })
        {
            eprintln!("the emulator's launcher ({home:?}) did not resume");
            return false;
        }
        for key in [
            "window_animation_scale",
            "transition_animation_scale",
            "animator_duration_scale",
        ] {
            let _ = self.adb(&["shell", "settings", "put", "global", key, "0"]);
        }
        self.dismiss_system_dialogs();
        true
    }

    fn shell_text(&self, args: &[&str]) -> String {
        let mut all = vec!["shell"];
        all.extend_from_slice(args);
        String::from_utf8_lossy(&self.adb(&all).stdout).into_owned()
    }

    /// The system dialog that has the focus, if any: an "isn't responding"
    /// (ANR) or crash dialog, read from the focused window (`dumpsys window`).
    fn system_dialog(&self) -> Option<String> {
        let focus = self
            .shell_text(&["dumpsys", "window"])
            .lines()
            .find(|l| l.contains("mCurrentFocus="))?
            .trim()
            .to_string();
        let lower = focus.to_lowercase();
        (lower.contains("not responding")
            || lower.contains("isn't responding")
            || lower.contains("application error"))
        .then_some(focus)
    }

    /// Dismiss the system dialogs that have the focus: "Wait" on an ANR
    /// dialog, "Close app" on a crash dialog, else the system's close-dialogs
    /// broadcast. Returns whether there was one.
    fn dismiss_system_dialogs(&self) -> bool {
        let mut seen = false;
        for _ in 0..5 {
            let Some(focus) = self.system_dialog() else {
                break;
            };
            eprintln!("dismissing a system dialog: {focus}");
            seen = true;
            match ui_node_centre(self, &["aerr_wait", "aerr_close"]) {
                Some((x, y)) => {
                    let _ = self.adb(&["shell", "input", "tap", &x.to_string(), &y.to_string()]);
                }
                None => {
                    let _ = self.adb(&[
                        "shell",
                        "am",
                        "broadcast",
                        "-a",
                        "android.intent.action.CLOSE_SYSTEM_DIALOGS",
                    ]);
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        seen
    }

    /// The centre of the first node whose `resource-id` ends with one of
    /// `ids`. When it is not on screen because a system dialog covers it, the
    /// dialog is dismissed and the lookup runs once more; there is no retry
    /// without a detected dialog.
    fn find_ui(&self, ids: &[&str]) -> Option<(i32, i32)> {
        if let Some(c) = ui_node_centre(self, ids) {
            return Some(c);
        }
        if self.dismiss_system_dialogs() {
            return ui_node_centre(self, ids);
        }
        None
    }

    /// Evidence for a failed emulator step, taken while the device is still
    /// in the failed state: the log lines of the app, the shell's permission
    /// broker (`SkyPermissions`, `SkyNative`), ActivityManager and the
    /// permission controller; the focused window; a screenshot, the UI tree
    /// and the input window list (`dumpsys input`); and the backend's report
    /// log. Saved under SKYTEST_EVIDENCE_DIR (else the temp dir); the
    /// returned text names the folder and carries the focus and the broker's
    /// log.
    fn capture_evidence(&self, tag: &str, backend: &str) -> String {
        let root = std::env::var_os("SKYTEST_EVIDENCE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dir = root.join(format!("sky-native-evidence-{tag}-{stamp}"));
        let _ = std::fs::create_dir_all(&dir);
        let pid = self
            .shell_text(&["pidof", "com.example.probe"])
            .trim()
            .to_string();
        let full = self.shell_text(&["logcat", "-d", "-v", "threadtime"]);
        let keep = |l: &str| {
            [
                "SkyPermissions",
                "SkyNative",
                "ActivityManager",
                "ActivityTaskManager",
                "PermissionController",
                "permissioncontroller",
                "GrantPermissions",
                "com.example.probe",
            ]
            .iter()
            .any(|k| l.contains(k))
                || (!pid.is_empty() && l.split_whitespace().nth(2) == Some(pid.as_str()))
        };
        let filtered: Vec<&str> = full.lines().filter(|l| keep(l)).collect();
        let broker: Vec<&str> = full
            .lines()
            .filter(|l| l.contains("SkyPermissions") || l.contains("SkyNative"))
            .collect();
        let focus: Vec<String> = self
            .shell_text(&["dumpsys", "window"])
            .lines()
            .filter(|l| l.contains("mCurrentFocus=") || l.contains("mFocusedApp="))
            .map(|l| l.trim().to_string())
            .collect();
        let _ = std::fs::write(dir.join("logcat.txt"), filtered.join("\n"));
        let _ = std::fs::write(dir.join("logcat-full.txt"), &full);
        let _ = std::fs::write(dir.join("focus.txt"), focus.join("\n"));
        let _ = std::fs::write(dir.join("backend.txt"), backend);
        let shot = self.adb(&["exec-out", "screencap", "-p"]);
        let _ = std::fs::write(dir.join("screen.png"), &shot.stdout);
        let _ = std::fs::write(dir.join("ui.xml"), ui_dump(self).unwrap_or_default());
        // The input dispatcher's window list: which window a tap reaches.
        let _ = std::fs::write(
            dir.join("input.txt"),
            self.shell_text(&["dumpsys", "input"]),
        );
        format!(
            "evidence in {}\n--- focus\n{}\n--- SkyPermissions / SkyNative\n{}\n--- backend\n{}",
            dir.display(),
            focus.join("\n"),
            broker.join("\n"),
            backend
        )
    }

    /// Send a key to the app, after dismissing a system dialog that would
    /// take it instead.
    fn key(&self, key: &str) {
        self.dismiss_system_dialogs();
        let _ = self.adb(&["shell", "input", "keyevent", key]);
    }
}

#[cfg(unix)]
impl Drop for Emulator {
    fn drop(&mut self) {
        let Some(child) = self.started.as_mut() else {
            return; // not ours: leave it running
        };
        let _ = Command::new(&self.adb)
            .args(["-s", &self.serial, "emu", "kill"])
            .output();
        for _ in 0..60 {
            if let Ok(Some(_)) = child.child().try_wait() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        // The emulator, if it still runs, and anything it left in its group.
        child.kill();
    }
}

/// The Android gate, the counterpart of the iOS simulator one: the same probe,
/// with no entitlement and with the restricted Apple ones declared (the
/// associated domain becomes an App Links filter; the link checks are below),
/// built for
/// `mobile:android`, installed on a running emulator and LAUNCHED. The app's
/// own results are read back through its backend: the Keystore-backed secure
/// store round-trips a value, `Native.scanCode` opens the camera scanner and
/// Back closes it (`Ok Nothing`), and `Native.authenticate` with no enrolled
/// biometric is `Err Unavailable`. The APK carries the ZXing decoder because
/// the app calls `Native.scanCode`, and its label is the full display name.
///
/// It uses an emulator that is already running (the release workflow's
/// `gate-native-android` job starts one on a Linux runner with KVM), or starts
/// the first AVD and stops it afterwards.
#[cfg(unix)]
#[test]
#[ignore = "native emulator: needs Go + the Android SDK + a running emulator or an AVD (release gate-native-android)"]
fn android_emulator_app_launches_and_round_trips_the_keystore_scanner_and_biometrics() {
    let _emulator = EMULATOR_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = android_home();
    if !required(Need::Go, have_go()) || !required(Need::AndroidSdk, home.is_some()) {
        return;
    }
    let home = home.unwrap();
    let home_s = home.to_string_lossy().into_owned();
    let declared = format!("{USAGES}\n{DECLARED}");
    // Build both variants before the emulator is up.
    let mut builds = Vec::new();
    // The declared variant is built as `tablet:android`: a tablet build is the
    // same native shell as the phone's.
    for (tag, steps, target, out_dir) in [
        ("plain", USAGES, "mobile:android", "mobile-android"),
        (
            "declared",
            declared.as_str(),
            "tablet:android",
            "tablet-android",
        ),
    ] {
        let dir = scratch(&format!("android-emu-{tag}"));
        probe_app(&dir, steps);
        let port = free_port();
        let port_s = port.to_string();
        let (ok, out) = run(
            &dir,
            &["build", "--target", target, "src/Main.sky"],
            &[("PORT", &port_s), ("ANDROID_HOME", &home_s)],
        );
        assert!(ok, "{tag}: the Android build failed:\n{out}");
        let split = dir.join(".skyapp").join(out_dir).join(".split");
        let android = split.join("frontend/sky-out/android");
        assert!(
            android.join("app/libs/zxing-core-3.5.3.jar").is_file(),
            "{tag}: an app that calls Native.scanCode builds with the ZXing decoder"
        );
        let manifest =
            std::fs::read_to_string(android.join("app/src/main/AndroidManifest.xml")).unwrap();
        assert!(
            manifest.contains("android:label=\"Sky Probe\"")
                && manifest.contains("android.permission.CAMERA")
                && manifest.contains("android.permission.USE_BIOMETRIC"),
            "{tag}: {manifest}"
        );
        // `applinks:example.com` is an App Links filter; the plain variant has
        // none.
        assert_eq!(
            manifest.matches("android:autoVerify=\"true\"").count(),
            usize::from(tag == "declared"),
            "{tag}: {manifest}"
        );
        assert_eq!(
            manifest.contains("android:host=\"example.com\""),
            tag == "declared",
            "{tag}: {manifest}"
        );
        if tag == "declared" {
            assert!(
                android.join("build/assetlinks.json").is_file()
                    && out.contains("/.well-known/assetlinks.json"),
                "the build writes assetlinks.json and says where to serve it:\n{out}"
            );
        }
        // The APK is named from the whole display name ("Sky Probe").
        let apk = android.join("build/skyprobe.apk");
        assert!(apk.is_file(), "{tag}: no skyprobe.apk:\n{out}");
        builds.push((tag, dir, split, apk, port));
    }

    let emu = Emulator::attach_or_start(&home, first_avd(&home).as_deref());
    if !required(Need::AndroidEmulator, emu.is_some()) {
        return;
    }
    let emu = emu.unwrap();
    assert!(emu.wait_booted(), "the emulator did not finish booting");
    let mut failures = Vec::new();
    for (tag, dir, split, apk, port) in &builds {
        let _ = emu.adb(&["uninstall", "com.example.probe"]);
        let inst = emu.adb(&["install", "-r", "-g", apk.to_str().unwrap()]);
        assert!(
            inst.status.success(),
            "{tag}: adb install: {}{}",
            String::from_utf8_lossy(&inst.stdout),
            String::from_utf8_lossy(&inst.stderr)
        );
        let backend = Backend::start(split, *port);
        emu.dismiss_system_dialogs();
        let start = emu.adb(&[
            "shell",
            "am",
            "start",
            "-W",
            "-n",
            "com.example.probe/.MainActivity",
        ]);
        let secure = backend.probe_line("secure", 180);
        // The scanner is open over the app: Back closes it without a code.
        std::thread::sleep(std::time::Duration::from_secs(5));
        emu.key("KEYCODE_BACK");
        let scan = backend.probe_line("scan", 60);
        let auth = backend.probe_line("auth", 60);
        let _ = emu.adb(&["shell", "am", "force-stop", "com.example.probe"]);
        // App Links. The declared variant carries `Bundle.AssociatedDomain
        // "applinks:example.com"`: a link to that host opens the app on the
        // link's page, both when it starts the app (onCreate) and when the app
        // is running (onNewIntent, which navigates in place). example.com serves no assetlinks.json for
        // this app, so the test approves the domain for the app, as a user
        // does in the app's settings. The plain variant declares no domain and
        // must not take the link.
        let open_link = |path: &str| {
            emu.dismiss_system_dialogs();
            let o = emu.adb(&[
                "shell",
                "am",
                "start",
                "-W",
                "-a",
                "android.intent.action.VIEW",
                "-c",
                "android.intent.category.BROWSABLE",
                "-d",
                &format!("https://example.com{path}"),
                "com.example.probe",
            ]);
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        };
        let mut link_failure = None;
        if *tag == "declared" {
            let state = emu.adb(&["shell", "pm", "get-app-links", "com.example.probe"]);
            let state = String::from_utf8_lossy(&state.stdout).into_owned();
            let _ = emu.adb(&[
                "shell",
                "pm",
                "set-app-links-user-selection",
                "--user",
                "cur",
                "--package",
                "com.example.probe",
                "true",
                "example.com",
            ]);
            let cold = open_link("/probe/deep");
            let deep = backend.saw("route=probe:deep", 180);
            let warm = open_link("/probe/again");
            let again = backend.saw("route=probe:again", 120);
            let _ = emu.adb(&["shell", "am", "force-stop", "com.example.probe"]);
            if !state.contains("example.com") {
                link_failure = Some(format!(
                    "the installed app declares no App Link domain:\n{state}"
                ));
            } else if !deep {
                link_failure = Some(format!(
                    "an App Link that starts the app must open /probe/deep:\n{cold}\n{}",
                    backend.output()
                ));
            } else if !again {
                link_failure = Some(format!(
                    "an App Link to the running app must open /probe/again:\n{warm}\n{}",
                    backend.output()
                ));
            } else if backend.output().contains("already open") {
                // The running app navigates in place: the scanner the cold
                // start opened is still its own, not an orphan a reload left.
                link_failure = Some(format!(
                    "an App Link to the running app must not reload it:\n{}",
                    backend.output()
                ));
            }
        } else {
            let cold = open_link("/probe/deep");
            std::thread::sleep(std::time::Duration::from_secs(5));
            let _ = emu.adb(&["shell", "am", "force-stop", "com.example.probe"]);
            if backend.saw("route=probe:deep", 1) || !cold.contains("unable to resolve") {
                link_failure = Some(format!(
                    "an app that declares no associated domain must not take the link:\n{cold}"
                ));
            }
        }
        let _ = emu.adb(&["uninstall", "com.example.probe"]);
        let output = backend.output();
        drop(backend);
        if !start.status.success() {
            failures.push(format!(
                "{tag}: am start failed: {}",
                String::from_utf8_lossy(&start.stderr)
            ));
        } else if secure.as_deref() != Some("secure=ok:probe-value") {
            failures.push(format!(
                "{tag}: the Keystore round trip read {secure:?}, want secure=ok:probe-value\n{output}"
            ));
        } else if scan.as_deref() != Some("scan=cancelled") {
            failures.push(format!(
                "{tag}: Native.scanCode closed with Back read {scan:?}, want scan=cancelled\n{output}"
            ));
        } else if !auth
            .as_deref()
            .is_some_and(|s| s.starts_with("auth=err:Unavailable"))
        {
            failures.push(format!(
                "{tag}: Native.authenticate with no enrolled biometric read {auth:?}, want Err Unavailable\n{output}"
            ));
        } else if let Some(f) = link_failure {
            failures.push(format!("{tag}: {f}"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
    drop(emu);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The emulator's UI tree, from `uiautomator dump`. A dump can fail (on a
/// freshly booted emulator it can time out waiting for the UI to go idle),
/// and it then leaves the previous file behind: reading that file gave the
/// last screen's nodes, or none, and a lookup reported an element missing
/// that was on screen. So the old file is removed first, and a failed dump
/// is taken again (up to three times); `None` only when every dump failed.
#[cfg(unix)]
fn ui_dump(emu: &Emulator) -> Option<String> {
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let _ = emu.adb(&["shell", "rm", "-f", "/sdcard/sky-ui.xml"]);
        let _ = emu.adb(&["shell", "uiautomator", "dump", "/sdcard/sky-ui.xml"]);
        let xml = emu.shell_text(&["cat", "/sdcard/sky-ui.xml"]);
        if xml.contains("<hierarchy") {
            return Some(xml);
        }
        eprintln!(
            "uiautomator dump failed (attempt {}), dumping again",
            attempt + 1
        );
    }
    None
}

/// The centre of the first node in the emulator's UI whose `resource-id`
/// ends with one of `ids`, from a uiautomator dump.
#[cfg(unix)]
fn ui_node_centre(emu: &Emulator, ids: &[&str]) -> Option<(i32, i32)> {
    node_centre(&ui_dump(emu)?, ids)
}

/// The centre of the first node in a uiautomator dump whose `resource-id`
/// ends with one of `ids`.
fn node_centre(xml: &str, ids: &[&str]) -> Option<(i32, i32)> {
    for node in xml.split("<node ") {
        let attr = |name: &str| -> Option<String> {
            let key = format!("{name}=\"");
            let i = node.find(&key)? + key.len();
            Some(node[i..].split('"').next()?.to_string())
        };
        let Some(id) = attr("resource-id") else {
            continue;
        };
        if !ids.iter().any(|want| id.ends_with(want)) {
            continue;
        }
        // bounds="[x1,y1][x2,y2]"
        let b = attr("bounds")?;
        let nums: Vec<i32> = b
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        if nums.len() == 4 {
            return Some(((nums[0] + nums[2]) / 2, (nums[1] + nums[3]) / 2));
        }
    }
    None
}

/// Whether the system permission prompt has the input focus.
#[cfg(unix)]
fn permission_prompt_focused(emu: &Emulator) -> bool {
    emu.shell_text(&["dumpsys", "window"])
        .lines()
        .any(|l| l.contains("mCurrentFocus=") && l.contains("GrantPermissionsActivity"))
}

/// One window of the input dispatcher's window list (`dumpsys input`).
#[derive(Debug)]
struct InputWindow {
    name: String,
    /// The `inputConfig=` flags, such as `NOT_VISIBLE | NOT_TOUCHABLE`.
    config: String,
    alpha: String,
    /// The touchable region, as `[left, top, right, bottom]` rectangles.
    region: Vec<[i32; 4]>,
}

impl InputWindow {
    fn has_flag(&self, flag: &str) -> bool {
        self.config.split('|').any(|f| f.trim() == flag)
    }
}

/// The windows of display 0 in the input dispatcher's window list, top
/// first, from `dumpsys input`. Each is one line of the form
/// `0: name='…', id=…, displayId=0, inputConfig=A | B, alpha=1.00,
/// frame=[l,t][r,b], …, touchableRegion=[l,t][r,b]|[l,t][r,b], …`.
fn input_windows(dump: &str) -> Vec<InputWindow> {
    fn rects(s: &str) -> Vec<[i32; 4]> {
        // `[l,t][r,b]` rectangles joined by `|`, up to the first other text.
        let mut out = Vec::new();
        let mut rest = s;
        loop {
            rest = rest.strip_prefix('|').unwrap_or(rest);
            let mut nums = [0i32; 4];
            let mut ok = true;
            for pair in 0..2 {
                let Some(r) = rest.strip_prefix('[') else {
                    ok = false;
                    break;
                };
                let Some(end) = r.find(']') else {
                    ok = false;
                    break;
                };
                let xy: Vec<i32> = r[..end]
                    .split(',')
                    .filter_map(|n| n.trim().parse().ok())
                    .collect();
                if xy.len() != 2 {
                    ok = false;
                    break;
                }
                nums[pair * 2] = xy[0];
                nums[pair * 2 + 1] = xy[1];
                rest = &r[end + 1..];
            }
            if !ok {
                return out;
            }
            out.push(nums);
            if !rest.starts_with('|') {
                return out;
            }
        }
    }
    let field = |line: &str, key: &str| -> Option<String> {
        let i = line.find(key)? + key.len();
        Some(line[i..].split(", ").next()?.trim().to_string())
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in dump.lines() {
        if !line.contains("inputConfig=") || !line.contains("frame=[") {
            continue;
        }
        if field(line, "displayId=").is_some_and(|d| d != "0") {
            continue;
        }
        let Some(start) = line.find("name='").map(|i| i + "name='".len()) else {
            continue;
        };
        let Some(len) = line[start..].find("', ") else {
            continue;
        };
        let name = line[start..start + len].to_string();
        if !seen.insert(name.clone()) {
            continue; // the same window listed again further on
        }
        let region = match line.find("touchableRegion=") {
            Some(i) => rects(&line[i + "touchableRegion=".len()..]),
            None => rects(&line[line.find("frame=").unwrap_or(0) + "frame=".len()..]),
        };
        out.push(InputWindow {
            name,
            config: field(line, "inputConfig=").unwrap_or_default(),
            alpha: field(line, "alpha=").unwrap_or_default(),
            region,
        });
    }
    out
}

/// Whether a tap at a point reaches the permission prompt.
#[derive(Debug, PartialEq)]
enum PromptTouch {
    /// The prompt's window is the one a tap at the point goes to.
    Ready,
    /// Another window, or none, takes the tap; the text says which, and the
    /// state of the prompt's own window.
    Elsewhere(String),
    /// The dump has no window list in the form `input_windows` reads.
    Unknown,
}

/// The window a tap at `at` goes to, as the input dispatcher picks it: the
/// topmost window that is visible, touchable, not a spy (a spy window sees
/// the touch beside the target) and whose touchable region holds the point.
fn prompt_touch_target(dump: &str, at: (i32, i32)) -> PromptTouch {
    let windows = input_windows(dump);
    if windows.is_empty() {
        return PromptTouch::Unknown;
    }
    let (x, y) = at;
    let target = windows.iter().find(|w| {
        !w.has_flag("SPY")
            && !w.has_flag("NOT_VISIBLE")
            && !w.has_flag("NOT_TOUCHABLE")
            && w.region
                .iter()
                .any(|r| r[0] <= x && x < r[2] && r[1] <= y && y < r[3])
    });
    if target.is_some_and(|w| w.name.contains("GrantPermissionsActivity")) {
        return PromptTouch::Ready;
    }
    let prompt = match windows
        .iter()
        .find(|w| w.name.contains("GrantPermissionsActivity"))
    {
        Some(w) => format!(
            "the prompt's window has inputConfig={} alpha={} touchableRegion={:?}",
            w.config, w.alpha, w.region
        ),
        None => "the prompt's window is not in the input window list".to_string(),
    };
    match target {
        Some(w) => PromptTouch::Elsewhere(format!(
            "a tap at ({x}, {y}) goes to '{}'; {prompt}",
            w.name
        )),
        None => PromptTouch::Elsewhere(format!("no window takes a tap at ({x}, {y}); {prompt}")),
    }
}

/// Wait (up to `wait`) until a tap at `at` reaches the permission prompt.
#[cfg(unix)]
fn await_prompt_touchable(
    emu: &Emulator,
    at: (i32, i32),
    wait: std::time::Duration,
) -> PromptTouch {
    let until = std::time::Instant::now() + wait;
    loop {
        let state = prompt_touch_target(&emu.shell_text(&["dumpsys", "input"]), at);
        if !matches!(state, PromptTouch::Elsewhere(_)) || std::time::Instant::now() >= until {
            return state;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Wait (up to `wait`) for a node whose `resource-id` ends with `id`.
#[cfg(unix)]
fn await_node(emu: &Emulator, id: &str, wait: std::time::Duration) -> Option<(i32, i32)> {
    let until = std::time::Instant::now() + wait;
    loop {
        let found = ui_node_centre(emu, &[id]);
        if found.is_some() || std::time::Instant::now() >= until {
            return found;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Tap a permission prompt button at `at` and confirm that the prompt closed.
///
/// Before each tap the input dispatcher's window list must show that a tap
/// at the button goes to the prompt's window. A prompt can have the focus
/// and be in the UI tree (uiautomator reads it through accessibility) while
/// its window is not on screen: in release run 52177184361 (#509) the
/// notification prompt had the focus for two minutes, the screenshot showed
/// the app with no prompt, and each of three taps on Allow went to the app's
/// window under it (WindowManager started a TO_FRONT transition for the
/// app's task and logged `setOccluded(false)` after each tap), so the prompt
/// never answered. A tap sent while the prompt still comes in is dropped the
/// same way (release run 45351237930). So the helper waits (up to 20 s) for
/// the prompt to take the tap. When it never does, the prompt's window is
/// stuck: the permission controller is restarted once, the app's broker gets
/// the empty answer of a cancelled prompt and asks again
/// (`SkyPermissions.onResult` keeps waiting on an empty answer), and the new
/// prompt's button is tapped. Each step is logged.
///
/// After a tap, when the prompt still has the focus 5 s later, the button is
/// found again and tapped again, at most three taps. The loop stops as soon
/// as the prompt loses the focus, so a second prompt shown after the answer
/// is not tapped here and the caller's "prompt showed again" check still
/// sees it.
#[cfg(unix)]
fn tap_permission_button(emu: &Emulator, button: &str, at: (i32, i32)) {
    let mut at = Some(at);
    let mut restarted = false;
    let mut taps = 0;
    while taps < 3 {
        let Some((x, y)) = at else {
            eprintln!("the {button} button is not on screen, so it is not tapped");
            return;
        };
        match await_prompt_touchable(emu, (x, y), std::time::Duration::from_secs(20)) {
            PromptTouch::Ready => {}
            PromptTouch::Unknown => eprintln!(
                "dumpsys input has no window list this test reads; tapping {button} without the check"
            ),
            PromptTouch::Elsewhere(why) => {
                if !permission_prompt_focused(emu) {
                    eprintln!("the permission prompt closed before a tap on {button}: {why}");
                    return;
                }
                eprintln!(
                    "the permission prompt has the focus, but for 20 s a tap on {button} would not reach it: {why}"
                );
                if !restarted {
                    restarted = true;
                    eprintln!(
                        "restarting the permission controller; the app's broker asks again and a new prompt shows"
                    );
                    for pkg in [
                        "com.google.android.permissioncontroller",
                        "com.android.permissioncontroller",
                    ] {
                        let _ = emu.adb(&["shell", "am", "force-stop", pkg]);
                    }
                    at = await_node(emu, button, std::time::Duration::from_secs(60));
                    continue;
                }
                eprintln!(
                    "the new prompt does not take the tap either; tapping {button}, and the caller's check reports the outcome"
                );
            }
        }
        taps += 1;
        let _ = emu.adb(&["shell", "input", "tap", &x.to_string(), &y.to_string()]);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < until {
            if !permission_prompt_focused(emu) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        eprintln!("the permission prompt is still up after a tap on {button}, tapping again");
        at = ui_node_centre(emu, &[button]);
    }
}

/// The checks `tap_permission_button` makes before a tap, without an
/// emulator (#509). The UI tree is the one the CI emulator dumped in release
/// run 52177184361 while the notification prompt had the focus and was not
/// on screen: uiautomator still found Allow at (160, 351). The input window
/// lists follow the format of the input dispatcher's `dumpsys input` (one
/// line per window, top first), with the windows of that run: the
/// navigation bar, a spy window over the whole screen, the prompt, the app
/// and the wallpaper. A tap reaches the prompt only when its window is the
/// topmost visible, touchable window under the point; with the prompt's
/// window `NOT_VISIBLE` the tap goes to the app, as it did in that run.
#[test]
fn a_tap_reaches_the_permission_prompt_only_when_its_window_takes_it() {
    let ui = include_str!("fixtures/android-permission-prompt/notify-prompt-ui.xml");
    let allow = node_centre(ui, &["permission_allow_button"]);
    assert_eq!(
        allow,
        Some((160, 351)),
        "the Allow button in the captured UI tree"
    );
    assert_eq!(
        node_centre(ui, &["permission_deny_button"]),
        Some((160, 411)),
        "the deny button in the captured UI tree"
    );
    assert_eq!(node_centre(ui, &["aerr_wait"]), None);

    let window = |name: &str, config: &str, alpha: &str, frame: &str, region: &str| {
        format!(
            "        {name}, id=1, displayId=0, inputConfig={config}, alpha={alpha}, \
             frame={frame}, globalScale=1.000000, applicationInfo.name=, \
             applicationInfo.token=<null>, touchableRegion={region}, ownerPid=1, \
             ownerUid=1, dispatchingTimeout=5000ms, hasToken=true\n"
        )
    };
    let nav = window(
        "0: name='a1 NavigationBar0'",
        "NOT_FOCUSABLE | TRUSTED_OVERLAY | WATCH_OUTSIDE_TOUCH | SLIPPERY",
        "1.00",
        "[0,608][320,640]",
        "[0,608][320,640]",
    );
    let spy = window(
        "1: name='PointerEventDispatcher0'",
        "NOT_FOCUSABLE | TRUSTED_OVERLAY | SPY",
        "1.00",
        "[0,0][320,640]",
        "[0,0][320,640]",
    );
    let prompt = |config: &str, alpha: &str| {
        window(
            "2: name='3ab38e0 com.google.android.permissioncontroller/com.android.permissioncontroller.permission.ui.GrantPermissionsActivity'",
            config,
            alpha,
            "[8,161][312,479]",
            "[8,161][312,479]",
        )
    };
    let app = window(
        "3: name='c979f38 com.example.probe/com.example.probe.MainActivity'",
        "0x0",
        "1.00",
        "[0,0][320,640]",
        "[0,0][320,640]",
    );
    let wallpaper = window(
        "4: name='b931f83 com.android.systemui.wallpapers.ImageWallpaper'",
        "NOT_FOCUSABLE | NOT_TOUCHABLE | IS_WALLPAPER",
        "1.00",
        "[0,0][320,640]",
        "[0,0][320,640]",
    );
    let dump = |prompt: &str| {
        format!(
            "INPUT DISPATCHER STATE (dumpsys input)\n  Display: 0\n    Windows:\n{nav}{spy}{prompt}{app}{wallpaper}  Global monitors on display 0:\n    0: 'PointerLocation'\n"
        )
    };
    let at = allow.unwrap();

    // The prompt on screen: a tap on Allow reaches it.
    assert_eq!(
        prompt_touch_target(&dump(&prompt("0x0", "1.00")), at),
        PromptTouch::Ready
    );
    // The prompt's window not visible (run 52177184361): the tap goes to the
    // app under it.
    match prompt_touch_target(&dump(&prompt("NOT_VISIBLE", "0.00")), at) {
        PromptTouch::Elsewhere(why) => assert!(
            why.contains("com.example.probe/com.example.probe.MainActivity")
                && why.contains("inputConfig=NOT_VISIBLE")
                && why.contains("alpha=0.00"),
            "{why}"
        ),
        other => panic!("a hidden prompt must not take the tap: {other:?}"),
    }
    // A prompt that does not take touches, or is not in the list at all.
    assert!(matches!(
        prompt_touch_target(&dump(&prompt("NOT_TOUCHABLE", "1.00")), at),
        PromptTouch::Elsewhere(_)
    ));
    match prompt_touch_target(&dump(""), at) {
        PromptTouch::Elsewhere(why) => {
            assert!(why.contains("not in the input window list"), "{why}")
        }
        other => panic!("no prompt window must not be Ready: {other:?}"),
    }
    // A point outside the prompt (the navigation bar) is not the prompt's.
    assert!(matches!(
        prompt_touch_target(&dump(&prompt("0x0", "1.00")), (160, 620)),
        PromptTouch::Elsewhere(_)
    ));
    // A touchable region of several rectangles, and a window of another
    // display, which never takes a tap on display 0.
    let split = window(
        "2: name='3ab38e0 com.google.android.permissioncontroller/com.android.permissioncontroller.permission.ui.GrantPermissionsActivity'",
        "0x0",
        "1.00",
        "[8,161][312,479]",
        "[8,161][312,300]|[8,300][312,479]",
    );
    assert_eq!(prompt_touch_target(&dump(&split), at), PromptTouch::Ready);
    let other_display = window(
        "0: name='d1 com.example.other/.Main'",
        "0x0",
        "1.00",
        "[0,0][320,640]",
        "[0,0][320,640]",
    )
    .replace("displayId=0", "displayId=2");
    assert_eq!(
        prompt_touch_target(
            &format!("{other_display}{}", dump(&prompt("0x0", "1.00"))),
            at
        ),
        PromptTouch::Ready
    );
    // A dump with no window list this parser reads is not a verdict.
    assert_eq!(prompt_touch_target("", at), PromptTouch::Unknown);
    assert_eq!(
        prompt_touch_target("INPUT MANAGER (dumpsys input)\n  Display: 0\n", at),
        PromptTouch::Unknown
    );
}

/// `Native.scanCode` at first launch waits for the camera prompt's answer.
/// The shell asks for the declared run-time permissions when it starts, and
/// the probe calls `scanCode` right after its secure-store round trip, while
/// that prompt still shows. Android answers a second request made while a
/// prompt shows at once with empty arrays, and the scanner read that as a
/// denial: `Err PermissionDenied` before the user had answered, and the next
/// launch scanned (found downstream on an Android 16 device). The shell's
/// permission broker (`sky.perm.SkyPermissions`) now parks the scan until the
/// start-up prompt is answered: "While using the app" opens the scanner (Back
/// closes it, `Ok Nothing`), and "Don't allow" is the only way to
/// `Err PermissionDenied`. The app is installed without `-g`, so the camera
/// is not granted.
#[cfg(unix)]
#[test]
#[ignore = "native emulator: needs Go + the Android SDK + a running emulator or an AVD (release gate-native-android)"]
fn android_emulator_scan_at_first_launch_waits_for_the_camera_prompt() {
    let _emulator = EMULATOR_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = android_home();
    if !required(Need::Go, have_go()) || !required(Need::AndroidSdk, home.is_some()) {
        return;
    }
    let home = home.unwrap();
    let home_s = home.to_string_lossy().into_owned();
    let dir = scratch("android-first-launch");
    probe_app(&dir, USAGES);
    let port = free_port();
    let port_s = port.to_string();
    let (ok, out) = run(
        &dir,
        &["build", "--target", "mobile:android", "src/Main.sky"],
        &[("PORT", &port_s), ("ANDROID_HOME", &home_s)],
    );
    assert!(ok, "the Android build failed:\n{out}");
    let split = dir.join(".skyapp/mobile-android/.split");
    let apk = split.join("frontend/sky-out/android/build/skyprobe.apk");
    let emu = Emulator::attach_or_start(&home, first_avd(&home).as_deref());
    if !required(Need::AndroidEmulator, emu.is_some()) {
        return;
    }
    let emu = emu.unwrap();
    assert!(emu.wait_booted(), "the emulator did not finish booting");
    let mut failures = Vec::new();
    // (the prompt button to press, the scan result it must lead to)
    for (button, want) in [
        ("permission_allow_foreground_only_button", "scan=cancelled"),
        ("permission_deny_button", "scan=err:PermissionDenied"),
    ] {
        // A permission controller left hung (ANR) by the previous case answered
        // the next Allow late, past any fixed sleep. Start each case with a
        // fresh one and an empty log, so the grant line below is this case's.
        let _ = emu.adb(&[
            "shell",
            "am",
            "force-stop",
            "com.google.android.permissioncontroller",
        ]);
        let _ = emu.adb(&["logcat", "-c"]);
        let _ = emu.adb(&["uninstall", "com.example.probe"]);
        let inst = emu.adb(&["install", "-r", apk.to_str().unwrap()]);
        assert!(
            inst.status.success(),
            "adb install: {}",
            String::from_utf8_lossy(&inst.stderr)
        );
        let _ = emu.adb(&[
            "shell",
            "pm",
            "revoke",
            "com.example.probe",
            "android.permission.CAMERA",
        ]);
        let backend = Backend::start(&split, port);
        emu.dismiss_system_dialogs();
        let _ = emu.adb(&[
            "shell",
            "am",
            "start",
            "-W",
            "-n",
            "com.example.probe/.MainActivity",
        ]);
        let secure = backend.probe_line("secure", 180);
        // scanCode has been called; the prompt is still up, so it must not
        // have answered yet.
        std::thread::sleep(std::time::Duration::from_secs(5));
        let early = backend.probe_line("scan", 1);
        let tap = emu.find_ui(&[button]);
        if let Some((x, y)) = tap {
            tap_permission_button(&emu, button, (x, y));
        }
        let mut grant_missing = false;
        if want == "scan=cancelled" {
            // The scanner opens after Allow. Wait (up to 30 s) for the broker
            // to log the grant, tapping Allow again while the prompt still has
            // the focus, then send Back: it closes the scanner without a code.
            let granted_now = || {
                emu.shell_text(&["logcat", "-d", "-s", "SkyPermissions:I"])
                    .lines()
                    .any(|l| l.contains(": 1 granted"))
            };
            let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let mut granted = granted_now();
            while !granted && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_secs(1));
                granted = granted_now();
                let prompt_up = emu.shell_text(&["dumpsys", "window"]).lines().any(|l| {
                    l.contains("mCurrentFocus=") && l.contains("GrantPermissionsActivity")
                });
                if !granted && prompt_up {
                    if let Some((x, y)) = ui_node_centre(&emu, &[button]) {
                        let _ = emu.adb(&["shell", "input", "tap", &x.to_string(), &y.to_string()]);
                    }
                }
            }
            if granted {
                // Let the scanner open before Back.
                std::thread::sleep(std::time::Duration::from_secs(2));
                emu.key("KEYCODE_BACK");
            } else {
                grant_missing = true;
            }
        }
        let scan = backend.probe_line("scan", if grant_missing { 1 } else { 60 });
        let evidence = if grant_missing || tap.is_none() {
            emu.capture_evidence(&format!("scan-{button}"), &backend.output())
        } else {
            String::new()
        };
        let _ = emu.adb(&["shell", "am", "force-stop", "com.example.probe"]);
        let output = backend.output();
        drop(backend);
        if grant_missing {
            failures.push(format!(
                "{button}: the camera grant was not logged within 30 s of Allow\n{evidence}\n{output}"
            ));
        } else if secure.as_deref() != Some("secure=ok:probe-value") {
            failures.push(format!(
                "{button}: the app did not start: {secure:?}\n{output}"
            ));
        } else if early.is_some() {
            failures.push(format!(
                "{button}: scanCode answered {early:?} while the camera prompt showed\n{output}"
            ));
        } else if tap.is_none() {
            failures.push(format!(
                "{button}: the camera prompt was not on screen\n{evidence}\n{output}"
            ));
        } else if !scan.as_deref().is_some_and(|s| s.starts_with(want)) {
            failures.push(format!(
                "{button}: scanCode read {scan:?}, want {want}\n{output}"
            ));
        }
    }
    let _ = emu.adb(&["uninstall", "com.example.probe"]);
    drop(emu);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The probe's notification permission (`Native.notify`).
const NOTIFY: &str = "        |> Bundle.withPermission Bundle.Notifications";

/// `Native.notify` at first launch waits for the notification prompt's
/// answer. On Android 13 and later POST_NOTIFICATIONS is a run-time
/// permission: the shell asks for it when it starts, and the probe calls
/// `Native.notify` right after its secure-store round trip, while that prompt
/// still shows. The bridge used to be a synchronous call that answered `Ok`
/// at once, and NotificationManager dropped the notification (no permission
/// yet), so the first notification was lost with no error. The shell now
/// routes `sky:notify` through the permission broker: "Allow" posts the
/// notification (it is in `dumpsys notification`) and answers `Ok`, and
/// "Don't allow" answers `Err PermissionDenied`. The app is installed without
/// `-g`, and the permission revoked, so it is not granted.
///
/// "Don't allow" is also pressed the moment the prompt shows, usually before
/// the app has called notify. This case used to hang: the broker asked again
/// for a permission the user had just refused, a second prompt showed, and
/// notify waited on it (the gate's one unexplained failure, reproduced by
/// tapping at once, SkyPermissions log: `result 23730 … [-1]`, then `ensure …
/// waiting`, then `request 23731`). A refusal now holds for the rest of the
/// run, so notify answers `Err PermissionDenied` whichever came first, and no
/// second prompt shows. On a failure the test saves evidence (the app's,
/// ActivityManager's and the permission controller's log lines, the focused
/// window, a screenshot, the UI tree and the backend's log) under
/// SKYTEST_EVIDENCE_DIR, else the temp dir.
#[cfg(unix)]
#[test]
#[ignore = "native emulator: needs Go + the Android SDK + a running emulator or an AVD (release gate-native-android)"]
fn android_emulator_notify_at_first_launch_waits_for_the_notification_prompt() {
    let _emulator = EMULATOR_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = android_home();
    if !required(Need::Go, have_go()) || !required(Need::AndroidSdk, home.is_some()) {
        return;
    }
    let home = home.unwrap();
    let home_s = home.to_string_lossy().into_owned();
    let dir = scratch("android-notify");
    probe_app_with(&dir, NOTIFY, Flow::Notify);
    let port = free_port();
    let port_s = port.to_string();
    let (ok, out) = run(
        &dir,
        &["build", "--target", "mobile:android", "src/Main.sky"],
        &[("PORT", &port_s), ("ANDROID_HOME", &home_s)],
    );
    assert!(ok, "the Android build failed:\n{out}");
    let split = dir.join(".skyapp/mobile-android/.split");
    let apk = split.join("frontend/sky-out/android/build/skyprobe.apk");
    let emu = Emulator::attach_or_start(&home, first_avd(&home).as_deref());
    if !required(Need::AndroidEmulator, emu.is_some()) {
        return;
    }
    let emu = emu.unwrap();
    assert!(emu.wait_booted(), "the emulator did not finish booting");
    let sdk: u32 = emu
        .shell_text(&["getprop", "ro.build.version.sdk"])
        .trim()
        .parse()
        .unwrap_or(0);
    assert!(
        sdk >= 33,
        "the notification prompt needs Android 13 (API 33) or later; the emulator runs API {sdk}"
    );
    let mut failures = Vec::new();
    // (the prompt button to press, the notify result it must lead to, and
    // whether the button is pressed the moment the prompt shows, which is
    // usually before the app has called notify)
    for (button, want, race) in [
        ("permission_allow_button", "notify=ok", false),
        (
            "permission_deny_button",
            "notify=err:PermissionDenied",
            false,
        ),
        (
            "permission_deny_button",
            "notify=err:PermissionDenied",
            true,
        ),
    ] {
        let case = format!("{button}{}", if race { " (at once)" } else { "" });
        let _ = emu.adb(&["uninstall", "com.example.probe"]);
        let inst = emu.adb(&["install", "-r", apk.to_str().unwrap()]);
        assert!(
            inst.status.success(),
            "adb install: {}",
            String::from_utf8_lossy(&inst.stderr)
        );
        let _ = emu.adb(&[
            "shell",
            "pm",
            "revoke",
            "com.example.probe",
            "android.permission.POST_NOTIFICATIONS",
        ]);
        let backend = Backend::start(&split, port);
        emu.dismiss_system_dialogs();
        let _ = emu.adb(&["logcat", "-c"]);
        let _ = emu.adb(&[
            "shell",
            "am",
            "start",
            "-W",
            "-n",
            "com.example.probe/.MainActivity",
        ]);
        let (secure, early, tap) = if race {
            // Tap the moment the prompt is on screen: the answer can come
            // before the app has called notify.
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut tap = None;
            while tap.is_none() && std::time::Instant::now() < until {
                tap = ui_node_centre(&emu, &[button]);
            }
            if let Some((x, y)) = tap {
                tap_permission_button(&emu, button, (x, y));
            }
            (backend.probe_line("secure", 180), None, tap)
        } else {
            let secure = backend.probe_line("secure", 180);
            // notify has been called; the prompt is still up, so it must not
            // have answered yet.
            std::thread::sleep(std::time::Duration::from_secs(5));
            let early = backend.probe_line("notify", 1);
            let tap = emu.find_ui(&[button]);
            if let Some((x, y)) = tap {
                tap_permission_button(&emu, button, (x, y));
            }
            (secure, early, tap)
        };
        let notify = backend.probe_line("notify", 60);
        // An answer is final for the run: no second prompt follows it.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let prompt_again = emu
            .shell_text(&["dumpsys", "window"])
            .lines()
            .any(|l| l.contains("mCurrentFocus=") && l.contains("GrantPermissionsActivity"));
        // The posted notification, as the system holds it. NotificationManager
        // posts asynchronously: the shell answers when `notify` returns, and
        // the record reaches `dumpsys notification` a moment later. On the CI
        // emulator a check made at once missed a notification the system
        // posted 0.2 s later (the device log shows it posted and its sound
        // played), so the check waits for it (up to 20 s). A refusal must
        // post nothing: it is checked after the same kind of wait.
        let posted_now = || {
            emu.shell_text(&["dumpsys", "notification", "--noredact"])
                .lines()
                .any(|l| l.contains("probe-notification"))
        };
        let posted = if want == "notify=ok" && notify.as_deref() == Some("notify=ok") {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let mut seen = posted_now();
            while !seen && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_secs(1));
                seen = posted_now();
            }
            seen
        } else {
            std::thread::sleep(std::time::Duration::from_secs(3));
            posted_now()
        };
        let output = backend.output();
        let failure = if secure.as_deref() != Some("secure=ok:probe-value") {
            Some(format!("the app did not start: {secure:?}"))
        } else if early.is_some() {
            Some(format!(
                "notify answered {early:?} while the notification prompt showed"
            ))
        } else if tap.is_none() {
            Some("the notification prompt was not on screen".to_string())
        } else if !notify.as_deref().is_some_and(|s| s.starts_with(want)) {
            Some(format!("notify read {notify:?}, want {want}"))
        } else if prompt_again {
            Some("the permission prompt showed again after the user answered it".to_string())
        } else if posted != (want == "notify=ok") {
            Some(format!(
                "the notification is {} in `dumpsys notification`",
                if posted { "posted" } else { "not posted" }
            ))
        } else {
            None
        };
        if let Some(f) = failure {
            // Taken before the app is stopped, so it shows the stuck state.
            let evidence = emu.capture_evidence(&format!("notify-{button}-{race}"), &output);
            failures.push(format!("{case}: {f}\n{evidence}"));
        }
        let _ = emu.adb(&["shell", "am", "force-stop", "com.example.probe"]);
        drop(backend);
    }
    let _ = emu.adb(&["uninstall", "com.example.probe"]);
    drop(emu);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The emulator helpers find and dismiss a system dialog that covers the app.
/// A cold boot can leave a SystemUI "isn't responding" dialog in front, and a
/// UI step then went to the dialog. This raises a real one (a crash dialog for
/// Settings, with the first-crash dialog turned on) and checks that it is seen
/// as a system dialog and dismissed.
#[cfg(unix)]
#[test]
#[ignore = "native emulator: needs the Android SDK + a running emulator or an AVD (release gate-native-android)"]
fn android_emulator_a_system_dialog_is_dismissed_before_app_steps() {
    let _emulator = EMULATOR_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = android_home();
    if !required(Need::AndroidSdk, home.is_some()) {
        return;
    }
    let home = home.unwrap();
    let emu = Emulator::attach_or_start(&home, first_avd(&home).as_deref());
    if !required(Need::AndroidEmulator, emu.is_some()) {
        return;
    }
    let emu = emu.unwrap();
    assert!(emu.wait_booted(), "the emulator did not finish booting");
    assert!(
        emu.system_dialog().is_none(),
        "wait_booted must leave no system dialog in front"
    );
    let _ = emu.adb(&[
        "shell",
        "settings",
        "put",
        "global",
        "show_first_crash_dialog",
        "1",
    ]);
    let _ = emu.adb(&[
        "shell",
        "settings",
        "put",
        "secure",
        "show_first_crash_dialog_dev_option",
        "1",
    ]);
    // Android shows no crash dialog for an app that crashed less than a
    // minute before (it marks it as crashing repeatedly), so a second try
    // waits that minute out.
    let mut shown = None;
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(65));
        }
        let _ = emu.adb(&[
            "shell",
            "am",
            "start",
            "-W",
            "-n",
            "com.android.settings/.Settings",
        ]);
        let _ = emu.adb(&["shell", "am", "crash", "com.android.settings"]);
        for _ in 0..20 {
            shown = emu.system_dialog();
            if shown.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        if shown.is_some() {
            break;
        }
    }
    let dismissed = emu.dismiss_system_dialogs();
    let after = emu.system_dialog();
    let _ = emu.adb(&[
        "shell",
        "settings",
        "put",
        "global",
        "show_first_crash_dialog",
        "0",
    ]);
    let _ = emu.adb(&[
        "shell",
        "settings",
        "delete",
        "secure",
        "show_first_crash_dialog_dev_option",
    ]);
    let _ = emu.adb(&["shell", "am", "force-stop", "com.android.settings"]);
    drop(emu);
    let shown = shown.expect("the crash dialog did not take the focus");
    assert!(
        shown.contains("Application Error"),
        "a crash dialog is a system dialog: {shown}"
    );
    assert!(dismissed, "the dialog was there, dismiss must say so");
    assert!(after.is_none(), "the dialog is still in front: {after:?}");
}
